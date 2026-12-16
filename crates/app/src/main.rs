//! `vsa-menubar`: VoiceScreenAgent, the menu bar app of the voice and
//! screen agent (macOS). Click the icon, type a task, press Return; the
//! agent works in the app that was in front; Esc or Stop ends it.
//!
//! Layout: platform-free modules (state machine, settings, keys, events,
//! the start sequence, messages) with unit tests on every OS; `imp` is the
//! AppKit layer (macOS only); `runner` adapts `vsa-runtime` to
//! [`agent::AgentRunner`]. Off macOS the binary only says that it needs
//! macOS.

// The platform-free modules are only driven by the macOS layer; elsewhere
// they are still built and unit-tested. Without the `runtime` feature the
// parts only the runner uses are unused too.
#[cfg_attr(
    any(not(target_os = "macos"), not(feature = "runtime")),
    allow(dead_code)
)]
mod agent;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod confirm;
#[cfg_attr(
    any(not(target_os = "macos"), not(feature = "runtime")),
    allow(dead_code)
)]
mod errors;
#[cfg_attr(
    any(not(target_os = "macos"), not(feature = "runtime")),
    allow(dead_code)
)]
mod events;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod geometry;
#[cfg_attr(
    any(not(target_os = "macos"), not(feature = "runtime")),
    allow(dead_code)
)]
mod keys;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod paths;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod perms;
#[cfg(feature = "runtime")]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod runner;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod settings;
#[cfg_attr(
    any(not(target_os = "macos"), not(feature = "runtime")),
    allow(dead_code)
)]
mod state;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod text;

#[cfg(target_os = "macos")]
mod imp;

use std::process::ExitCode;
#[cfg(target_os = "macos")]
use std::sync::Arc;

/// The runner the app drives: the agent runtime when built with it.
#[cfg(all(target_os = "macos", feature = "runtime"))]
fn build_runner(deps: agent::RunnerDeps) -> Arc<dyn agent::AgentRunner> {
    Arc::new(runner::RuntimeRunner::new(deps))
}

/// The runner the app drives: without the runtime, one that explains.
#[cfg(all(target_os = "macos", not(feature = "runtime")))]
fn build_runner(deps: agent::RunnerDeps) -> Arc<dyn agent::AgentRunner> {
    drop(deps);
    Arc::new(agent::UnavailableRunner)
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    imp::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    println!(
        "vsa-menubar: the VoiceScreenAgent menu bar app needs macOS. On this system use the `vsa` command line."
    );
    ExitCode::SUCCESS
}
