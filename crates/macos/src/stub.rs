//! macOS 以外の代替実装。コンストラクタは分かりやすいエラーで失敗し、クエリは
//! 何も返さない。

use std::path::PathBuf;
use std::time::Duration;

use vsa_types::audio::{AudioError, AudioSource, AudioStream};
use vsa_types::control::ObservedInput;
use vsa_types::event::{InputBackend, InputError, OsEvent, PostTarget};
use vsa_types::frame::{CaptureError, DisplayGeometry, RawImage, ScreenGrabber};
use vsa_types::geometry::GlobalPoint;

use crate::{AppInfo, DisplaySwitch, FilterInvalidator, GrabOptions, Permissions};

const UNSUPPORTED: &str = "unsupported: vsa-macos needs macOS";

pub fn displays() -> Vec<DisplayGeometry> {
    Vec::new()
}

pub fn cursor_position() -> Option<GlobalPoint> {
    None
}

pub fn frontmost_app() -> Option<AppInfo> {
    None
}

pub fn frontmost_app_label() -> Option<String> {
    None
}

pub fn frontmost_app_excluding(_skip_pids: &[i32]) -> Option<AppInfo> {
    None
}

pub fn find_app(_name_or_bundle: &str) -> Option<AppInfo> {
    None
}

pub fn host_terminal() -> Option<AppInfo> {
    None
}

pub fn activate_app(_pid: i32) -> bool {
    false
}

pub fn running_app_bundle(_name_or_bundle: &str) -> Option<PathBuf> {
    None
}

pub fn permissions() -> Permissions {
    Permissions::default()
}

pub fn warm_keyboard_layout() {}

pub fn request_screen_recording() -> bool {
    false
}

pub fn request_accessibility() -> bool {
    false
}

pub fn request_input_monitoring() -> bool {
    false
}

pub fn request_microphone(_wait: Duration) -> Option<bool> {
    None
}

pub fn secure_input_active() -> bool {
    false
}

pub fn on_screen_windows() -> Vec<crate::windows::WinInfo> {
    Vec::new()
}

pub fn screen_recording_allowed() -> bool {
    false
}

/// ここにはサービスすべきメインの run loop がない。`until` を待つだけ。
pub fn run_main_queue(until: impl Fn() -> bool) {
    while !until() {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// ScreenCaptureKit の grabber(macOS のみ)。
#[derive(Debug)]
pub struct ScreenshotGrabber {
    display: DisplayGeometry,
    invalidator: FilterInvalidator,
    switch: DisplaySwitch,
}

impl ScreenshotGrabber {
    pub fn new(display: DisplayGeometry, exclude: GrabOptions) -> Result<Self, CaptureError> {
        let _ = (display, exclude);
        Err(CaptureError::Failed(UNSUPPORTED.to_owned()))
    }

    pub fn invalidate_filter(&self) {
        self.invalidator.invalidate();
    }

    pub fn invalidator(&self) -> FilterInvalidator {
        self.invalidator.clone()
    }

    pub fn display_switch(&self) -> DisplaySwitch {
        self.switch.clone()
    }
}

impl ScreenGrabber for ScreenshotGrabber {
    fn name(&self) -> &str {
        "screencapturekit"
    }

    fn display(&self) -> DisplayGeometry {
        self.display.clone()
    }

    fn grab_into(&mut self, _max_edge: u32, _out: &mut RawImage) -> Result<(), CaptureError> {
        Err(CaptureError::Failed(UNSUPPORTED.to_owned()))
    }
}

/// CGEvent の入力バックエンド(macOS のみ)。
#[derive(Debug)]
pub struct CgEventBackend {
    _private: (),
}

impl CgEventBackend {
    pub fn new() -> Result<Self, InputError> {
        Err(InputError::Failed(UNSUPPORTED.to_owned()))
    }

    pub fn settle(&mut self) {}
}

impl InputBackend for CgEventBackend {
    fn name(&self) -> &str {
        "cgevent"
    }

    /// 入力したテキストの後で、入力ソースを元に戻す(固有メソッドの
    /// [`CgEventBackend::settle`])。
    fn settle(&mut self) {
        CgEventBackend::settle(self);
    }

    fn post(&mut self, _event: &OsEvent, _target: PostTarget) -> Result<(), InputError> {
        Err(InputError::Failed(UNSUPPORTED.to_owned()))
    }
}

/// listen-only の入力 tap(macOS のみ)。
#[derive(Debug)]
pub struct InputTap {
    _private: (),
}

impl InputTap {
    pub fn start(on_input: Box<dyn Fn(ObservedInput) + Send>) -> Result<InputTap, InputError> {
        drop(on_input);
        Err(InputError::Failed(UNSUPPORTED.to_owned()))
    }

    pub fn start_with_lost(
        on_input: Box<dyn Fn(ObservedInput) + Send>,
        on_lost: Box<dyn FnOnce(String) + Send>,
    ) -> Result<InputTap, InputError> {
        drop(on_lost);
        Self::start(on_input)
    }

    pub fn is_alive(&self) -> bool {
        false
    }
}

/// マイク(macOS のみ)。
#[derive(Debug)]
pub struct MicSource {
    _private: (),
}

impl MicSource {
    pub fn new() -> Result<Self, AudioError> {
        Err(AudioError::NoDevice(UNSUPPORTED.to_owned()))
    }

    pub fn with_rate(rate: u32) -> Result<Self, AudioError> {
        let _ = rate;
        Self::new()
    }
}

impl AudioSource for MicSource {
    fn name(&self) -> &str {
        "microphone"
    }

    fn start(self: Box<Self>) -> Result<AudioStream, AudioError> {
        Err(AudioError::NoDevice(UNSUPPORTED.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructors_fail_and_queries_are_empty() {
        let d = DisplayGeometry {
            display_id: 1,
            origin_x: 0.0,
            origin_y: 0.0,
            width_pt: 10.0,
            height_pt: 10.0,
            scale: 1.0,
        };
        assert!(ScreenshotGrabber::new(d, GrabOptions::default()).is_err());
        assert!(CgEventBackend::new().is_err());
        assert!(InputTap::start(Box::new(|_| {})).is_err());
        assert!(MicSource::new().is_err());
        assert!(crate::displays().is_empty());
        assert!(crate::display_under_cursor().is_none());
        assert!(crate::frontmost_app().is_none());
        assert!(crate::find_app("Safari").is_none());
        assert!(crate::host_terminal().is_none());
        assert!(crate::frontmost_app_excluding(&[1]).is_none());
        assert!(crate::default_target_app().is_none());
        assert!(!crate::activate_app(1));
        assert_eq!(crate::permissions(), Permissions::default());
        assert!(!crate::request_screen_recording());
        assert!(!crate::request_accessibility());
        assert_eq!(crate::request_microphone(Duration::ZERO), None);
        assert!(!crate::secure_input_active());
        assert!(InputTap::start_with_lost(Box::new(|_| {}), Box::new(|_| {})).is_err());
        let calls = std::cell::Cell::new(0);
        crate::run_main_queue(|| {
            calls.set(calls.get() + 1);
            calls.get() > 1
        });
        assert_eq!(calls.get(), 2);
    }
}
