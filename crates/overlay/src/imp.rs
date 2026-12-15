//! macOS: one transparent, click-through window per screen, drawn with
//! AppKit vector calls from the platform-free layout.
//!
//! Threading: everything here runs on the main thread (`MainThreadMarker`).
//! Other threads only touch the message queue in [`crate::handle`]. The
//! main thread runs its own event loop: it waits for AppKit events for at
//! most one tick (~30 Hz), dispatches them, then drains the queue, so no
//! cross-thread wake-up into AppKit is needed.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSBezierPath, NSColor,
    NSCompositingOperation, NSEventMask, NSFont, NSFontAttributeName,
    NSForegroundColorAttributeName, NSLineCapStyle, NSLineJoinStyle, NSRectFillUsingOperation,
    NSResponder, NSScreen, NSScreenSaverWindowLevel, NSStringDrawing, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_foundation::{
    NSAttributedStringKey, NSDate, NSDefaultRunLoopMode, NSDictionary, NSObject, NSPoint, NSRect,
    NSSize, NSString,
};
use vsa_types::AgentState;

use crate::handle::{Receiver, channel};
use crate::layout::{DrawOp, FONT_SIZE, MARKER_RADIUS, PillKind, layout};
use crate::scene::Scene;
use crate::screens::{AppKitRect, ScreenGeom, screens_from_appkit};
use crate::{OverlayError, OverlayHandle};

/// How long the loop waits for AppKit events before draining the queue.
const TICK: Duration = Duration::from_millis(33);
/// How often the screen layout is re-read (displays added, moved, removed).
const SCREEN_CHECK: Duration = Duration::from_secs(1);

type TextAttributes = NSDictionary<NSAttributedStringKey, AnyObject>;

/// Create the overlay. Nothing touches AppKit until [`OverlayApp::run`].
pub fn overlay() -> Result<(OverlayHandle, OverlayApp), OverlayError> {
    let (handle, rx) = channel();
    Ok((handle, OverlayApp { rx }))
}

/// The main-thread half of the overlay.
#[derive(Debug)]
pub struct OverlayApp {
    rx: Receiver,
}

impl OverlayApp {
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
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();

        let attrs = text_attributes();
        let start = Instant::now();
        let mut state = LoopState {
            scene: Scene::new(),
            frames: Vec::new(),
            geoms: Vec::new(),
            windows: Vec::new(),
            last_screen_check: None,
        };

        loop {
            let keep_going = autoreleasepool(|_| {
                pump_events(&app);
                let now = start.elapsed().as_secs_f64();
                let mut changed = false;
                for msg in self.rx.drain() {
                    changed |= state.scene.apply(msg, now);
                }
                changed |= state.scene.tick(now);
                if self.rx.quit_requested() || state.scene.quit() {
                    return false;
                }
                changed |= state.refresh_screens(mtm, &attrs);
                if changed {
                    state.render(&attrs);
                }
                true
            });
            if !keep_going {
                break;
            }
        }

        for w in state.windows.drain(..) {
            w.window.orderOut(None);
            w.window.close();
        }
        Ok(())
    }
}

/// Wait up to one tick for AppKit events and dispatch all that arrive.
fn pump_events(app: &NSApplication) {
    let until = NSDate::dateWithTimeIntervalSinceNow(TICK.as_secs_f64());
    // SAFETY: `NSDefaultRunLoopMode` is an immutable NSString constant
    // exported by Foundation, valid for the life of the process.
    let mode = unsafe { NSDefaultRunLoopMode };
    while let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
        NSEventMask::Any,
        Some(&until),
        mode,
        true,
    ) {
        app.sendEvent(&event);
    }
    app.updateWindows();
}

struct LoopState {
    scene: Scene,
    frames: Vec<NSRect>,
    geoms: Vec<ScreenGeom>,
    windows: Vec<ScreenWindow>,
    last_screen_check: Option<Instant>,
}

impl LoopState {
    /// Re-read the screens at most once per [`SCREEN_CHECK`]; rebuild the
    /// windows when they changed. Returns true when windows were rebuilt.
    fn refresh_screens(&mut self, mtm: MainThreadMarker, attrs: &Retained<TextAttributes>) -> bool {
        if self
            .last_screen_check
            .is_some_and(|t| t.elapsed() < SCREEN_CHECK)
        {
            return false;
        }
        self.last_screen_check = Some(Instant::now());
        let frames: Vec<NSRect> = NSScreen::screens(mtm)
            .to_vec()
            .iter()
            .map(|s| s.frame())
            .collect();
        if frames == self.frames && frames.len() == self.windows.len() {
            return false;
        }
        for w in self.windows.drain(..) {
            w.window.orderOut(None);
            w.window.close();
        }
        let rects: Vec<AppKitRect> = frames
            .iter()
            .map(|f| AppKitRect::new(f.origin.x, f.origin.y, f.size.width, f.size.height))
            .collect();
        self.geoms = screens_from_appkit(&rects);
        self.windows = frames
            .iter()
            .map(|f| ScreenWindow::new(mtm, *f, attrs))
            .collect();
        self.frames = frames;
        true
    }

    fn render(&self, attrs: &TextAttributes) {
        let measure = |text: &str| measure_text(text, attrs);
        for (i, w) in self.windows.iter().enumerate() {
            w.view
                .set_ops(layout(&self.scene, &self.geoms, i, &measure));
            w.view.setNeedsDisplay(true);
            w.window.displayIfNeeded();
        }
    }
}

/// One overlay window and its view.
struct ScreenWindow {
    window: Retained<NSWindow>,
    view: Retained<OverlayView>,
}

impl ScreenWindow {
    /// A borderless, transparent window covering `frame` (AppKit screen
    /// coordinates) that ignores the mouse, sits above normal windows and
    /// menus, joins every space and is left out of screen capture. Borderless
    /// windows never become key or main.
    fn new(mtm: MainThreadMarker, frame: NSRect, attrs: &Retained<TextAttributes>) -> Self {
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
        Self { window, view }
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

    fn draw(&self, dirty: NSRect) {
        // Start from fully transparent pixels.
        NSRectFillUsingOperation(dirty, NSCompositingOperation::Clear);
        let Ok(ops) = self.ivars().ops.try_borrow() else {
            return;
        };
        for op in ops.iter() {
            draw_op(op, &self.ivars().attrs);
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
    let size = unsafe { s.sizeWithAttributes(Some(attrs)) };
    (size.width, size.height)
}
