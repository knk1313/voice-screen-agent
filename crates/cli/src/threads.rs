//! The one threading model of `vsa run` and `vsa capture`: the async work
//! always runs on a worker thread with its own tokio runtime; the main
//! thread runs the overlay's AppKit loop (`--overlay`) or
//! `vsa_macos::run_main_queue`, which keeps the keyboard-layout table and
//! the running-app list current. The worker drops every input backend
//! before it reports done, so the main thread is still servicing its queue
//! when they go.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::runtime::Runtime;
use vsa_overlay::OverlayApp;

use crate::run::EXIT_ERROR;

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
            eprintln!("vsa: cannot start the async runtime: {e}");
            EXIT_ERROR
        }
    }
}

/// Run `work` on a worker thread while the main thread runs `app` (or the
/// main queue) until the work is done. `on_done` runs on the worker right
/// after the work (the overlay's quit).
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
            let code = work();
            flag.store(true, Ordering::SeqCst);
            on_done();
            code
        });
    let worker = match worker {
        Ok(w) => w,
        Err(e) => {
            eprintln!("vsa: cannot start the agent thread: {e}");
            return EXIT_ERROR;
        }
    };
    let until = || done.load(Ordering::SeqCst);
    if let Some(app) = app
        && let Err(e) = app.run()
    {
        eprintln!("vsa: overlay stopped: {e}");
    }
    // Without the overlay (or after it stopped early) service the main
    // queue until the work is done.
    vsa_macos::run_main_queue(until);
    worker.join().unwrap_or(EXIT_ERROR)
}
