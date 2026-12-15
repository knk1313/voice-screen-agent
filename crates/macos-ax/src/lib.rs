//! Accessibility for the target app (macOS), and the Background-mode
//! executor.
//!
//! - [`AxElementSource`] reads one app's accessibility tree into a numbered
//!   [`vsa_types::ElementTable`] (bounded walk, actionable roles first, at
//!   most 150 elements, rects in frame pixels). Password fields and
//!   everything under them are never read or listed. It remembers the live
//!   handles of the newest table so `press #N` can act on them.
//! - [`BackgroundExecutor`] runs commands without moving the user's real
//!   pointer: accessibility first (press, focus, insert text, confirm or
//!   cancel), otherwise the planned events are posted to that one process.
//!   Planning command -> events is `vsa-act`'s job; inject it with
//!   [`BackgroundExecutor::with_planner`] (the CLI passes
//!   `vsa_act::plan_events`). Without a planner, commands that need events
//!   fail with `no_event_planner`.
//! - [`is_trusted`] asks whether this process may use Accessibility.
//!
//! All decisions live in platform-free modules written against a small
//! node trait and tested on every OS with an in-memory tree; the macOS
//! module only adapts `AXUIElement`s to it. Elsewhere the public types
//! exist but do nothing: `table_for` returns `None` and `execute` reports
//! `unsupported`.

use std::sync::Arc;

use vsa_types::{Command, HeldState, Mapping, OsEvent};

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod exec;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod node;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod plan;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod table;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod text;

#[cfg(test)]
mod fake;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

#[cfg(target_os = "macos")]
pub use imp::{AxElementSource, BackgroundExecutor, is_trusted};
#[cfg(not(target_os = "macos"))]
pub use stub::{AxElementSource, BackgroundExecutor, is_trusted};

/// Turns one command into the OS events that carry it out (the shape of
/// `vsa_act::plan_events`, with the error as a string). `held` is a scratch
/// copy: the executor tracks what is held from what it actually posts.
pub type EventPlanner = Arc<
    dyn Fn(&Command, Option<&Mapping>, &mut HeldState) -> Result<Vec<OsEvent>, String>
        + Send
        + Sync,
>;
