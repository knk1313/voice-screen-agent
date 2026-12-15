//! vsa-overlay: a small click-through on-screen overlay that shows where the
//! agent is about to act (a marker with a label), a short state line, the
//! last `say` text, and ink (circle, arrow, highlight) for Guide mode.
//!
//! [`overlay`] returns a pair: an [`OverlayHandle`] (a [`vsa_types::Presenter`]
//! that any thread may call; it only queues messages) and an [`OverlayApp`]
//! whose `run` must be called on the main thread, where it owns AppKit.
//!
//! The drawing model ([`scene`]), the screen geometry ([`screens`]) and the
//! layout ([`layout`]) are platform-free; the macOS part only renders.

mod handle;
pub mod layout;
pub mod scene;
pub mod screens;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

pub use handle::{OverlayHandle, QUEUE_CAP};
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
