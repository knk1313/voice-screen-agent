//! `vsa`: the command line of the voice and screen agent. Wiring only: every
//! piece of agent behaviour lives in the library crates. See `threads.rs`
//! for the threading model and `session.rs` for a run.

mod args;
mod capture_cmd;
mod confirm;
mod doctor;
mod focus;
mod killswitch;
#[cfg(test)]
mod link_args;
mod parse_cmd;
mod presenters;
mod replay_cmd;
mod run;
mod serve;
mod session;
mod term;
mod threads;

use std::process::ExitCode;

use clap::Parser;

use args::{Cli, Cmd, Env, RunArgs};
use term::{errln, outln};

fn main() -> ExitCode {
    let code = match Cli::parse().command {
        Cmd::Doctor(a) => doctor::run(&a),
        Cmd::Parse(a) => parse_cmd::run(&a),
        Cmd::Replay(a) => replay_cmd::run(&a),
        Cmd::Capture(a) => threads::on_worker(
            None,
            move || threads::with_runtime(|rt| rt.block_on(capture_cmd::run(&a))),
            || {},
        ),
        Cmd::Run(a) => run_cmd(a),
        Cmd::Serve(a) => threads::on_worker(
            None,
            move || threads::with_runtime(|rt| rt.block_on(serve::run(a))),
            || {},
        ),
    };
    ExitCode::from(code)
}

fn run_cmd(a: RunArgs) -> u8 {
    let source = match args::validate_run(&a, Env::current()) {
        Ok(s) => s,
        Err(msg) => {
            errln!("vsa: {msg}");
            return run::EXIT_ERROR;
        }
    };
    let slot = vsa_runtime::InvalidatorSlot::default();
    let (handle, app) = if a.overlay {
        match vsa_overlay::overlay() {
            Ok((h, app)) => (Some(h), Some(app.on_windows_changed(slot.callback()))),
            Err(e) => {
                outln!("overlay unavailable ({e}); continuing without it");
                (None, None)
            }
        }
    } else {
        (None, None)
    };
    let quit = handle.clone();
    threads::on_worker(
        app,
        move || threads::with_runtime(|rt| rt.block_on(run::run(a, source, handle, slot))),
        move || {
            if let Some(h) = quit {
                h.quit();
            }
        },
    )
}
