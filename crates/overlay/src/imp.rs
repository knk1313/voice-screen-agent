//! macOS: one transparent, click-through window per screen, drawn with
//! AppKit vector calls from the platform-free layout.
//!
//! Threading: everything here runs on the main thread (`MainThreadMarker`)
//! except the waker, which any thread may call. Other threads only touch the
//! message queue in [`crate::handle`] and then call the waker, which posts an
//! application-defined `NSEvent` to the app (`postEvent:atStart:` is
//! documented as callable from secondary threads). The main thread runs its
//! own event loop: it handles the queue, renders, then sleeps in
//! `nextEventMatchingMask` until an event (such as that wake event) arrives
//! or the next scheduled time (a scene expiry or the 1 s screen check).
//!
//! The main dispatch queue keeps running: `nextEventMatchingMask` runs the
//! main run loop in the default mode while it waits, and the run loop drains
//! the main dispatch queue in the common modes (which include the default
//! mode). So work that other crates dispatch to the main queue (for example
//! keyboard-layout lookups) runs while the overlay waits.
//!
//! Objective-C exceptions from AppKit calls (window set-up, event dispatch,
//! drawing) are caught with `objc2::exception::catch` and the step is
//! skipped. This only works when the binary unwinds on panic; with
//! `panic = "abort"` an exception still ends the process.

use std::cell::RefCell;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Instant;

use objc2::exception::catch;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSBezierPath, NSColor,
    NSCompositingOperation, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSLineCapStyle, NSLineJoinStyle,
    NSRectFillUsingOperation, NSResponder, NSScreen, NSScreenSaverWindowLevel, NSStringDrawing,
    NSView, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_foundation::{
    NSAttributedStringKey, NSDate, NSDefaultRunLoopMode, NSDictionary, NSObject, NSPoint, NSRect,
    NSSize, NSString,
};
use vsa_types::AgentState;

use crate::handle::{Receiver, Waker, channel};
use crate::layout::{DrawOp, FONT_SIZE, MARKER_RADIUS, PillKind, layout};
use crate::scene::Scene;
use crate::schedule::{SCREEN_CHECK_SECONDS, wait_seconds};
use crate::screens::{AppKitRect, ScreenGeom, screens_from_appkit};
use crate::{OverlayError, OverlayHandle};

/// `data1` of the application-defined event the waker posts ("vsaw").
const WAKE_DATA1: isize = 0x7673_6177;
/// Most events dispatched in one pass before the loop looks at its queue.
const MAX_EVENTS_PER_PASS: usize = 64;

type TextAttributes = NSDictionary<NSAttributedStringKey, AnyObject>;

/// Create the overlay. Nothing touches AppKit until [`OverlayApp::run`].
pub fn overlay() -> Result<(OverlayHandle, OverlayApp), OverlayError> {
    let (handle, rx) = channel();
    Ok((
        handle,
        OverlayApp {
            rx,
            on_windows_changed: None,
        },
    ))
}

/// The main-thread half of the overlay.
pub struct OverlayApp {
    rx: Receiver,
    on_windows_changed: Option<Box<dyn Fn() + Send>>,
}

impl std::fmt::Debug for OverlayApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OverlayApp")
            .field("rx", &self.rx)
            .field("on_windows_changed", &self.on_windows_changed.is_some())
            .finish()
    }
}

impl OverlayApp {
    /// Call `f` on the main thread each time the overlay windows were
    /// created or rebuilt (at start and when displays change). The capture
    /// side uses it to rebuild its content filter, since `sharingType = none`
    /// no longer keeps windows out of ScreenCaptureKit on recent macOS.
    pub fn on_windows_changed(mut self, f: Box<dyn Fn() + Send>) -> Self {
        self.on_windows_changed = Some(f);
        self
    }

    /// Run the overlay until [`OverlayHandle::quit`] is called. Must be
    /// called on the main thread (the process's first thread); otherwise
    /// returns [`OverlayError::NotMainThread`] at once.
    ///
    /// Sets the accessory activation policy (no Dock icon, never activates),
    /// shows one click-through window per screen and runs the AppKit event
    /// loop. The windows are closed before it returns.
    pub fn run(self) -> Result<(), OverlayError> {
        let mtm = MainThreadMarker::new().ok_or(OverlayError::NotMainThread)?;
        let app = NSApplication::sharedApplication(mtm);
        guarded("finishing launch", || {
            app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            app.finishLaunching();
        });
        self.rx.set_waker(Some(waker(&app)));

        let attrs = text_attributes();
        let start = Instant::now();
        let clock = || start.elapsed().as_secs_f64();
        let mut state = LoopState {
            scene: Scene::new(),
            frames: Vec::new(),
            geoms: Vec::new(),
            windows: Vec::new(),
            next_screen_check: 0.0,
        };

        loop {
            let keep_going = autoreleasepool(|_| {
                let now = clock();
                let mut changed = false;
                for msg in self.rx.drain() {
                    changed |= state.scene.apply(msg, now);
                }
                changed |= state.scene.tick(now);
                if self.rx.quit_requested() || state.scene.quit() {
                    return false;
                }
                if now >= state.next_screen_check {
                    state.next_screen_check = now + SCREEN_CHECK_SECONDS;
                    if state.refresh_screens(mtm, &attrs) {
                        changed = true;
                        if let Some(f) = &self.on_windows_changed {
                            f();
                        }
                    }
                }
                if changed {
                    state.render(&attrs);
                }
                let wait =
                    wait_seconds(clock(), state.scene.next_expiry(), state.next_screen_check);
                pump_events(&app, wait);
                true
            });
            if !keep_going {
                break;
            }
        }

        self.rx.set_waker(None);
        for w in state.windows.drain(..) {
            close_window(&w.window);
        }
        Ok(())
    }
}

/// The application object, usable as a wake-up target from any thread.
struct AppPtr(*const NSApplication);

// SAFETY: the pointer is only used to send `postEvent:atStart:`, which
// AppKit documents as callable from secondary threads. `NSApp` is a
// process-wide singleton that is never deallocated, so the pointer stays
// valid for the life of the process.
unsafe impl Send for AppPtr {}
// SAFETY: as above; the pointer is never written through.
unsafe impl Sync for AppPtr {}

impl AppPtr {
    fn post(&self, event: &NSEvent) {
        // SAFETY: see the `Send` impl: the singleton outlives every caller,
        // and posting an event is allowed from any thread.
        let app = unsafe { &*self.0 };
        guarded("posting the wake event", || {
            app.postEvent_atStart(event, false)
        });
    }
}

/// A waker that posts one application-defined event to the app, which makes
/// the main thread's `nextEventMatchingMask` return at once.
fn waker(app: &Retained<NSApplication>) -> Waker {
    let target = AppPtr(Retained::as_ptr(app));
    Arc::new(move || {
        // The calling thread may have no autorelease pool of its own.
        autoreleasepool(|_| {
            let event = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::ApplicationDefined,
                NSPoint::new(0.0, 0.0),
                NSEventModifierFlags::empty(),
                0.0,
                0,
                None,
                0,
                WAKE_DATA1,
                0,
            );
            if let Some(event) = event {
                target.post(&event);
            }
        });
    })
}

/// True for the event our waker posts. The type is checked first because
/// `data1` raises for most event types.
fn is_wake_event(event: &NSEvent) -> bool {
    event.r#type() == NSEventType::ApplicationDefined && event.data1() == WAKE_DATA1
}

/// Wait up to `wait` seconds for AppKit events, then dispatch every event
/// already queued without waiting again. Wake events are swallowed: their
/// only job is to make this return.
fn pump_events(app: &NSApplication, wait: f64) {
    // SAFETY: `NSDefaultRunLoopMode` is an immutable NSString constant
    // exported by Foundation, valid for the life of the process.
    let mode = unsafe { NSDefaultRunLoopMode };
    let mut until = NSDate::dateWithTimeIntervalSinceNow(wait);
    for _ in 0..MAX_EVENTS_PER_PASS {
        let next = catch(AssertUnwindSafe(|| {
            app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&until),
                mode,
                true,
            )
        }));
        let Ok(Some(event)) = next else {
            break;
        };
        until = NSDate::distantPast();
        let wake = catch(AssertUnwindSafe(|| is_wake_event(&event))).unwrap_or(false);
        if !wake {
            guarded("dispatching an event", || app.sendEvent(&event));
        }
    }
    guarded("updating windows", || app.updateWindows());
}

/// Run `f`, turning an Objective-C exception into a skipped step (with a
/// note on stderr) instead of an abort.
fn guarded(what: &str, f: impl FnOnce()) {
    if catch(AssertUnwindSafe(f)).is_err() {
        eprintln!("vsa-overlay: an AppKit exception while {what} was ignored");
    }
}

fn close_window(window: &NSWindow) {
    guarded("closing a window", || {
        window.orderOut(None);
        window.close();
    });
}

struct LoopState {
    scene: Scene,
    frames: Vec<NSRect>,
    geoms: Vec<ScreenGeom>,
    windows: Vec<ScreenWindow>,
    /// Scene time of the next screen-layout check.
    next_screen_check: f64,
}

impl LoopState {
    /// Re-read the screens; rebuild the windows when they changed (or when a
    /// window could not be made last time). Returns true when windows were
    /// rebuilt.
    fn refresh_screens(&mut self, mtm: MainThreadMarker, attrs: &Retained<TextAttributes>) -> bool {
        let Ok(frames) = catch(AssertUnwindSafe(|| {
            NSScreen::screens(mtm)
                .to_vec()
                .iter()
                .map(|s| s.frame())
                .collect::<Vec<NSRect>>()
        })) else {
            return false;
        };
        if frames == self.frames && frames.len() == self.windows.len() {
            return false;
        }
        for w in self.windows.drain(..) {
            close_window(&w.window);
        }
        let rects: Vec<AppKitRect> = frames
            .iter()
            .map(|f| AppKitRect::new(f.origin.x, f.origin.y, f.size.width, f.size.height))
            .collect();
        self.geoms = screens_from_appkit(&rects);
        self.windows = frames
            .iter()
            .enumerate()
            .filter_map(|(screen, f)| {
                let made = catch(AssertUnwindSafe(|| {
                    ScreenWindow::new(mtm, screen, *f, attrs)
                }));
                if made.is_err() {
                    eprintln!("vsa-overlay: an AppKit exception while making a window was ignored");
                }
                made.ok()
            })
            .collect();
        self.frames = frames;
        true
    }

    fn render(&self, attrs: &TextAttributes) {
        let measure = |text: &str| measure_text(text, attrs);
        for w in &self.windows {
            let ops = layout(&self.scene, &self.geoms, w.screen, &measure);
            w.view.set_ops(ops);
            guarded("drawing", || {
                w.view.setNeedsDisplay(true);
                w.window.displayIfNeeded();
            });
        }
    }
}

/// One overlay window and its view, for screen `screen` of the layout.
struct ScreenWindow {
    screen: usize,
    window: Retained<NSWindow>,
    view: Retained<OverlayView>,
}

impl ScreenWindow {
    /// A borderless, transparent window covering `frame` (AppKit screen
    /// coordinates) that ignores the mouse, sits above normal windows and
    /// menus, joins every space and asks to be left out of screen capture
    /// (`sharingType = none`; recent macOS ignores this for ScreenCaptureKit,
    /// so the capture side also filters our process, see
    /// [`OverlayApp::on_windows_changed`]). Borderless windows never become
    /// key or main.
    fn new(
        mtm: MainThreadMarker,
        screen: usize,
        frame: NSRect,
        attrs: &Retained<TextAttributes>,
    ) -> Self {
        // SAFETY: the window is created outside a window controller, so
        // `releasedWhenClosed` is turned off right below, before it can ever
        // be closed; we keep our own strong reference.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: see above; we own the window and close it ourselves.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setIgnoresMouseEvents(true);
        window.setHidesOnDeactivate(false);
        window.setLevel(NSScreenSaverWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setSharingType(NSWindowSharingType::None);

        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
        let view = OverlayView::new(mtm, bounds, Retained::clone(attrs));
        let content: &NSView = &view;
        window.setContentView(Some(content));
        window.setFrame_display(frame, false);
        window.orderFrontRegardless();
        Self {
            screen,
            window,
            view,
        }
    }
}

#[derive(Debug)]
struct ViewIvars {
    ops: RefCell<Vec<DrawOp>>,
    attrs: Retained<TextAttributes>,
}

define_class!(
    // SAFETY:
    // - NSView has no subclassing requirements beyond correct method
    //   signatures, which the two overrides below have.
    // - `OverlayView` does not implement `Drop`.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    struct OverlayView;

    impl OverlayView {
        // SAFETY: `isFlipped` takes no arguments and returns BOOL.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // SAFETY: `drawRect:` takes an NSRect and returns void.
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            self.draw(dirty);
        }
    }
);

impl OverlayView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        attrs: Retained<TextAttributes>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ViewIvars {
            ops: RefCell::new(Vec::new()),
            attrs,
        });
        // SAFETY: `initWithFrame:` is NSView's designated initializer; it
        // takes an NSRect and returns the initialised view.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn set_ops(&self, ops: Vec<DrawOp>) {
        if let Ok(mut current) = self.ivars().ops.try_borrow_mut() {
            *current = ops;
        }
    }

    /// Clear `dirty` and draw the current ops. Each AppKit step runs under
    /// its own exception catch, right where it is called, so an exception
    /// never unwinds out through AppKit's drawing machinery; a failed shape
    /// is skipped and the rest still draw.
    fn draw(&self, dirty: NSRect) {
        // Start from fully transparent pixels.
        if catch(|| NSRectFillUsingOperation(dirty, NSCompositingOperation::Clear)).is_err() {
            return;
        }
        let Ok(ops) = self.ivars().ops.try_borrow() else {
            return;
        };
        let attrs = &self.ivars().attrs;
        for op in ops.iter() {
            // Errors are not printed here: drawing repeats, and one line per
            // frame would flood stderr.
            let _ = catch(AssertUnwindSafe(|| draw_op(op, attrs)));
        }
    }
}

const ACCENT: u32 = 0xFF6233;
const DARK: u32 = 0x15171C;

fn color(hex: u32, alpha: f64) -> Retained<NSColor> {
    let r = f64::from((hex >> 16) & 0xFF) / 255.0;
    let g = f64::from((hex >> 8) & 0xFF) / 255.0;
    let b = f64::from(hex & 0xFF) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, alpha)
}

fn pill_color(kind: PillKind) -> Retained<NSColor> {
    match kind {
        PillKind::Label => color(ACCENT, 0.95),
        PillKind::State(AgentState::Paused) => color(0xC27C00, 0.92),
        PillKind::State(AgentState::Error) => color(0xD12A4C, 0.92),
        PillKind::State(AgentState::Done) => color(0x17895B, 0.92),
        PillKind::State(_) | PillKind::Say => color(DARK, 0.85),
    }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn oval(cx: f64, cy: f64, r: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithOvalInRect(rect(cx - r, cy - r, 2.0 * r, 2.0 * r))
}

fn draw_op(op: &DrawOp, attrs: &TextAttributes) {
    match op {
        DrawOp::Circle { center, radius } => {
            let path = oval(center.x, center.y, *radius);
            path.setLineWidth(3.0);
            color(ACCENT, 1.0).setStroke();
            path.stroke();
        }
        DrawOp::Highlight {
            origin,
            width,
            height,
        } => {
            let r = rect(origin.x - 3.0, origin.y - 3.0, width + 6.0, height + 6.0);
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, 6.0, 6.0);
            color(ACCENT, 0.14).setFill();
            path.fill();
            path.setLineWidth(2.5);
            color(ACCENT, 1.0).setStroke();
            path.stroke();
        }
        DrawOp::Arrow {
            from,
            shaft_end,
            head,
        } => {
            let accent = color(ACCENT, 1.0);
            let line = NSBezierPath::bezierPath();
            line.moveToPoint(NSPoint::new(from.x, from.y));
            line.lineToPoint(NSPoint::new(shaft_end.x, shaft_end.y));
            line.setLineWidth(3.0);
            line.setLineCapStyle(NSLineCapStyle::Round);
            accent.setStroke();
            line.stroke();
            let [a, b, c] = head;
            let tip = NSBezierPath::bezierPath();
            tip.moveToPoint(NSPoint::new(a.x, a.y));
            tip.lineToPoint(NSPoint::new(b.x, b.y));
            tip.lineToPoint(NSPoint::new(c.x, c.y));
            tip.closePath();
            tip.setLineJoinStyle(NSLineJoinStyle::Round);
            accent.setFill();
            tip.fill();
        }
        DrawOp::Marker { center } => {
            let halo = oval(center.x, center.y, MARKER_RADIUS + 1.5);
            halo.setLineWidth(5.0);
            color(0xFFFFFF, 0.9).setStroke();
            halo.stroke();
            let ring = oval(center.x, center.y, MARKER_RADIUS);
            ring.setLineWidth(2.5);
            color(ACCENT, 1.0).setStroke();
            ring.stroke();
            let dot = oval(center.x, center.y, 3.0);
            color(ACCENT, 1.0).setFill();
            dot.fill();
        }
        DrawOp::Pill {
            origin,
            width,
            height,
            text,
            text_origin,
            kind,
        } => {
            let r = rect(origin.x, origin.y, *width, *height);
            let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                r,
                height / 2.0,
                height / 2.0,
            );
            pill_color(*kind).setFill();
            path.fill();
            let s = NSString::from_str(text);
            // SAFETY: `attrs` maps NSFontAttributeName to an NSFont and
            // NSForegroundColorAttributeName to an NSColor, the value types
            // AppKit expects for those keys.
            unsafe {
                s.drawAtPoint_withAttributes(
                    NSPoint::new(text_origin.x, text_origin.y),
                    Some(attrs),
                )
            };
        }
    }
}

/// Text attributes for every pill: semibold system font, white.
fn text_attributes() -> Retained<TextAttributes> {
    let font = NSFont::boldSystemFontOfSize(FONT_SIZE);
    let white = color(0xFFFFFF, 1.0);
    // SAFETY: the attribute-name constants are immutable NSString statics
    // exported by AppKit, valid for the life of the process.
    let (font_key, color_key) = unsafe { (NSFontAttributeName, NSForegroundColorAttributeName) };
    let font_obj: &AnyObject = &font;
    let color_obj: &AnyObject = &white;
    NSDictionary::from_slices(&[font_key, color_key], &[font_obj, color_obj])
}

/// Width and height of one line of `text` drawn with `attrs`.
fn measure_text(text: &str, attrs: &TextAttributes) -> (f64, f64) {
    let s = NSString::from_str(text);
    // SAFETY: see `draw_op`: the dictionary holds an NSFont and an NSColor
    // under their AppKit keys.
    let size = catch(AssertUnwindSafe(|| unsafe {
        s.sizeWithAttributes(Some(attrs))
    }));
    match size {
        Ok(size) if size.width.is_finite() && size.height.is_finite() => (size.width, size.height),
        _ => (0.0, 0.0),
    }
}
