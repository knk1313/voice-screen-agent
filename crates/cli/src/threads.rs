//! The one threading model of `vsa run` and `vsa capture`: the async work
//! always runs on a worker thread with its own tokio runtime; the main
//! thread runs the overlay's AppKit loop (`--overlay`) or
//! `vsa_macos::run_main_queue`, which keeps the keyboard-layout table and
//! the running-app list current. The worker drops every input backend
//! before it reports done, so the main thread is still servicing its queue
//! when they go.
//!
//! The worker reports done however it ends, a panic included, so a panic
//! never leaves the main loop (and the overlay) running for ever.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::runtime::Runtime;
use vsa_overlay::OverlayApp;

use crate::run::EXIT_ERROR;
use crate::term::errln;

/// How long shutdown waits for blocking tasks.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(200);

/// Build a runtime, run `f`, shut down without waiting on stuck reads.
pub fn with_runtime(f: impl FnOnce(&Runtime) -> u8) -> u8 {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => {
            let code = f(&rt);
            rt.shutdown_timeout(SHUTDOWN_WAIT);
            code
        }
        Err(e) => {
            errln!("vsa: cannot start the async runtime: {e}");
            EXIT_ERROR
        }
    }
}

/// Sets the done flag and runs the "work is over" callback when dropped:
/// at the normal end of the work and while a panic unwinds past it.
struct Done<F: FnOnce()> {
    flag: Arc<AtomicBool>,
    on_done: Option<F>,
}

impl<F: FnOnce()> Drop for Done<F> {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::SeqCst);
        if let Some(f) = self.on_done.take() {
            f();
        }
    }
}

/// Run `work` on a worker thread while the main thread runs `app` (or the
/// main queue) until the work is done. `on_done` runs on the worker right
/// after the work, also when it panicked (the overlay's quit). A panicked
/// worker counts as an error.
pub fn on_worker(
    app: Option<OverlayApp>,
    work: impl FnOnce() -> u8 + Send + 'static,
    on_done: impl FnOnce() + Send + 'static,
) -> u8 {
    vsa_macos::warm_keyboard_layout();
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let worker = std::thread::Builder::new()
        .name("vsa-agent".into())
        .spawn(move || {
            let _done = Done {
                flag,
                on_done: Some(on_done),
            };
            work()
        });
    let worker = match worker {
        Ok(w) => w,
        Err(e) => {
            errln!("vsa: cannot start the agent thread: {e}");
            return EXIT_ERROR;
        }
    };
    let until = || done.load(Ordering::SeqCst);
    if let Some(app) = app
        && let Err(e) = app.run()
    {
        errln!("vsa: overlay stopped: {e}");
    }
    // Without the overlay (or after it stopped early) service the main
    // queue until the work is done.
    vsa_macos::run_main_queue(until);
    worker.join().unwrap_or(EXIT_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_that_returns_reports_its_code_and_runs_on_done() {
        let called = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&called);
        let code = on_worker(None, || 2, move || c.store(true, Ordering::SeqCst));
        assert_eq!(code, 2);
        assert!(called.load(Ordering::SeqCst));
    }

    #[test]
    fn a_panicking_worker_ends_the_main_loop_and_runs_on_done() {
        let called = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&called);
        // Returns at all only because the panic still reports done.
        let code = on_worker(
            None,
            || std::panic::panic_any("worker failed"),
            move || c.store(true, Ordering::SeqCst),
        );
        assert_eq!(code, EXIT_ERROR);
        assert!(called.load(Ordering::SeqCst));
    }
}
