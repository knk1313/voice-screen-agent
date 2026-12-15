//! macOS implementation. Every FFI call sits in a small function with a
//! `// SAFETY:` note; everything that can be decided without the OS lives in
//! the platform-free modules of the crate.

mod apps;
mod displays;
mod input;
mod layout;
mod mic;
mod sck;
mod tap;

pub use apps::{
    activate_app, find_app, frontmost_app, frontmost_app_excluding, host_terminal,
    on_screen_windows, permissions, request_accessibility, request_input_monitoring,
    request_microphone, request_screen_recording, running_app_bundle, screen_recording_allowed,
    secure_input_active,
};
pub use displays::{cursor_position, displays};
pub use input::CgEventBackend;
pub use layout::warm_keyboard_layout;
pub use mic::MicSource;
pub use sck::ScreenshotGrabber;
pub use tap::InputTap;

use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFRunLoop, CFRunLoopRunResult, kCFRunLoopDefaultMode};

use crate::handoff::Handoff;

/// One slice of the main run loop in [`run_main_queue`]: how often `until`
/// is checked.
const MAIN_SLICE_S: f64 = 0.1;

/// Monotonic seconds since the first call in this process.
pub(crate) fn mono_now() -> f64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// True on the process's main thread.
pub(crate) fn is_main_thread() -> bool {
    unsafe extern "C" {
        fn pthread_main_np() -> std::ffi::c_int;
    }
    // SAFETY: pthread_main_np takes no arguments and only reads thread state.
    unsafe { pthread_main_np() == 1 }
}

/// Run `f` on the main thread and return its result: directly when already
/// there, else through the main dispatch queue, waiting at most `timeout`.
/// `None` when the main thread did not get to it in time (it is not running
/// [`run_main_queue`] or the overlay loop). A late `f` still runs later; its
/// result is then dropped.
pub(crate) fn on_main<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if is_main_thread() {
        return Some(f());
    }
    let (tx, rx) = mpsc::sync_channel::<T>(1);
    DispatchQueue::main().exec_async(move || {
        let _ = tx.send(autoreleasepool(|_| f()));
    });
    rx.recv_timeout(timeout).ok()
}

/// Like [`on_main`], except that a late `f` never runs: once the wait
/// timed out, the job is cancelled (review round 2, H2.5). For jobs whose
/// effect someone must undo, such as switching the input source.
pub(crate) fn on_main_unless_late<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if is_main_thread() {
        return Some(f());
    }
    let handoff = Arc::new(Handoff::<T>::default());
    let job = Arc::clone(&handoff);
    // Nothing in the job panics: dispatch calls it through an `extern "C"`
    // trampoline (review round 2, L13).
    DispatchQueue::main().exec_async(move || {
        autoreleasepool(|_| job.run(f));
    });
    handoff.wait(timeout)
}

/// See [`crate::run_main_queue`].
pub fn run_main_queue(until: impl Fn() -> bool) {
    if !is_main_thread() {
        while !until() {
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
    layout::warm_keyboard_layout();
    // SAFETY: kCFRunLoopDefaultMode is a constant CFString exported by
    // CoreFoundation, valid for the life of the process.
    let mode = unsafe { kCFRunLoopDefaultMode };
    while !until() {
        // The default mode of the main run loop always includes the main
        // dispatch queue, so this services `DispatchQueue::main()` work and
        // run-loop sources (notifications) for one slice.
        let result = autoreleasepool(|_| CFRunLoop::run_in_mode(mode, MAIN_SLICE_S, false));
        if result == CFRunLoopRunResult::Finished {
            // Nothing to run in this mode (should not happen on main): do
            // not spin.
            std::thread::sleep(Duration::from_secs_f64(MAIN_SLICE_S));
        }
    }
}
