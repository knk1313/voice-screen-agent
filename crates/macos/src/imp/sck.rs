//! ScreenCaptureKit(`SCScreenshotManager`、macOS 14 以降)によるワンショットの
//! スクリーンショット。GPU が要求サイズに縮小するので、5K ディスプレイでも、
//! 1280 px のものとコストはほぼ同じである。
//!
//! 自分たちのウィンドウ(オーバーレイ)と、守るプロセス(`GrabOptions::exclude_pids`。
//! `vsa serve --protect-pid` のメニューバーのアプリ)のウィンドウは、画像に決して写っては
//! ならない。モデルがそれを読んで押そうとし、その動きで変化の検出も起きてしまう。macOS 15.4 以降、
//! ScreenCaptureKit は共有タイプが `none` のウィンドウもキャプチャするので、それを
//! 除外できるのは content filter だけになる。filter は自分たちのウィンドウを1つずつ除外し、
//! 画面上の自分たちのウィンドウ数が変わるとすぐに作り直す(オーバーレイは、grabber を
//! 作った後に現れることがある)。ScreenCaptureKit が、ウィンドウサーバーが表示している
//! よりも少ない数の自分たちのウィンドウを列挙する場合、filter は代わりにアプリ全体を
//! 除外する。アプリも列挙されない場合、filter はキャッシュせず、macOS 15.4 以降でそうした
//! 作成が3回続くと、grab を拒否する(`crate::exclusion` を参照)。
//!
//! 画像は ScreenCaptureKit によって sRGB に変換される(内蔵パネルのディスプレイ自身の
//! 色空間は Display P3 で、モデルは sRGB を期待する)。
//!
//! ピクセル: `CGImage` から取り出すコピーは `CGDataProviderCopyData` による1回だけ
//! (画像 API は借用でのアクセスを提供しない)。それを呼び出し側のバッファにその場で
//! 変換する。コピーなしの経路には、`captureSampleBuffer` と、ロックした
//! `CVPixelBuffer` が必要になる。

use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyClass;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGDataProvider, CGImage, CGMainDisplayID, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess, kCGColorSpaceSRGB,
};
use objc2_foundation::{NSArray, NSError, NSOperatingSystemVersion, NSProcessInfo};
use objc2_screen_capture_kit::{
    SCContentFilter, SCRunningApplication, SCScreenshotManager, SCShareableContent,
    SCStreamConfiguration, SCWindow,
};
use vsa_types::fit_size;
use vsa_types::frame::{CaptureError, DisplayGeometry, RawImage, ScreenGrabber};

use crate::exclusion::{
    ExclusionForm, OwnerWindows, UnsureCount, excluded_pids, exclusion_form_for,
};
use crate::pixels::{layout_from_bitmap_info, to_rgba_into};
use crate::windows::window_count;
use crate::{DisplaySwitch, FilterInvalidator, GrabOptions};

/// ScreenCaptureKit の completion handler を待つ時間。filter を作り直す grab は2回
/// 待つので、キャプチャスレッドが止まるのは最大でも約4秒になる。
const SCK_TIMEOUT: Duration = Duration::from_secs(2);
/// content filter を再利用する時間(除外したアプリのウィンドウは現れたり消えたり
/// するので、ときどき作り直す)。
const FILTER_TTL: Duration = Duration::from_secs(5);
/// `SCStreamErrorUserDeclined`。
const SC_ERROR_USER_DECLINED: isize = -3801;
/// `kCVPixelFormatType_32BGRA`。
const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");

const PERMISSION_HELP: &str = "grant Screen Recording to this app (System Settings > Privacy & \
     Security > Screen & System Audio Recording), then restart it";

/// completion handler から、待っているスレッドに渡す Objective-C オブジェクト。
/// 送る側は参照を手放し、使うのは受け取る側だけである。
struct Handoff<T>(T);

// SAFETY: 値は move されるだけで共有されない。completion handler はそれを retain して
// 送り、コピーは保持しない。ScreenCaptureKit の結果オブジェクトは、届いた後は
// 不変である。
unsafe impl<T> Send for Handoff<T> {}

/// キャッシュした filter。grab するスレッドでだけ再利用する。
struct CachedFilter {
    filter: Retained<SCContentFilter>,
    built: Instant,
    /// 作ったときの、除くプロセスごとの画面上のウィンドウ数。
    own_windows: Vec<(i32, usize)>,
    /// 表示しているすべてのウィンドウをカバーしている。不確実な filter は再利用しない。
    complete: bool,
}

// SAFETY: SCContentFilter は、何をキャプチャするかの不変の記述で、grabber が排他的に
// 所有し、一度に1つのスレッドからしか使わない。
unsafe impl Send for CachedFilter {}

/// `SCScreenshotManager` による [`ScreenGrabber`]。
pub struct ScreenshotGrabber {
    display: DisplayGeometry,
    options: GrabOptions,
    filter: Option<CachedFilter>,
    invalidator: FilterInvalidator,
    switch: DisplaySwitch,
    /// 自分たちのウィンドウをカバーできなかった filter の連続回数。
    unsure: UnsureCount,
    /// grabber を作ったときに Screen Recording の事前チェックが否定だった。その場合の
    /// ScreenCaptureKit のタイムアウトは、おそらく許可のプロンプトが開いていることを
    /// 意味する。
    preflight_denied: bool,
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
    // SAFETY: completion handler の error 引数は、nil か、呼び出しの間有効な NSError である。
    let err = unsafe { err.as_ref() }?;
    Some((err.code(), err.localizedDescription().to_string()))
}

type Delivery<T> = Result<T, (isize, String)>;

/// ScreenCaptureKit のタイムアウトが意味すること。事前チェックが拒否された場合、
/// プロンプトが開いている間、システムは completion handler を保留する。
fn timed_out(what: &str, preflight_denied: bool) -> CaptureError {
    if preflight_denied {
        CaptureError::Permission(PERMISSION_HELP.to_owned())
    } else {
        CaptureError::Failed(format!("{what} timed out"))
    }
}

/// macOS 15.4 以降なら true。ScreenCaptureKit が共有タイプ `none` のウィンドウも
/// キャプチャするので、自分たちのウィンドウを除外できるのは filter だけになる。
fn captures_unshared_windows() -> bool {
    NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion {
        majorVersion: 15,
        minorVersion: 4,
        patchVersion: 0,
    })
}

/// 現在の共有可能なコンテンツ(ディスプレイと実行中のアプリ)。
fn shareable_content(preflight_denied: bool) -> Result<Retained<SCShareableContent>, CaptureError> {
    let (tx, rx) = mpsc::channel::<Delivery<Handoff<Retained<SCShareableContent>>>>();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        // SAFETY: `content` は nil か、この呼び出しの間有効なオブジェクトである。retain
        // すると、handler が戻った後も生き続ける。
        let msg = match unsafe { Retained::retain(content) } {
            Some(c) => Ok(Handoff(c)),
            None => Err(error_parts(err).unwrap_or((0, "no shareable content".to_owned()))),
        };
        let _ = tx.send(msg);
    });
    // SAFETY: handler は宣言されたブロックのシグネチャに合い、呼ばれるまで
    // ScreenCaptureKit が生かしておく。
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, true, &handler,
        );
    }
    match rx.recv_timeout(SCK_TIMEOUT) {
        Ok(Ok(Handoff(c))) => Ok(c),
        Ok(Err((code, text))) => Err(describe(code, &text)),
        Err(_) => Err(timed_out("ScreenCaptureKit", preflight_denied)),
    }
}

/// ScreenCaptureKit とウィンドウ一覧が報告する形での、自分たちのプロセス ID。
fn own_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(-1)
}

/// 除くプロセスごとの、画面上のウィンドウの数(ウィンドウ一覧の呼び出し1回)。
fn owner_window_counts(pids: &[i32]) -> Vec<(i32, usize)> {
    if pids.is_empty() {
        return Vec::new();
    }
    let windows = super::on_screen_windows();
    pids.iter()
        .map(|p| (*p, window_count(&windows, *p)))
        .collect()
}

impl ScreenshotGrabber {
    /// ScreenCaptureKit のスクリーンショットが使えない場合(macOS 14 より前)、または
    /// Screen Recording が拒否されている場合は失敗する。事前チェックの失敗は
    /// ヒントにすぎない。依頼を1回表示し、その後で ScreenCaptureKit 自身に尋ね、
    /// その答えで決まる。
    pub fn new(display: DisplayGeometry, exclude: GrabOptions) -> Result<Self, CaptureError> {
        // コマンドラインツールでは、Core Graphics が初期化される前に SCContentFilter を
        // 作ると abort する(CGS_REQUIRE_INIT)。この呼び出しが初期化する。
        let _ = CGMainDisplayID();
        if AnyClass::get(c"SCScreenshotManager").is_none() {
            return Err(CaptureError::Failed(
                "ScreenCaptureKit screenshots need macOS 14 or later; use the screencapture \
                 grabber"
                    .to_owned(),
            ));
        }
        let preflight_denied = !CGPreflightScreenCaptureAccess();
        if preflight_denied {
            // アプリをシステム設定に一覧表示し、プロンプトを1回表示する。
            let _ = CGRequestScreenCaptureAccess();
            autoreleasepool(|_| shareable_content(true).map(drop))?;
        }
        Ok(Self {
            display,
            options: exclude,
            filter: None,
            invalidator: FilterInvalidator::default(),
            switch: DisplaySwitch::default(),
            unsure: UnsureCount::default(),
            preflight_denied,
        })
    }

    /// 次の grab の前に content filter を作り直す。
    pub fn invalidate_filter(&self) {
        self.invalidator.invalidate();
    }

    /// [`ScreenshotGrabber::invalidate_filter`] へのハンドル。grabber がキャプチャ
    /// スレッドに移った後でも使える。
    pub fn invalidator(&self) -> FilterInvalidator {
        self.invalidator.clone()
    }

    /// 撮るディスプレイを変えるハンドル。
    pub fn display_switch(&self) -> DisplaySwitch {
        self.switch.clone()
    }

    /// 画像から除くプロセス。自分自身(除くとき)と、守るプロセス。
    fn owner_pids(&self) -> Vec<i32> {
        let own = self.options.exclude_own_process.then(own_pid);
        excluded_pids(own, &self.options.exclude_pids)
    }

    /// 自分たちのディスプレイ向けの、除くプロセスのウィンドウ(と `exclude_bundle_ids` の
    /// アプリ)を除外する filter を作る。`shown`(除くプロセスごとの画面上のウィンドウ数)の
    /// すべてをどれだけ確実にカバーしているかを返す。
    fn build_filter(
        &self,
        shown: &[(i32, usize)],
    ) -> Result<(Retained<SCContentFilter>, ExclusionForm), CaptureError> {
        let content = shareable_content(self.preflight_denied)?;
        // SAFETY (all calls in this block): 生きた ScreenCaptureKit のオブジェクトに対する、
        // 単なるプロパティの読み取り。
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
        // SAFETY: 上と同じ。
        let apps = unsafe { content.applications() };
        let owner_apps: Vec<Retained<SCRunningApplication>> = apps
            .iter()
            .filter(|a| {
                let pid = unsafe { a.processID() };
                shown.iter().any(|(p, _)| *p == pid)
            })
            .collect();
        let app_listed = |pid: i32| owner_apps.iter().any(|a| unsafe { a.processID() } == pid);
        let none_windows = NSArray::<SCWindow>::new();
        if self.options.exclude_bundle_ids.is_empty() {
            // 除くプロセスのウィンドウを1つずつ。bundle のないバイナリが `applications` に
            // 列挙されているかどうかにかかわらず、これは動く。
            let mine: Vec<Retained<SCWindow>> = unsafe { content.windows() }
                .iter()
                .filter(|w| {
                    unsafe { w.owningApplication() }.is_some_and(|a| {
                        let pid = unsafe { a.processID() };
                        shown.iter().any(|(p, _)| *p == pid)
                    })
                })
                .collect();
            let owners: Vec<OwnerWindows> = shown
                .iter()
                .map(|(pid, count)| OwnerWindows {
                    shown: *count,
                    listed: mine
                        .iter()
                        .filter(|w| {
                            unsafe { w.owningApplication() }
                                .is_some_and(|a| unsafe { a.processID() } == *pid)
                        })
                        .count(),
                    app_listed: app_listed(*pid),
                })
                .collect();
            let form = exclusion_form_for(&owners);
            if form == ExclusionForm::Application {
                let excluded = NSArray::from_retained_slice(&owner_apps);
                // SAFETY: designated initializer に、有効で null でない引数を渡している。
                let filter = unsafe {
                    SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                        SCContentFilter::alloc(),
                        &sc_display,
                        &excluded,
                        &none_windows,
                    )
                };
                return Ok((filter, form));
            }
            let mine = NSArray::from_retained_slice(&mine);
            // SAFETY: designated initializer に、有効で null でない引数を渡している。
            let filter = unsafe {
                SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &sc_display,
                    &mine,
                )
            };
            return Ok((filter, form));
        }
        // 他のアプリも除外する場合: アプリ単位の形にする(同時に個別のウィンドウは
        // 除外できない)。その中に除くプロセスのアプリも含める。
        let mut excluded: Vec<Retained<SCRunningApplication>> = apps
            .iter()
            .filter(|a| {
                let bundle = unsafe { a.bundleIdentifier() }.to_string();
                self.options
                    .exclude_bundle_ids
                    .iter()
                    .any(|b| b.eq_ignore_ascii_case(&bundle))
            })
            .collect();
        let form = if shown.iter().all(|(_, n)| *n == 0) {
            ExclusionForm::Windows
        } else if shown.iter().all(|(p, n)| *n == 0 || app_listed(*p)) {
            ExclusionForm::Application
        } else {
            ExclusionForm::Unsure
        };
        for app in owner_apps {
            let pid = unsafe { app.processID() };
            if !excluded.iter().any(|a| unsafe { a.processID() } == pid) {
                excluded.push(app);
            }
        }
        let apps = NSArray::from_retained_slice(&excluded);
        // SAFETY: designated initializer に、有効で null でない引数を渡している。
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &sc_display,
                &apps,
                &none_windows,
            )
        };
        Ok((filter, form))
    }

    /// キャッシュした filter。古い場合、不完全な場合、要求された場合、または作成後に
    /// 除くプロセスの画面上のウィンドウ数が変わった場合に作り直す。作り直すときは、
    /// ディスプレイのジオメトリも更新する(解像度や配置が変わっているかもしれない)。
    fn filter(&mut self) -> Result<Retained<SCContentFilter>, CaptureError> {
        let shown = owner_window_counts(&self.owner_pids());
        let forced = self.invalidator.take();
        if let Some(c) = self.filter.as_ref().filter(|c| {
            !forced && c.complete && c.built.elapsed() < FILTER_TTL && c.own_windows == shown
        }) {
            return Ok(c.filter.clone());
        }
        self.filter = None;
        let (filter, form) = self.build_filter(&shown)?;
        if self.unsure.record(form, captures_unshared_windows()) {
            return Err(CaptureError::Failed(
                "our own windows (the overlay, or the menu bar app given with --protect-pid) are \
                 not listed by ScreenCaptureKit, so they cannot be left out of the screenshot; \
                 run without --overlay, or restart the app"
                    .to_owned(),
            ));
        }
        let fresh = super::displays::geometry(self.display.display_id);
        if fresh.width_pt > 0.0 && fresh.height_pt > 0.0 {
            self.display = fresh;
        }
        self.filter = Some(CachedFilter {
            filter: filter.clone(),
            built: Instant::now(),
            own_windows: shown,
            complete: form != ExclusionForm::Unsure,
        });
        Ok(filter)
    }

    fn capture(
        &self,
        filter: &SCContentFilter,
        width: u32,
        height: u32,
    ) -> Result<CFRetained<CGImage>, CaptureError> {
        // SAFETY (setters): 新しい configuration に対する、単なるプロパティの書き込み。
        let cfg = unsafe { SCStreamConfiguration::new() };
        unsafe {
            cfg.setWidth(width as usize);
            cfg.setHeight(height as usize);
            cfg.setShowsCursor(self.options.shows_cursor);
            cfg.setScalesToFit(true);
            cfg.setPixelFormat(PIXEL_FORMAT_BGRA);
            // ディスプレイ自身の色空間ではなく、sRGB のピクセルにする。定数は
            // CoreGraphics がエクスポートする CFString で、プロセスの間生きている。
            cfg.setColorSpaceName(kCGColorSpaceSRGB);
        }
        let (tx, rx) = mpsc::channel::<Delivery<CFRetained<CGImage>>>();
        let handler = RcBlock::new(move |image: *mut CGImage, err: *mut NSError| {
            let msg = match std::ptr::NonNull::new(image) {
                // SAFETY: null でない image は、この呼び出しの間有効である。retain すると、
                // handler が戻った後も生き続ける。
                Some(img) => Ok(unsafe { CFRetained::retain(img) }),
                None => Err(error_parts(err).unwrap_or((0, "no image".to_owned()))),
            };
            let _ = tx.send(msg);
        });
        // SAFETY: 有効な filter と configuration。handler は宣言されたブロックの
        // シグネチャに合う。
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
            Err(_) => Err(timed_out(
                "ScreenCaptureKit screenshot",
                self.preflight_denied,
            )),
        }
    }
}

/// `CGImage` を、パディングなしの RGBA8 にコピーする。`out` のバッファを再利用する。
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
    // SAFETY: `data` は自分たちの不変のコピー(CGDataProviderCopyData)で、slice が
    // 生きている間は変更されない。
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
        if let Some(display) = self.switch.take() {
            // filter はディスプレイごとのものなので、作り直す。
            self.display = display;
            self.filter = None;
        }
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
            // ディスプレイやアプリが変わったかもしれない。次回に作り直す。
            self.filter = None;
        } else {
            // ScreenCaptureKit が答えた。以降のタイムアウトは、プロンプトではない。
            self.preflight_denied = false;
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

    /// ジオメトリは、filter の作り直しの後に変わることがある([`ScreenshotGrabber::filter`]
    /// を参照)。呼び出し側は、grab のたびに [`ScreenGrabber::display`] を読むべきである。
    fn grab_into(&mut self, max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
        // 長く生きるキャプチャスレッドには自前の pool がない。grab のたびに、フレームワークが
        // autorelease するものを解放する。
        autoreleasepool(|_| self.grab_once(max_edge, out))
    }
}
