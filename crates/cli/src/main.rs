//! `vsa`: the command line of the voice and screen agent. Wiring only: every
//! piece of agent behaviour lives in the library crates.
//!
//! Threading: `main` warms the keyboard layout on the main thread (the
//! layout APIs need it), then starts a multi-thread tokio runtime. Without
//! the overlay the main thread blocks on the async work. With it, the async
//! work runs on a worker thread and the main thread runs the AppKit loop of
//! the overlay until the work is done.

mod args;
mod capture_cmd;
mod doctor;
mod parse_cmd;
mod presenters;
mod replay_cmd;
mod run;
mod wiring;

use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use tokio::runtime::Runtime;

use args::{Cli, Cmd, InputSource, RunArgs};

/// How long shutdown waits for blocking tasks (a pending stdin read).
const SHUTDOWN_WAIT: Duration = Duration::from_millis(200);

fn main() -> ExitCode {
    let cli = Cli::parse();
    vsa_macos::warm_keyboard_layout();
    let code = match cli.command {
        Cmd::Doctor(a) => doctor::run(&a),
        Cmd::Parse(a) => parse_cmd::run(&a),
        Cmd::Replay(a) => replay_cmd::run(&a),
        Cmd::Capture(a) => with_runtime(|rt| rt.block_on(capture_cmd::run(&a))),
        Cmd::Run(a) => match args::validate_run(&a) {
            Ok(source) => with_runtime(|rt| run_cmd(rt, a, source)),
            Err(msg) => {
                eprintln!("vsa: {msg}");
                run::EXIT_ERROR
            }
        },
    };
    ExitCode::from(code)
}

/// Build the runtime, run `f`, shut down without waiting on stuck reads.
fn with_runtime(f: impl FnOnce(&Runtime) -> u8) -> u8 {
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
            run::EXIT_ERROR
        }
    }
}

fn run_cmd(rt: &Runtime, a: RunArgs, source: InputSource) -> u8 {
    if !a.overlay {
        return rt.block_on(run::run(a, source, None));
    }
    let (handle, app) = match vsa_overlay::overlay() {
        Ok(pair) => pair,
        Err(e) => {
            println!("overlay unavailable ({e}); continuing without it");
            return rt.block_on(run::run(a, source, None));
        }
    };
    let worker_handle = handle.clone();
    let rt_handle = rt.handle().clone();
    let worker = std::thread::Builder::new()
        .name("vsa-agent".into())
        .spawn(move || {
            let code = rt_handle.block_on(run::run(a, source, Some(worker_handle.clone())));
            worker_handle.quit();
            code
        });
    let worker = match worker {
        Ok(w) => w,
        Err(e) => {
            eprintln!("vsa: cannot start the agent thread: {e}");
            return run::EXIT_ERROR;
        }
    };
    if let Err(e) = app.run() {
        eprintln!("vsa: overlay stopped: {e}");
    }
    // The overlay returns when the work asks it to quit; wait for the code.
    worker.join().unwrap_or(run::EXIT_ERROR)
}
