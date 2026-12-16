//! macOS: 画面ごとに透明でクリックを透過するウィンドウを1つ作り、プラットフォーム非依存の
//! レイアウトに従って AppKit のベクタ描画で描く。
//!
//! スレッド: ここにあるものはすべてメインスレッド(`MainThreadMarker`)で動く。例外は
//! waker で、これはどのスレッドからも呼べる。他のスレッドは [`crate::handle`] の
//! メッセージキューに触れて waker を呼ぶだけで、waker はアプリケーション定義の
//! `NSEvent` をアプリに post する(`postEvent:atStart:` はセカンダリスレッドからも
//! 呼べると文書化されている)。メインスレッドは自前のイベントループを回す。キューを
//! 処理し、描画し、`nextEventMatchingMask` で眠る。眠りは、(起床イベントのような)
//! イベントが届くか、次の予定時刻(シーンの失効、または1秒ごとの画面チェック)で終わる。
//!
//! メインの dispatch queue は動き続ける。`nextEventMatchingMask` は待っている間、
//! メインの run loop を default モードで回し、run loop は common モード(default モードを
//! 含む)でメインの dispatch queue を drain する。そのため、他のクレートがメインキューに
//! dispatch した処理(たとえばキーボードレイアウトの参照)は、オーバーレイが待っている間も
//! 実行される。
//!
//! AppKit 呼び出し(ウィンドウのセットアップ、イベントのディスパッチ、描画)で出る
//! Objective-C の例外は `objc2::exception::catch` で捕まえ、そのステップを飛ばす。
//! これは panic 時にバイナリがアンワインドする場合にしか効かない。`panic = "abort"` では、
//! 例外が起きるとプロセスが終了する。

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

/// waker が post するアプリケーション定義イベントの `data1`("vsaw")。
const WAKE_DATA1: isize = 0x7673_6177;
/// ループが自分のキューを見に行くまでに、1回のパスでディスパッチするイベントの最大数。
const MAX_EVENTS_PER_PASS: usize = 64;

type TextAttributes = NSDictionary<NSAttributedStringKey, AnyObject>;

/// オーバーレイを作る。[`OverlayApp::run`] までは AppKit に何も触れない。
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

/// オーバーレイのメインスレッド側。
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
    /// オーバーレイのウィンドウを作成または再構築するたびに(開始時とディスプレイの
    /// 変更時)、メインスレッドで `f` を呼ぶ。キャプチャ側はこれを使って content filter を
    /// 作り直す。最近の macOS では `sharingType = none` では、もはやウィンドウを
    /// ScreenCaptureKit から隠せないため。
    pub fn on_windows_changed(mut self, f: Box<dyn Fn() + Send>) -> Self {
        self.on_windows_changed = Some(f);
        self
    }

    /// [`OverlayHandle::quit`] が呼ばれるまでオーバーレイを実行する。メインスレッド
    /// (プロセスの最初のスレッド)で呼ぶ必要があり、そうでなければ
    /// 即座に [`OverlayError::NotMainThread`] を返す。
    ///
    /// accessory の activation policy を設定し(Dock アイコンなし、アクティブにならない)、
    /// 画面ごとにクリックを透過するウィンドウを1つ表示して、AppKit のイベントループを
    /// 回す。ウィンドウは、戻る前に閉じる。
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

/// アプリケーションオブジェクト。どのスレッドからも起床の対象として使える。
struct AppPtr(*const NSApplication);

// SAFETY: このポインタは `postEvent:atStart:` を送るためだけに使う。AppKit は
// これをセカンダリスレッドから呼べると文書化している。`NSApp` はプロセス全体の
// シングルトンで解放されることがないので、ポインタはプロセスが生きている間ずっと
// 有効である。
unsafe impl Send for AppPtr {}
// SAFETY: 上と同じ。ポインタを通じて書き込むことはない。
unsafe impl Sync for AppPtr {}

impl AppPtr {
    fn post(&self, event: &NSEvent) {
        // SAFETY: `Send` の impl を参照。シングルトンはすべての呼び出し元より長く
        // 生きており、イベントの post はどのスレッドからでも許されている。
        let app = unsafe { &*self.0 };
        guarded("posting the wake event", || {
            app.postEvent_atStart(event, false)
        });
    }
}

/// アプリケーションに、アプリケーション定義イベントを1つ post する waker。これにより、
/// メインスレッドの `nextEventMatchingMask` が即座に戻る。
fn waker(app: &Retained<NSApplication>) -> Waker {
    let target = AppPtr(Retained::as_ptr(app));
    Arc::new(move || {
        // 呼び出し元のスレッドには、自前の autorelease pool がないかもしれない。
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

/// 自前の waker が post したイベントなら true。ほとんどのイベント型では `data1` が
/// 例外を投げるため、先に型を確認する。
fn is_wake_event(event: &NSEvent) -> bool {
    event.r#type() == NSEventType::ApplicationDefined && event.data1() == WAKE_DATA1
}

/// AppKit のイベントを最大 `wait` 秒待ち、その後、すでにキューにあるイベントを
/// 再び待たずにすべてディスパッチする。起床イベントは捨てる。その唯一の役目は、
/// この関数を戻らせることだから。
fn pump_events(app: &NSApplication, wait: f64) {
    // SAFETY: `NSDefaultRunLoopMode` は Foundation がエクスポートする不変の NSString
    // 定数で、プロセスが生きている間ずっと有効である。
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

/// `f` を実行し、Objective-C の例外を(stderr への注記つきで)abort ではなく、
/// 飛ばしたステップとして扱う。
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
    /// 次に画面レイアウトを確認するシーン時刻。
    next_screen_check: f64,
}

impl LoopState {
    /// 画面を再読み込みし、変化があった場合(または前回ウィンドウを作れなかった場合)は
    /// ウィンドウを作り直す。ウィンドウを作り直したときは true を返す。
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

/// レイアウトの画面 `screen` 向けの、オーバーレイのウィンドウとそのビュー。
struct ScreenWindow {
    screen: usize,
    window: Retained<NSWindow>,
    view: Retained<OverlayView>,
}

impl ScreenWindow {
    /// `frame`(AppKit の画面座標)を覆う、枠なしで透明なウィンドウ。マウスを無視し、
    /// 通常のウィンドウとメニューの上に載り、すべての space に参加し、画面キャプチャから
    /// 外すよう要求する(`sharingType = none`。最近の macOS は ScreenCaptureKit に
    /// 対してこれを無視するので、キャプチャ側でも自プロセスをフィルタする。
    /// [`OverlayApp::on_windows_changed`] を参照)。枠なしのウィンドウが key や main に
    /// なることはない。
    fn new(
        mtm: MainThreadMarker,
        screen: usize,
        frame: NSRect,
        attrs: &Retained<TextAttributes>,
    ) -> Self {
        // SAFETY: ウィンドウは window controller の外で作られる。そのため
        // `releasedWhenClosed` は、閉じられうる前に、すぐ下で無効にする。
        // 自前の強参照を保持する。
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: 上を参照。ウィンドウは自分たちが所有し、自分たちで閉じる。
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
    // - NSView には、正しいメソッドシグネチャ以外にサブクラス化の要件はない。
    //   下の2つのオーバーライドは正しいシグネチャを持つ。
    // - `OverlayView` は `Drop` を実装しない。
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    struct OverlayView;

    impl OverlayView {
        // SAFETY: `isFlipped` は引数を取らず、BOOL を返す。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // SAFETY: `drawRect:` は NSRect を取り、void を返す。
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
        // SAFETY: `initWithFrame:` は NSView の designated initializer で、
        // NSRect を取り、初期化済みのビューを返す。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn set_ops(&self, ops: Vec<DrawOp>) {
        if let Ok(mut current) = self.ivars().ops.try_borrow_mut() {
            *current = ops;
        }
    }

    /// `dirty` をクリアし、現在の ops を描く。AppKit の各ステップは、呼び出す箇所の
    /// すぐそばでそれぞれ例外を catch する。これにより、例外が AppKit の描画機構を
    /// 突き抜けてアンワインドすることがなく、失敗した図形は飛ばされて残りは描画される。
    fn draw(&self, dirty: NSRect) {
        // 完全に透明なピクセルから始める。
        if catch(|| NSRectFillUsingOperation(dirty, NSCompositingOperation::Clear)).is_err() {
            return;
        }
        let Ok(ops) = self.ivars().ops.try_borrow() else {
            return;
        };
        let attrs = &self.ivars().attrs;
        for op in ops.iter() {
            // ここではエラーを出力しない。描画は繰り返されるので、フレームごとに
            // 1行出すと stderr があふれる。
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
            // SAFETY: `attrs` は NSFontAttributeName を NSFont に、
            // NSForegroundColorAttributeName を NSColor に対応づける。これは AppKit が
            // それらのキーに期待する値の型である。
            unsafe {
                s.drawAtPoint_withAttributes(
                    NSPoint::new(text_origin.x, text_origin.y),
                    Some(attrs),
                )
            };
        }
    }
}

/// すべての pill のテキスト属性。semibold のシステムフォントで白。
fn text_attributes() -> Retained<TextAttributes> {
    let font = NSFont::boldSystemFontOfSize(FONT_SIZE);
    let white = color(0xFFFFFF, 1.0);
    // SAFETY: 属性名の定数は AppKit がエクスポートする不変の NSString static で、
    // プロセスが生きている間ずっと有効である。
    let (font_key, color_key) = unsafe { (NSFontAttributeName, NSForegroundColorAttributeName) };
    let font_obj: &AnyObject = &font;
    let color_obj: &AnyObject = &white;
    NSDictionary::from_slices(&[font_key, color_key], &[font_obj, color_obj])
}

/// `attrs` で描画した `text` 1行の幅と高さ。
fn measure_text(text: &str, attrs: &TextAttributes) -> (f64, f64) {
    let s = NSString::from_str(text);
    // SAFETY: `draw_op` を参照。辞書は AppKit のキーの下に NSFont と NSColor を持つ。
    let size = catch(AssertUnwindSafe(|| unsafe {
        s.sizeWithAttributes(Some(attrs))
    }));
    match size {
        Ok(size) if size.width.is_finite() && size.height.is_finite() => (size.width, size.height),
        _ => (0.0, 0.0),
    }
}
