//! Accessibility for the target app (macOS), and the Background-mode
//! executor.
//!
//! - [`AxElementSource`] reads one app's accessibility tree into a numbered
//!   [`vsa_types::ElementTable`] (bounded walk, actionable roles first, at
//!   most 150 elements, rects in frame pixels). Password fields and
//!   everything under them are never read or listed. It remembers the live
//!   handles of the newest table so `press #N` can act on them.
//! - [`BackgroundExecutor`] runs commands without moving the user's real
//!   pointer. It is a decorator over another [`vsa_types::CommandSink`]:
//!   accessibility first (press, focus, insert text, confirm or cancel),
//!   everything else goes to the `fallback` sink unchanged. The CLI passes
//!   `vsa-act`'s event executor posting to `PostTarget::Process(pid)`, so
//!   the event-posting loop and held-input tracking exist in one place.
//! - [`is_trusted`] asks whether this process may use Accessibility.
//!
//! All decisions live in platform-free modules written against a small
//! node trait and tested on every OS with an in-memory tree; the macOS
//! module only adapts `AXUIElement`s to it. Elsewhere the public types
//! exist but do nothing: `table_for` returns `None` and `execute` reports
//! `unsupported`.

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
