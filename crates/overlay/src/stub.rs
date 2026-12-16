//! macOS 以外向けの代替実装。公開する型は同じだが、何も表示できない。

use crate::{OverlayError, OverlayHandle};

/// オーバーレイのメインスレッド側。macOS 以外では構築されない。
#[derive(Debug)]
pub struct OverlayApp {
    _private: (),
}

/// macOS 以外では常に `Err(OverlayError::Unsupported)` を返す。
pub fn overlay() -> Result<(OverlayHandle, OverlayApp), OverlayError> {
    Err(OverlayError::Unsupported)
}

impl OverlayApp {
    /// macOS 以外にはウィンドウがないので、`f` は呼ばれない。
    pub fn on_windows_changed(self, f: Box<dyn Fn() + Send>) -> Self {
        drop(f);
        self
    }

    /// macOS 以外には実行するものがない。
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
