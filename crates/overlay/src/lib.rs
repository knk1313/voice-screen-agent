//! vsa-overlay: a small click-through on-screen overlay that shows where the
//! agent is about to act (a marker with a label), a short state line, the
//! last `say` text, and ink (circle, arrow, highlight) for Guide mode.
//!
//! [`overlay`] returns a pair: an [`OverlayHandle`] (a [`vsa_types::Presenter`]
//! that any thread may call; it queues messages and wakes the main thread)
//! and an [`OverlayApp`] whose `run` must be called on the main thread, where
//! it owns AppKit.
//!
//! The drawing model (`scene`), the screen geometry (`screens`), the layout
//! (`layout`) and the loop's timing (`schedule`) are platform-free private
//! modules; the macOS part only renders.

mod handle;
// Only the macOS renderer uses most of these; elsewhere they are still built
// and unit-tested.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod layout;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod scene;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod schedule;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod screens;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

pub use handle::OverlayHandle;
#[cfg(target_os = "macos")]
pub use imp::{OverlayApp, overlay};
#[cfg(not(target_os = "macos"))]
pub use stub::{OverlayApp, overlay};

/// Why the overlay cannot start or run.
#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("the on-screen overlay is only available on macOS")]
    Unsupported,
    #[error("OverlayApp::run must be called on the main thread")]
    NotMainThread,
}
