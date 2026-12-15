//! Listen-only session event tap on its own thread with a run loop. It never
//! modifies or blocks events; it reports each user (or agent) input.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use objc2_core_foundation::{CFMachPort, CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use vsa_types::control::ObservedInput;
use vsa_types::event::InputError;

use crate::classify::{is_tap_disabled, observe, tap_mask};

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
    /// refuses to create it.
    pub fn start(on_input: Box<dyn Fn(ObservedInput) + Send>) -> Result<InputTap, InputError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), InputError>>();
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("vsa-input-tap".to_owned())
            .spawn(move || run_tap(on_input, &thread_stop, &ready_tx))
            .map_err(|e| InputError::Failed(format!("cannot start the input tap thread: {e}")))?;
        let tap = InputTap {
            stop,
            thread: Some(thread),
        };
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(tap),
            Ok(Err(e)) => Err(e),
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

fn run_tap(
    on_input: Box<dyn Fn(ObservedInput) + Send>,
    stop: &AtomicBool,
    ready: &mpsc::Sender<Result<(), InputError>>,
) {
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
        return;
    };
    state
        .tap
        .store((&*tap as *const CFMachPort).cast_mut(), Ordering::Release);
    let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
        let _ = ready.send(Err(InputError::Failed(
            "cannot attach the input tap".to_owned(),
        )));
        return;
    };
    let Some(run_loop) = CFRunLoop::current() else {
        let _ = ready.send(Err(InputError::Failed(
            "no run loop for the input tap".to_owned(),
        )));
        return;
    };
    // SAFETY: the run-loop mode constants are CFStrings exported by
    // CoreFoundation and valid for the life of the process.
    let (common, default) = unsafe { (kCFRunLoopCommonModes, kCFRunLoopDefaultMode) };
    run_loop.add_source(Some(&source), common);
    CGEvent::tap_enable(&tap, true);
    let _ = ready.send(Ok(()));

    // Short slices so a stop request is seen promptly without a cross-thread
    // CFRunLoopStop (which could race the first CFRunLoopRun).
    while !stop.load(Ordering::SeqCst) {
        CFRunLoop::run_in_mode(default, 0.2, false);
    }

    CGEvent::tap_enable(&tap, false);
    run_loop.remove_source(Some(&source), common);
    source.invalidate();
    tap.invalidate();
    state.tap.store(std::ptr::null_mut(), Ordering::Release);
    drop(source);
    drop(tap);
    drop(state);
}
