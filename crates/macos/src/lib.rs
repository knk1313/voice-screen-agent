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
//! resampling and restart rules, host-terminal detection, the overlay
//! exclusion rule, the input-source switch rules) live in private modules
//! and are tested on every OS.
//!
//! Apps are identified by pid and bundle identifier ([`AppInfo::same_app`]),
//! never by display name, which is translated.
//!
//! Requirements and threading:
//!
//! - macOS 14 or later. ScreenCaptureKit is linked normally, so the binary
//!   does not start before macOS 12.3, and [`ScreenshotGrabber`] needs
//!   `SCScreenshotManager` (14). Weak-linking would be the binary's job
//!   (`-Wl,-weak_framework,ScreenCaptureKit`).
//! - The main thread must run [`run_main_queue`] (or the overlay's loop)
//!   while the agent works on other threads: the keyboard-layout and
//!   input-source calls run there.
//! - Privacy prompts go to the "responsible" app: the terminal when run from
//!   one. Started another way (launchd, some editors), a bare binary has no
//!   `NSMicrophoneUsageDescription` and macOS kills it at the first
//!   microphone use; the binary must then embed an Info.plist.

// Platform-free helpers: private, tested in place. Most are only used by
// the macOS implementation, so they look unused elsewhere.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod classify;
mod cli_grab;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod dsp;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod exclusion;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod handoff;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod ime;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod keycodes;
mod opener;
mod permits;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod pixels;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod restart;
mod speech;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod terminal;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod windows;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

#[cfg(target_os = "macos")]
use imp as platform;
#[cfg(not(target_os = "macos"))]
use stub as platform;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use vsa_types::frame::DisplayGeometry;
use vsa_types::geometry::GlobalPoint;

pub use cli_grab::CliGrabber;
pub use opener::MacOpener;
pub use permits::{MissingPermission, PermissionKind, PermissionNeeds, missing_permissions};
pub use platform::{CgEventBackend, InputTap, MicSource, ScreenshotGrabber};
pub use speech::SpeechPresenter;

/// Written into `kCGEventSourceUserData` on everything we post, so the
/// listen-only tap can tell agent input from the user's.
pub const AGENT_TAG: i64 = 0x05C7_D1FE;

/// A running application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppInfo {
    pub pid: i32,
    /// Display name (`localizedName`): translated, so for messages only.
    pub name: String,
    /// `com.apple.Terminal`; `None` for a process without a bundle.
    pub bundle_id: Option<String>,
}

impl AppInfo {
    /// The same app: the same process, or the same bundle identifier
    /// (case-insensitive). Never compares display names, which are
    /// translated (review round 2, H1).
    pub fn same_app(&self, other: &AppInfo) -> bool {
        self.pid == other.pid
            || terminal::same_bundle(self.bundle_id.as_deref(), other.bundle_id.as_deref())
    }
}

impl From<AppInfo> for vsa_types::AppRef {
    fn from(a: AppInfo) -> Self {
        vsa_types::AppRef {
            pid: a.pid,
            name: a.name,
            bundle_id: a.bundle_id,
        }
    }
}

/// A handle that makes a [`ScreenshotGrabber`] rebuild its content filter
/// before its next grab. Cheap to clone and usable from any thread after the
/// grabber has moved to the capture thread. The grabber already rebuilds
/// when our own on-screen window count changes; call this after creating or
/// re-arranging our own windows in a way the count does not show.
#[derive(Clone, Debug, Default)]
pub struct FilterInvalidator(Arc<AtomicBool>);

impl FilterInvalidator {
    pub fn invalidate(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// True once after each [`FilterInvalidator::invalidate`].
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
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

/// The frontmost app: the system's answer (`NSWorkspace`), else the owner
/// of the frontmost visible normal window (fully transparent windows do
/// not count). Never this process. This is the truth about who receives
/// input, so it can be the terminal that runs vsa: that is what the
/// terminal-in-front checks need. For a default target use
/// [`default_target_app`].
pub fn frontmost_app() -> Option<AppInfo> {
    platform::frontmost_app()
}

/// [`frontmost_app`], skipping the apps with these pids: the system's
/// frontmost app if it is not skipped, else the owner of the frontmost
/// visible normal window that is not skipped.
pub fn frontmost_app_excluding(skip_pids: &[i32]) -> Option<AppInfo> {
    platform::frontmost_app_excluding(skip_pids)
}

/// The app Background mode should target when none was named: the
/// frontmost app that is not the terminal running vsa ([`host_terminal`]),
/// so typing `vsa run --mode background ...` in a terminal never makes the
/// terminal the target (review round 2, M2; design review F1). `None` when
/// no other app has a visible window. When the host terminal is unknown
/// (an unknown terminal, tmux, ssh) this is [`frontmost_app`], which may
/// then be the terminal: the caller should refuse a host-terminal target
/// or require `--target-app`.
pub fn default_target_app() -> Option<AppInfo> {
    let skip: Vec<i32> = host_terminal().map(|t| t.pid).into_iter().collect();
    frontmost_app_excluding(&skip)
}

/// The terminal app that runs this process, by bundle identifier: the
/// first regular app among our parent processes (the "responsible" app),
/// else the running app named by `__CFBundleIdentifier` (LaunchServices
/// sets it for every app it starts; shells inherit it), else the running
/// app for `TERM_PROGRAM` (`Apple_Terminal` -> `com.apple.Terminal`, ...).
/// Over ssh (`SSH_CONNECTION` set) only the parent chain counts. `None`
/// when none of these finds a running app (tmux started elsewhere, an
/// unknown terminal): callers must treat that as "cannot tell", never as
/// "not the terminal".
pub fn host_terminal() -> Option<AppInfo> {
    platform::host_terminal()
}

/// Bring the app with this pid to the front, for example the app the user
/// was in before a confirmation prompt took them to the terminal. Asks the
/// app to activate; since macOS 14 a request from a process that is not
/// the active app may be ignored, so after 400 ms without effect it asks
/// LaunchServices through `/usr/bin/open`. Returns true once the app is in
/// front (blocks up to about 3 s: call it from `spawn_blocking`). False for
/// a pid that is gone, has no app, or did not come forward.
pub fn activate_app(pid: i32) -> bool {
    platform::activate_app(pid)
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

/// The current permission state. Queries only: nothing is prompted.
pub fn permissions() -> Permissions {
    platform::permissions()
}

/// Ask for Screen Recording: true when already granted. Otherwise the
/// system lists this app (or the terminal it runs in) in System Settings and
/// may show its prompt once; the grant takes effect after a restart.
/// Returns at once.
pub fn request_screen_recording() -> bool {
    platform::request_screen_recording()
}

/// Ask for Accessibility (posting input, reading other apps' UI): true when
/// already trusted. Otherwise the system shows its prompt and lists the app
/// in System Settings. Returns at once.
pub fn request_accessibility() -> bool {
    platform::request_accessibility()
}

/// Ask for Input Monitoring (the listen-only tap behind the kill switch):
/// true when already granted. Returns at once.
pub fn request_input_monitoring() -> bool {
    platform::request_input_monitoring()
}

/// Ask for every grant in `needs` that is missing (Screen Recording,
/// Accessibility, Input Monitoring: each shows its prompt or lists the app
/// in System Settings) and return all that are still missing, so a first
/// live run can name them together instead of failing at each in turn
/// (review round 2, L10). A refused microphone is listed, an undecided one
/// is not (the voice input asks for it and waits for the answer). Returns
/// at once.
pub fn request_missing(needs: &PermissionNeeds) -> Vec<MissingPermission> {
    let have = permissions();
    let missing = missing_permissions(&have, needs);
    for m in &missing {
        let _ = match m.kind {
            PermissionKind::ScreenRecording => request_screen_recording(),
            PermissionKind::Accessibility => request_accessibility(),
            PermissionKind::InputMonitoring => request_input_monitoring(),
            PermissionKind::Microphone => false,
        };
    }
    missing
}

/// Ask for the microphone. `Some(true)`/`Some(false)` when the answer is
/// known (already decided, or the user answered the prompt within `wait`);
/// `None` when the prompt is still open after `wait` (pass
/// `Duration::ZERO` to only show it) or the check is unavailable.
pub fn request_microphone(wait: Duration) -> Option<bool> {
    platform::request_microphone(wait)
}

/// True while Secure Event Input is on (a password field or a terminal's
/// Secure Keyboard Entry has focus). Event taps then receive no key events,
/// so Esc twice cannot stop the agent: acting modes should pause or warn.
pub fn secure_input_active() -> bool {
    platform::secure_input_active()
}

/// Service the main thread until `until()` returns true: run the main run
/// loop (which drains the main dispatch queue) in short slices, checking
/// `until` between them. Call it on the main thread whenever the overlay's
/// loop is not running there, with the async work on a worker thread.
///
/// The keyboard-layout table is built here on the main thread and rebuilt
/// when the user switches layouts, and the running-app list stays current.
/// Without it, typing a character key fails with a clear error instead of
/// using a stale layout. Called off the main thread it only waits for
/// `until`.
pub fn run_main_queue(until: impl Fn() -> bool) {
    platform::run_main_queue(until);
}

/// Build the character table for the active keyboard layout now and start
/// watching for layout switches. Call it once from the main thread at
/// startup (the layout APIs must run there; see [`CgEventBackend`]); the
/// rebuilds after a switch need the main thread to keep running its loop
/// ([`run_main_queue`] or the overlay). Does nothing off the main thread.
pub fn warm_keyboard_layout() {
    platform::warm_keyboard_layout();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h1_filter_invalidator_fires_once_per_invalidate() {
        let inv = FilterInvalidator::default();
        let shared = inv.clone();
        assert!(!inv.take());
        shared.invalidate();
        assert!(inv.take());
        assert!(!inv.take());
    }
}
