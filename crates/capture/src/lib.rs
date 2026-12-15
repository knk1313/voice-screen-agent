//! Screen capture pipeline: downscale, change gate, frame ring, capture
//! thread and a replay grabber.
//!
//! Data flows `ScreenGrabber -> downscale -> ChangeGate -> JPEG -> FrameRing`.
//! The platform side (`ScreenGrabber`) and the planner side (`FrameFeed`) are
//! contracts in `vsa-types`; this crate is everything in between. It runs for
//! the whole session, so the hot path avoids allocation and the JPEG encode
//! only happens for frames the gate keeps.

mod capturer;
mod gate;
mod replay;
mod ring;
mod scale;

pub use capturer::{CaptureConfig, CaptureStats, Capturer};
pub use gate::{ChangeGate, GateDecision};
pub use replay::ReplayGrabber;
pub use ring::FrameRing;
pub use scale::{downscale, encode_jpeg, fit_size};
