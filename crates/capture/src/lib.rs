//! Screen capture pipeline: downscale, change gate, frame ring, capture
//! thread and a replay grabber.
//!
//! Data flows `ScreenGrabber -> downscale -> ChangeGate -> JPEG -> FrameRing`.
//! The platform side (`ScreenGrabber`) and the planner side (`FrameFeed`) are
//! contracts in `vsa-types`; this crate is everything in between. It runs for
//! the whole session, so the capture thread keeps one grab buffer, one
//! downscale buffer and one RGB scratch buffer for the JPEG encoder and reuses
//! them for every grab. A kept frame still allocates its JPEG bytes, but only
//! when the screen changed: an unchanged heartbeat frame shares the previous
//! JPEG. Between runs the thread can idle at a lower rate
//! ([`Capturer::set_active`]).

mod capturer;
mod gate;
mod replay;
mod ring;
mod scale;

pub use capturer::{CaptureConfig, CaptureStats, Capturer};
pub use gate::{ChangeGate, GateDecision};
pub use replay::ReplayGrabber;
pub use ring::FrameRing;
pub use scale::{downscale, encode_jpeg};
