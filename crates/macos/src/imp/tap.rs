//! Listen-only session event tap on its own thread with a run loop. It never
//! modifies or blocks events; it reports each user (or agent) input, and it
//! reports its own death: no kill switch means no acting.
//!
//! While Secure Event Input is on (a focused password field, or a
//! terminal's Secure Keyboard Entry) session taps receive no key events, so
//! Esc twice cannot stop the agent then; see [`crate::secure_input_active`].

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

use crate::classify::{TapHealth, TapVerdict, is_tap_disabled, observe, tap_mask};

/// One run-loop slice: how quickly a stop request or a dead tap is seen.
const SLICE_S: f64 = 0.2;
/// Reported once, from the tap thread, when the tap is lost.
type OnLost = Box<dyn FnOnce(String) + Send>;

const PERMISSION_HELP: &str = "cannot create the input tap: grant Input Monitoring (System Settings > \
     Privacy & Security > Input Monitoring) or Accessibility to this app, then restart it";

/// State the C callback reaches through its `user_info` pointer. Lives in a
/// `Box` on the tap thread until after the tap is disabled and released.
struct TapState {
    on_input: Box<dyn Fn(ObservedInput) + Send>,
    /// The tap itself, for re-enabling after the system disables it.
    tap: AtomicPtr<CFMachPort>,
}

/// A running listen-only input tap. Dropping it stops the thread.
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
    // SAFETY: `user_info` is the `TapState` box pointer passed to
    // `tap_create`; the box outlives the tap (it is dropped only after the
    // tap is disabled and its run loop source removed).
    let state = unsafe { &*state };
    // The "tap disabled" pseudo-events may carry no real event (review
    // round 2, L3): `event` is only returned, never read, on this path.
    if is_tap_disabled(etype.0) {
        let tap = state.tap.load(Ordering::Acquire);
        if !tap.is_null() {
            // SAFETY: the pointer was stored from a live CFRetained<CFMachPort>
            // that the tap thread keeps until after the run loop stops.
            CGEvent::tap_enable(unsafe { &*tap }, true);
        }
        return event.as_ptr();
    }
    // SAFETY: Quartz passes a valid event for the duration of the callback.
    let ev = unsafe { event.as_ref() };
    let keycode = CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode);
    let user_data = CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUserData);
    if let Some(o) = observe(etype.0, keycode, user_data, super::mono_now()) {
        // Never unwind into Quartz.
        let _ = catch_unwind(AssertUnwindSafe(|| (state.on_input)(o)));
    }
    event.as_ptr()
}

impl InputTap {
    /// Start the tap. Fails with [`InputError::Permission`] when the system
    /// refuses to create it (and then asks the system to list this app
    /// under Input Monitoring).
    pub fn start(on_input: Box<dyn Fn(ObservedInput) + Send>) -> Result<InputTap, InputError> {
        Self::spawn(on_input, None)
    }

    /// [`InputTap::start`], plus `on_lost`, called once from the tap thread
    /// with a reason if the tap is invalidated or stays disabled and cannot
    /// be re-enabled (window server restart, permission revoked). The
    /// caller should then stop acting. Not called after a normal drop.
    pub fn start_with_lost(
        on_input: Box<dyn Fn(ObservedInput) + Send>,
        on_lost: Box<dyn FnOnce(String) + Send>,
    ) -> Result<InputTap, InputError> {
        Self::spawn(on_input, Some(on_lost))
    }

    /// True while the tap is installed and its thread is running.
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

/// Install the tap and run its loop until `stop`. Returns why the tap was
/// lost, or `None` after a requested stop (or a failed start, reported
/// through `ready`).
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
    // SAFETY: the callback only reads `TapState` through this pointer while
    // the tap exists; `state` is dropped at the end of this function, after
    // the tap is disabled and released.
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
    // SAFETY: the run-loop mode constants are CFStrings exported by
    // CoreFoundation and valid for the life of the process.
    let (common, default) = unsafe { (kCFRunLoopCommonModes, kCFRunLoopDefaultMode) };
    run_loop.add_source(Some(&source), common);
    CGEvent::tap_enable(&tap, true);
    alive.store(true, Ordering::Release);
    let _ = ready.send(Ok(()));

    // Short slices so a stop request is seen promptly without a cross-thread
    // CFRunLoopStop (which could race the first CFRunLoopRun).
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
