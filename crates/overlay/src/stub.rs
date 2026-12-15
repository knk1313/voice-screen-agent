//! Non-macOS stand-in: the same public types, but nothing can be shown.

use crate::{OverlayError, OverlayHandle};

/// The main-thread half of the overlay. Never constructed off macOS.
#[derive(Debug)]
pub struct OverlayApp {
    _private: (),
}

/// Always `Err(OverlayError::Unsupported)` off macOS.
pub fn overlay() -> Result<(OverlayHandle, OverlayApp), OverlayError> {
    Err(OverlayError::Unsupported)
}

impl OverlayApp {
    /// Off macOS there are no windows, so `f` is never called.
    pub fn on_windows_changed(self, f: Box<dyn Fn() + Send>) -> Self {
        drop(f);
        self
    }

    /// Off macOS there is nothing to run.
    pub fn run(self) -> Result<(), OverlayError> {
        Err(OverlayError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_is_unsupported() {
        assert!(matches!(overlay(), Err(OverlayError::Unsupported)));
    }
}
