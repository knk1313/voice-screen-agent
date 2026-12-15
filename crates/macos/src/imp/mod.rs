//! macOS implementation. Every FFI call sits in a small function with a
//! `// SAFETY:` note; everything that can be decided without the OS lives in
//! the platform-free modules of the crate.

mod apps;
mod displays;
mod input;
mod layout;
mod mic;
mod sck;
mod tap;

pub use apps::{find_app, frontmost_app, on_screen_windows, permissions, running_app_bundle};
pub use displays::{cursor_position, displays};
pub use input::CgEventBackend;
pub use layout::warm_keyboard_layout;
pub use mic::MicSource;
pub use sck::ScreenshotGrabber;
pub use tap::InputTap;

use std::sync::OnceLock;
use std::time::Instant;

/// Monotonic seconds since the first call in this process.
pub(crate) fn mono_now() -> f64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// True on the process's main thread.
pub(crate) fn is_main_thread() -> bool {
    unsafe extern "C" {
        fn pthread_main_np() -> std::ffi::c_int;
    }
    // SAFETY: pthread_main_np takes no arguments and only reads thread state.
    unsafe { pthread_main_np() == 1 }
}
