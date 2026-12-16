//! 専用のスレッドで run loop とともに動く、listen-only のセッション event tap。イベントを
//! 変更もブロックもしない。ユーザー(またはエージェント)の入力を1つずつ報告し、
//! 自身が死んだことも報告する。キルスイッチがなければ、操作はしない。
//!
//! Secure Event Input がオンの間(パスワードフィールドにフォーカスがある、または
//! ターミナルの Secure Keyboard Entry)、セッションの tap はキーイベントを受け取れない。
//! そのため Esc を2回押してもエージェントを止められない。[`crate::secure_input_active`]
//! を参照。

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use objc2::rc::autoreleasepool;
use objc2_core_foundation::{
    CFMachPort, CFRunLoop, CFRunLoopRunResult, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use vsa_types::control::ObservedInput;
use vsa_types::event::InputError;

use crate::classify::{TapHealth, TapVerdict, input_detail, is_tap_disabled, observe, tap_mask};

/// `kCGEventSourceUnixProcessID`、`kCGEventSourceStateID`、`kCGMouseEventDeltaX`、
/// `kCGMouseEventDeltaY`。
const FIELD_SOURCE_PID: u32 = 41;
const FIELD_SOURCE_STATE: u32 = 45;
const FIELD_DELTA_X: u32 = 4;
const FIELD_DELTA_Y: u32 = 5;

/// run loop の1スライス。停止要求や tap の死が、どれだけ早く見えるか。
const SLICE_S: f64 = 0.2;
/// tap が失われたときに、tap スレッドから1回だけ報告される。
type OnLost = Box<dyn FnOnce(String) + Send>;

const PERMISSION_HELP: &str = "cannot create the input tap: grant Input Monitoring (System Settings > \
     Privacy & Security > Input Monitoring) or Accessibility to this app, then restart it";

/// C のコールバックが `user_info` ポインタ経由で参照する状態。tap スレッドの `Box` に
/// あり、tap が無効化されて解放された後まで生きる。
struct TapState {
    on_input: Box<dyn Fn(ObservedInput) + Send>,
    /// tap 自身。システムに無効にされた後で、再有効化するため。
    tap: AtomicPtr<CFMachPort>,
}

/// 動作中の listen-only の入力 tap。drop するとスレッドが止まる。
pub struct InputTap {
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for InputTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputTap").finish_non_exhaustive()
    }
}

unsafe extern "C-unwind" fn tap_callback(
    _proxy: CGEventTapProxy,
    etype: CGEventType,
    event: NonNull<CGEvent>,
    user_info: *mut c_void,
) -> *mut CGEvent {
    let state = user_info.cast::<TapState>();
    if state.is_null() {
        return event.as_ptr();
    }
    // SAFETY: `user_info` は `tap_create` に渡した `TapState` の box のポインタで、
    // box は tap より長く生きる(tap を無効にして、run loop の source を外した後で
    // だけ drop される)。
    let state = unsafe { &*state };
    // 「tap が無効になった」疑似イベントは、本物のイベントを持たないことがある。
    // この経路では `event` は返すだけで、決して読まない。
    if is_tap_disabled(etype.0) {
        let tap = state.tap.load(Ordering::Acquire);
        if !tap.is_null() {
            // SAFETY: このポインタは、生きた CFRetained<CFMachPort> から保存したもので、
            // tap スレッドが run loop の停止後まで保持する。
            CGEvent::tap_enable(unsafe { &*tap }, true);
        }
        return event.as_ptr();
    }
    // SAFETY: Quartz は、コールバックの間は有効なイベントを渡す。
    let ev = unsafe { event.as_ref() };
    let keycode = CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode);
    let user_data = CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUserData);
    if let Some(mut o) = observe(etype.0, keycode, user_data, super::mono_now()) {
        if !o.tagged {
            // 割り込みの原因をログに残すため(文字のキーのキーコードは残さない)。
            let field = |n: u32| CGEvent::integer_value_field(Some(ev), CGEventField(n));
            o.detail = input_detail(
                etype.0,
                keycode,
                field(FIELD_SOURCE_PID),
                field(FIELD_SOURCE_STATE),
                field(FIELD_DELTA_X),
                field(FIELD_DELTA_Y),
            );
        }
        // Quartz の中へ unwind してはならない。
        let _ = catch_unwind(AssertUnwindSafe(|| (state.on_input)(o)));
    }
    event.as_ptr()
}

impl InputTap {
    /// tap を始める。システムが作成を拒否した場合は [`InputError::Permission`] で失敗する
    /// (その場合、システムに、このアプリを Input Monitoring に一覧表示するよう依頼する)。
    pub fn start(on_input: Box<dyn Fn(ObservedInput) + Send>) -> Result<InputTap, InputError> {
        Self::spawn(on_input, None)
    }

    /// [`InputTap::start`] に加えて `on_lost` を取る。tap が無効化された場合、または
    /// 無効のままで再有効化できない場合(ウィンドウサーバーの再起動、許可の取り消し)に、
    /// tap スレッドから理由とともに1回だけ呼ばれる。呼び出し側は、その場合は操作を
    /// 止めるべきである。通常の drop の後には呼ばれない。
    pub fn start_with_lost(
        on_input: Box<dyn Fn(ObservedInput) + Send>,
        on_lost: Box<dyn FnOnce(String) + Send>,
    ) -> Result<InputTap, InputError> {
        Self::spawn(on_input, Some(on_lost))
    }

    /// tap が設置されていて、そのスレッドが動いている間は true。
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    fn spawn(
        on_input: Box<dyn Fn(ObservedInput) + Send>,
        on_lost: Option<OnLost>,
    ) -> Result<InputTap, InputError> {
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), InputError>>();
        let thread_stop = Arc::clone(&stop);
        let thread_alive = Arc::clone(&alive);
        let thread = std::thread::Builder::new()
            .name("vsa-input-tap".to_owned())
            .spawn(move || {
                let lost = run_tap(on_input, &thread_stop, &thread_alive, &ready_tx);
                thread_alive.store(false, Ordering::Release);
                if let (Some(why), Some(cb)) = (lost, on_lost) {
                    let _ = catch_unwind(AssertUnwindSafe(|| cb(why)));
                }
            })
            .map_err(|e| InputError::Failed(format!("cannot start the input tap thread: {e}")))?;
        let tap = InputTap {
            stop,
            alive,
            thread: Some(thread),
        };
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(tap),
            Ok(Err(e)) => {
                if matches!(e, InputError::Permission(_)) {
                    let _ = super::request_input_monitoring();
                }
                Err(e)
            }
            Err(_) => Err(InputError::Failed("the input tap did not start".to_owned())),
        }
    }
}

impl Drop for InputTap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// tap を設置し、`stop` まで run loop を回す。tap が失われた理由を返す。要求された
/// 停止(または、`ready` で報告した開始の失敗)の後は `None`。
fn run_tap(
    on_input: Box<dyn Fn(ObservedInput) + Send>,
    stop: &AtomicBool,
    alive: &AtomicBool,
    ready: &mpsc::Sender<Result<(), InputError>>,
) -> Option<String> {
    let state = Box::new(TapState {
        on_input,
        tap: AtomicPtr::new(std::ptr::null_mut()),
    });
    let state_ptr: *const TapState = &*state;
    // SAFETY: コールバックは、tap が存在する間だけ、このポインタ経由で `TapState` を
    // 読む。`state` はこの関数の終わりで drop され、それは tap が無効化されて解放された
    // 後である。
    let tap = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            tap_mask(),
            Some(tap_callback),
            state_ptr.cast_mut().cast(),
        )
    };
    let Some(tap) = tap else {
        let _ = ready.send(Err(InputError::Permission(PERMISSION_HELP.to_owned())));
        return None;
    };
    state
        .tap
        .store((&*tap as *const CFMachPort).cast_mut(), Ordering::Release);
    let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
        tap.invalidate();
        let _ = ready.send(Err(InputError::Failed(
            "cannot attach the input tap".to_owned(),
        )));
        return None;
    };
    let Some(run_loop) = CFRunLoop::current() else {
        tap.invalidate();
        let _ = ready.send(Err(InputError::Failed(
            "no run loop for the input tap".to_owned(),
        )));
        return None;
    };
    // SAFETY: run loop のモード定数は CoreFoundation がエクスポートする CFString で、
    // プロセスが生きている間ずっと有効である。
    let (common, default) = unsafe { (kCFRunLoopCommonModes, kCFRunLoopDefaultMode) };
    run_loop.add_source(Some(&source), common);
    CGEvent::tap_enable(&tap, true);
    alive.store(true, Ordering::Release);
    let _ = ready.send(Ok(()));

    // 短いスライスにするので、スレッドをまたぐ CFRunLoopStop(最初の CFRunLoopRun と
    // 競合しうる)なしでも、停止要求がすぐ見える。
    let mut disabled_slices = 0;
    let mut lost = None;
    while !stop.load(Ordering::SeqCst) {
        let result = autoreleasepool(|_| CFRunLoop::run_in_mode(default, SLICE_S, false));
        let health = TapHealth {
            port_valid: tap.is_valid(),
            mode_empty: result == CFRunLoopRunResult::Finished,
            enabled: CGEvent::tap_is_enabled(&tap),
        };
        match health.verdict(&mut disabled_slices) {
            TapVerdict::Fine => {}
            TapVerdict::ReEnable => CGEvent::tap_enable(&tap, true),
            TapVerdict::Lost(why) => {
                lost = Some(why.to_owned());
                break;
            }
        }
    }
    alive.store(false, Ordering::Release);

    CGEvent::tap_enable(&tap, false);
    run_loop.remove_source(Some(&source), common);
    source.invalidate();
    tap.invalidate();
    state.tap.store(std::ptr::null_mut(), Ordering::Release);
    drop(source);
    drop(tap);
    drop(state);
    lost
}
