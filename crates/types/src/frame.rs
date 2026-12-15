//! Captured screen frames and the two capture contracts.
//!
//! [`ScreenGrabber`] is the platform side (grab one image now). [`FrameFeed`]
//! is what the planner reads: a short history of kept frames with waiting.
//! `vsa-capture` sits between them (change gate, JPEG encode, ring buffer).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;

use crate::geometry::Rect;

/// Where a captured area sits in global screen space (points, Y down).
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayGeometry {
    pub display_id: u32,
    pub origin_x: f64,
    pub origin_y: f64,
    pub width_pt: f64,
    pub height_pt: f64,
    /// Backing pixels per point (Retina = 2).
    pub scale: f64,
}

/// One uncompressed grab: tightly packed RGBA8, row-major, no padding.
#[derive(Clone, Debug)]
pub struct RawImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// One kept, downscaled, JPEG-encoded frame.
#[derive(Clone, Debug)]
pub struct Frame {
    pub jpeg: Bytes,
    /// Screenshot pixel space the model sees.
    pub width: u32,
    pub height: u32,
    /// Session-clock seconds at capture.
    pub t: f64,
    /// Strictly increasing per feed.
    pub seq: u64,
    pub display: Option<DisplayGeometry>,
    /// True when the frame passed the change gate (false: heartbeat only).
    pub changed: bool,
    /// Change score against the previous kept frame (0..255).
    pub diff: f32,
    /// Bounding box of what changed, when the gate can tell.
    pub changed_rect: Option<Rect>,
    /// Free-form note, e.g. "inspect 10,20 200x100".
    pub label: String,
}

pub type SharedFrame = Arc<Frame>;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("screen capture is not permitted: {0}")]
    Permission(String),
    #[error("no display to capture: {0}")]
    NoDisplay(String),
    #[error("capture failed: {0}")]
    Failed(String),
}

/// Platform screen capture: one image per call, already scaled so its long
/// edge is at most `max_edge` (never upscaled). Called from a dedicated
/// thread, so it may block.
pub trait ScreenGrabber: Send {
    fn name(&self) -> &str;
    fn display(&self) -> DisplayGeometry;
    fn grab(&mut self, max_edge: u32) -> Result<RawImage, CaptureError>;
}

/// The planner's view of the screen.
#[async_trait]
pub trait FrameFeed: Send + Sync {
    /// Newest kept frame.
    fn newest(&self) -> Option<SharedFrame>;
    /// Up to `n` newest kept frames, oldest first.
    fn latest(&self, n: usize) -> Vec<SharedFrame>;
    /// Session time the screen was last seen to still match the newest frame
    /// (grabs the gate dropped). `None` when unknown.
    fn verified_t(&self) -> Option<f64>;
    /// First frame, waiting up to `timeout`.
    async fn wait_first(&self, timeout: Duration) -> Option<SharedFrame>;
    /// First kept frame marked `changed` with capture time after `t`.
    async fn wait_change_after(&self, t: f64, timeout: Duration) -> Option<SharedFrame>;
}
