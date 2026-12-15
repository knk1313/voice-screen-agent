//! vsa-macos: the macOS platform layer (see docs/DESIGN.md section 4.8).
//!
//! Displays and the cursor, screen grabbing (ScreenCaptureKit one-shot
//! screenshots, with `/usr/sbin/screencapture` as a fallback), posting
//! input with `CGEvent` (system-wide or to one process), a listen-only input
//! tap, the microphone, opening apps, speech through `/usr/bin/say`, and
//! permission checks.
//!
//! The crate builds everywhere. On other systems the constructors return an
//! error and the queries return nothing; the platform-free parts (key codes,
//! event classification, pixel conversion, `open` resolution, audio
//! resampling) live in their own modules and are tested on every OS.

pub mod classify;
pub mod cli_grab;
pub mod dsp;
pub mod keycodes;
pub mod opener;
pub mod pixels;
pub mod speech;
pub mod windows;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

#[cfg(target_os = "macos")]
use imp as platform;
#[cfg(not(target_os = "macos"))]
use stub as platform;

use std::path::PathBuf;

use vsa_types::frame::DisplayGeometry;
use vsa_types::geometry::GlobalPoint;

pub use cli_grab::CliGrabber;
pub use opener::MacOpener;
pub use platform::{CgEventBackend, InputTap, MicSource, ScreenshotGrabber};
pub use speech::SpeechPresenter;

/// Written into `kCGEventSourceUserData` on everything we post, so the
/// listen-only tap can tell agent input from the user's.
pub const AGENT_TAG: i64 = 0x05C7_D1FE;

/// A running application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppInfo {
    pub pid: i32,
    pub name: String,
}

/// What a [`ScreenshotGrabber`] leaves out of its pictures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrabOptions {
    /// Leave out every window of this process (the overlay). Default true.
    pub exclude_own_process: bool,
    /// Also leave out these apps (bundle identifiers).
    pub exclude_bundle_ids: Vec<String>,
    /// Draw the pointer into the picture. Default true.
    pub shows_cursor: bool,
}

impl Default for GrabOptions {
    fn default() -> Self {
        Self {
            exclude_own_process: true,
            exclude_bundle_ids: Vec::new(),
            shows_cursor: true,
        }
    }
}

/// Privacy permissions this process holds. `None` means the system cannot
/// say without prompting (or the check is not available).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    pub screen_recording: bool,
    pub accessibility: bool,
    pub input_monitoring: Option<bool>,
    pub microphone: Option<bool>,
}

/// Active displays in global points, main display first.
pub fn displays() -> Vec<DisplayGeometry> {
    platform::displays()
}

/// The display the pointer is on.
pub fn display_under_cursor() -> Option<DisplayGeometry> {
    let p = cursor_position()?;
    let all = displays();
    windows::display_at(&all, p).cloned()
}

/// The pointer position in global points.
pub fn cursor_position() -> Option<GlobalPoint> {
    platform::cursor_position()
}

/// The app that owns the frontmost normal window (falls back to the
/// system's notion of the frontmost app).
pub fn frontmost_app() -> Option<AppInfo> {
    platform::frontmost_app()
}

/// A running app by bundle identifier, then localized name, then executable
/// name (all case-insensitive).
pub fn find_app(name_or_bundle: &str) -> Option<AppInfo> {
    platform::find_app(name_or_bundle)
}

/// The bundle path of a running app found like [`find_app`].
pub(crate) fn running_app_bundle(name_or_bundle: &str) -> Option<PathBuf> {
    platform::running_app_bundle(name_or_bundle)
}

pub fn permissions() -> Permissions {
    platform::permissions()
}

/// Build the character table for the active keyboard layout now. Call this
/// once from the main thread at startup when the main thread will not run
/// a Cocoa/dispatch loop later (the layout APIs must run on the main
/// thread; see [`CgEventBackend`]). Harmless anywhere else.
pub fn warm_keyboard_layout() {
    platform::warm_keyboard_layout();
}
