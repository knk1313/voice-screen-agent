//! One-shot screenshots with ScreenCaptureKit (`SCScreenshotManager`,
//! macOS 14+). The GPU scales to the requested size, so a 5K display costs
//! about the same as a 1280 px one.
//!
//! Our own windows (the overlay) must never appear in a picture. Since
//! macOS 15.4 ScreenCaptureKit captures windows whose sharing type is
//! `none`, so only the content filter keeps them out: it excludes our own
//! windows one by one, and is rebuilt as soon as our on-screen window count
//! changes (the overlay may appear after the grabber was built).
//!
//! Pixels: `CGDataProviderCopyData` is the one copy out of the `CGImage`
//! (the image API offers no borrowed access); it is converted in place into
//! the caller's buffer. A copy-free path would need
//! `captureSampleBuffer` and a locked `CVPixelBuffer`.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyClass;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGDataProvider, CGImage, CGMainDisplayID, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCRunningApplication, SCScreenshotManager, SCShareableContent,
    SCStreamConfiguration, SCWindow,
};
use vsa_types::fit_size;
use vsa_types::frame::{CaptureError, DisplayGeometry, RawImage, ScreenGrabber};

use crate::pixels::{layout_from_bitmap_info, to_rgba_into};
use crate::windows::window_count;
use crate::{FilterInvalidator, GrabOptions};

/// How long to wait for a ScreenCaptureKit completion handler. A grab that
/// rebuilds its filter waits twice, so the capture thread is held at most
/// about 4 s.
const SCK_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a content filter is reused (windows of excluded apps may come
/// and go, so it is rebuilt now and then).
const FILTER_TTL: Duration = Duration::from_secs(5);
/// `SCStreamErrorUserDeclined`.
const SC_ERROR_USER_DECLINED: isize = -3801;
/// `kCVPixelFormatType_32BGRA`.
const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");

const PERMISSION_HELP: &str = "grant Screen Recording to this app (System Settings > Privacy & \
     Security > Screen & System Audio Recording), then restart it";

/// An Objective-C object handed from a completion handler to the waiting
/// thread. The sender gives up its reference; only the receiver uses it.
struct Handoff<T>(T);

// SAFETY: the value is moved, never shared: the completion handler retains
// it, sends it, and keeps no copy. ScreenCaptureKit result objects are
// immutable once delivered.
unsafe impl<T> Send for Handoff<T> {}

/// A cached filter, reused on the grabbing thread only.
struct CachedFilter {
    filter: Retained<SCContentFilter>,
    built: Instant,
    /// Our on-screen window count when it was built.
    own_windows: usize,
}

// SAFETY: SCContentFilter is an immutable description of what to capture;
// the grabber owns it exclusively and uses it from one thread at a time.
unsafe impl Send for CachedFilter {}

/// [`ScreenGrabber`] over `SCScreenshotManager`.
pub struct ScreenshotGrabber {
    display: DisplayGeometry,
    options: GrabOptions,
    filter: Option<CachedFilter>,
    invalidator: FilterInvalidator,
}

impl std::fmt::Debug for ScreenshotGrabber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenshotGrabber")
            .field("display", &self.display)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

fn describe(code: isize, text: &str) -> CaptureError {
    if code == SC_ERROR_USER_DECLINED {
        CaptureError::Permission(PERMISSION_HELP.to_owned())
    } else {
        CaptureError::Failed(format!("ScreenCaptureKit error {code}: {text}"))
    }
}

fn error_parts(err: *mut NSError) -> Option<(isize, String)> {
    // SAFETY: a completion handler's error argument is nil or a valid NSError
    // for the duration of the call.
    let err = unsafe { err.as_ref() }?;
    Some((err.code(), err.localizedDescription().to_string()))
}

type Delivery<T> = Result<T, (isize, String)>;

/// Current shareable content (displays and running apps).
fn shareable_content() -> Result<Retained<SCShareableContent>, CaptureError> {
    let (tx, rx) = mpsc::channel::<Delivery<Handoff<Retained<SCShareableContent>>>>();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        // SAFETY: `content` is nil or a valid object for this call; retaining
        // it keeps it alive after the handler returns.
        let msg = match unsafe { Retained::retain(content) } {
            Some(c) => Ok(Handoff(c)),
            None => Err(error_parts(err).unwrap_or((0, "no shareable content".to_owned()))),
        };
        let _ = tx.send(msg);
    });
    // SAFETY: the handler matches the declared block signature and is kept
    // alive by ScreenCaptureKit until it has been called.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, true, &handler,
        );
    }
    match rx.recv_timeout(SCK_TIMEOUT) {
        Ok(Ok(Handoff(c))) => Ok(c),
        Ok(Err((code, text))) => Err(describe(code, &text)),
        Err(_) => Err(CaptureError::Failed(
            "ScreenCaptureKit timed out".to_owned(),
        )),
    }
}

/// Our process id as ScreenCaptureKit and the window list report it.
fn own_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(-1)
}

/// How many on-screen windows we own right now (one window-list call).
fn own_window_count() -> usize {
    window_count(&super::on_screen_windows(), own_pid())
}

impl ScreenshotGrabber {
    /// Fails when ScreenCaptureKit screenshots are unavailable (before
    /// macOS 14) or Screen Recording is refused. A failed preflight is only
    /// a hint: the request is shown once and then ScreenCaptureKit itself
    /// is asked, and its answer decides.
    pub fn new(display: DisplayGeometry, exclude: GrabOptions) -> Result<Self, CaptureError> {
        // In a command-line tool, creating an SCContentFilter before Core
        // Graphics is initialised aborts (CGS_REQUIRE_INIT); this call
        // initialises it.
        let _ = CGMainDisplayID();
        if AnyClass::get(c"SCScreenshotManager").is_none() {
            return Err(CaptureError::Failed(
                "ScreenCaptureKit screenshots need macOS 14 or later; use the screencapture \
                 grabber"
                    .to_owned(),
            ));
        }
        if !CGPreflightScreenCaptureAccess() {
            // Lists the app in System Settings and shows the prompt once.
            let _ = CGRequestScreenCaptureAccess();
            autoreleasepool(|_| shareable_content().map(drop))?;
        }
        Ok(Self {
            display,
            options: exclude,
            filter: None,
            invalidator: FilterInvalidator::default(),
        })
    }

    /// Rebuild the content filter before the next grab.
    pub fn invalidate_filter(&self) {
        self.invalidator.invalidate();
    }

    /// A handle to [`ScreenshotGrabber::invalidate_filter`] that stays
    /// usable after the grabber moved to the capture thread.
    pub fn invalidator(&self) -> FilterInvalidator {
        self.invalidator.clone()
    }

    fn build_filter(&self) -> Result<Retained<SCContentFilter>, CaptureError> {
        let content = shareable_content()?;
        // SAFETY (all calls in this block): plain property reads on live
        // ScreenCaptureKit objects.
        let displays = unsafe { content.displays() };
        let sc_display = displays
            .iter()
            .find(|d| unsafe { d.displayID() } == self.display.display_id)
            .ok_or_else(|| {
                CaptureError::NoDisplay(format!(
                    "display {} is not available to ScreenCaptureKit (asleep or disconnected?)",
                    self.display.display_id
                ))
            })?;
        let own = own_pid();
        let none_windows = NSArray::<SCWindow>::new();
        if self.options.exclude_bundle_ids.is_empty() {
            // Exclude our own windows one by one: this works whether or not
            // an unbundled binary is listed among `applications`.
            let mine: Vec<Retained<SCWindow>> = if self.options.exclude_own_process {
                unsafe { content.windows() }
                    .iter()
                    .filter(|w| {
                        unsafe { w.owningApplication() }
                            .is_some_and(|a| unsafe { a.processID() } == own)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let mine = NSArray::from_retained_slice(&mine);
            // SAFETY: designated initializer with valid, non-null arguments.
            return Ok(unsafe {
                SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &sc_display,
                    &mine,
                )
            });
        }
        // Other apps excluded too: the application form (it cannot also
        // exclude single windows), with our own app among them.
        let excluded: Vec<Retained<SCRunningApplication>> = unsafe { content.applications() }
            .iter()
            .filter(|a| {
                let pid = unsafe { a.processID() };
                let bundle = unsafe { a.bundleIdentifier() }.to_string();
                (self.options.exclude_own_process && pid == own)
                    || self
                        .options
                        .exclude_bundle_ids
                        .iter()
                        .any(|b| b.eq_ignore_ascii_case(&bundle))
            })
            .collect();
        let apps = NSArray::from_retained_slice(&excluded);
        // SAFETY: designated initializer with valid, non-null arguments.
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &sc_display,
                &apps,
                &none_windows,
            )
        };
        Ok(filter)
    }

    /// The cached filter, rebuilt when it is old, when asked to, or when our
    /// own on-screen window count changed since it was built. A rebuild
    /// also refreshes the display geometry (resolution or arrangement may
    /// have changed).
    fn filter(&mut self) -> Result<Retained<SCContentFilter>, CaptureError> {
        let own_windows = if self.options.exclude_own_process {
            own_window_count()
        } else {
            0
        };
        let forced = self.invalidator.take();
        if let Some(c) = self
            .filter
            .as_ref()
            .filter(|c| !forced && c.built.elapsed() < FILTER_TTL && c.own_windows == own_windows)
        {
            return Ok(c.filter.clone());
        }
        self.filter = None;
        let filter = self.build_filter()?;
        let fresh = super::displays::geometry(self.display.display_id);
        if fresh.width_pt > 0.0 && fresh.height_pt > 0.0 {
            self.display = fresh;
        }
        self.filter = Some(CachedFilter {
            filter: filter.clone(),
            built: Instant::now(),
            own_windows,
        });
        Ok(filter)
    }

    fn capture(
        &self,
        filter: &SCContentFilter,
        width: u32,
        height: u32,
    ) -> Result<CFRetained<CGImage>, CaptureError> {
        // SAFETY (setters): plain property writes on a fresh configuration.
        let cfg = unsafe { SCStreamConfiguration::new() };
        unsafe {
            cfg.setWidth(width as usize);
            cfg.setHeight(height as usize);
            cfg.setShowsCursor(self.options.shows_cursor);
            cfg.setScalesToFit(true);
            cfg.setPixelFormat(PIXEL_FORMAT_BGRA);
        }
        let (tx, rx) = mpsc::channel::<Delivery<CFRetained<CGImage>>>();
        let handler = RcBlock::new(move |image: *mut CGImage, err: *mut NSError| {
            let msg = match std::ptr::NonNull::new(image) {
                // SAFETY: a non-null image is valid for this call; retaining
                // it keeps it alive after the handler returns.
                Some(img) => Ok(unsafe { CFRetained::retain(img) }),
                None => Err(error_parts(err).unwrap_or((0, "no image".to_owned()))),
            };
            let _ = tx.send(msg);
        });
        // SAFETY: valid filter and configuration; the handler matches the
        // declared block signature.
        unsafe {
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                filter,
                &cfg,
                Some(&handler),
            );
        }
        match rx.recv_timeout(SCK_TIMEOUT) {
            Ok(Ok(img)) => Ok(img),
            Ok(Err((code, text))) => Err(describe(code, &text)),
            Err(_) => Err(CaptureError::Failed(
                "ScreenCaptureKit screenshot timed out".to_owned(),
            )),
        }
    }
}

/// Copy a `CGImage` into packed RGBA8, reusing `out`'s buffer.
fn image_to_rgba(img: &CGImage, out: &mut RawImage) -> Result<(), CaptureError> {
    let w = CGImage::width(Some(img));
    let h = CGImage::height(Some(img));
    let bpr = CGImage::bytes_per_row(Some(img));
    let layout = layout_from_bitmap_info(
        CGImage::bits_per_pixel(Some(img)),
        CGImage::bits_per_component(Some(img)),
        CGImage::bitmap_info(Some(img)).0,
    )
    .ok_or_else(|| CaptureError::Failed("unsupported screenshot pixel format".to_owned()))?;
    let provider = CGImage::data_provider(Some(img))
        .ok_or_else(|| CaptureError::Failed("screenshot has no pixel data".to_owned()))?;
    let data = CGDataProvider::data(Some(&provider))
        .ok_or_else(|| CaptureError::Failed("cannot read screenshot pixels".to_owned()))?;
    // SAFETY: `data` is our own immutable copy (CGDataProviderCopyData) and
    // is not mutated while the slice is alive.
    let bytes = unsafe { data.as_bytes_unchecked() };
    let width =
        u32::try_from(w).map_err(|_| CaptureError::Failed("screenshot too wide".to_owned()))?;
    let height =
        u32::try_from(h).map_err(|_| CaptureError::Failed("screenshot too tall".to_owned()))?;
    to_rgba_into(bytes, w, h, bpr, layout, &mut out.rgba).ok_or_else(|| {
        CaptureError::Failed("screenshot buffer is smaller than its geometry".to_owned())
    })?;
    out.width = width;
    out.height = height;
    Ok(())
}

impl ScreenshotGrabber {
    fn grab_once(&mut self, max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
        let filter = self.filter()?;
        let px_w = (self.display.width_pt * self.display.scale)
            .round()
            .max(1.0) as u32;
        let px_h = (self.display.height_pt * self.display.scale)
            .round()
            .max(1.0) as u32;
        let (w, h) = fit_size(px_w, px_h, max_edge);
        let result = self.capture(&filter, w, h);
        if result.is_err() {
            // The display or the apps may have changed: rebuild next time.
            self.filter = None;
        }
        image_to_rgba(&*result?, out)
    }
}

impl ScreenGrabber for ScreenshotGrabber {
    fn name(&self) -> &str {
        "screencapturekit"
    }

    fn display(&self) -> DisplayGeometry {
        self.display.clone()
    }

    /// The geometry may change after a filter rebuild (see
    /// [`ScreenshotGrabber::filter`]); callers should read
    /// [`ScreenGrabber::display`] after each grab.
    fn grab_into(&mut self, max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
        // A long-lived capture thread has no pool of its own: free what the
        // frameworks autorelease on every grab.
        autoreleasepool(|_| self.grab_once(max_edge, out))
    }
}
