//! When typed text must bypass the active input method.
//!
//! Text is posted as key events carrying a Unicode string. With a composing
//! input method active (Japanese, Chinese, Korean...) the app hands those
//! events to the input method, which can turn "hello" into kana or leave it
//! in an uncommitted composition. Before typing, the CGEvent backend selects
//! the current ASCII-capable input source and restores the user's source
//! afterwards. This module holds the platform-free decision.

/// `kTISTypeKeyboardLayout`: a plain keyboard layout (no input method).
pub const KEYBOARD_LAYOUT_TYPE: &str = "TISTypeKeyboardLayout";

/// The parts of a text input source the decision needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceInfo {
    /// `kTISPropertyInputSourceID`.
    pub id: String,
    /// `kTISPropertyInputSourceType`.
    pub kind: String,
    /// `kTISPropertyInputSourceIsASCIICapable`.
    pub ascii_capable: bool,
}

/// True when `current` may compose typed text and `ascii` is a different
/// source to switch to. Any input method or input mode counts (even an
/// ASCII-capable one such as a full-width or romaji mode): only a plain
/// ASCII-capable keyboard layout passes text through unchanged.
pub fn needs_ascii_switch(current: &SourceInfo, ascii: &SourceInfo) -> bool {
    let plain = current.kind == KEYBOARD_LAYOUT_TYPE && current.ascii_capable;
    !plain && current.id != ascii.id
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(id: &str, kind: &str, ascii: bool) -> SourceInfo {
        SourceInfo {
            id: id.to_owned(),
            kind: kind.to_owned(),
            ascii_capable: ascii,
        }
    }

    #[test]
    fn m5_composing_input_methods_switch_to_ascii() {
        let abc = src("com.apple.keylayout.ABC", KEYBOARD_LAYOUT_TYPE, true);
        let hiragana = src(
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese",
            "TISTypeKeyboardInputMode",
            false,
        );
        let romaji = src(
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Roman",
            "TISTypeKeyboardInputMode",
            true,
        );
        let russian = src("com.apple.keylayout.Russian", KEYBOARD_LAYOUT_TYPE, false);
        assert!(needs_ascii_switch(&hiragana, &abc));
        assert!(needs_ascii_switch(&romaji, &abc));
        assert!(needs_ascii_switch(&russian, &abc));
        // Already plain, or nothing else to switch to.
        assert!(!needs_ascii_switch(&abc, &abc));
        assert!(!needs_ascii_switch(
            &src("com.apple.keylayout.French", KEYBOARD_LAYOUT_TYPE, true),
            &abc
        ));
        assert!(!needs_ascii_switch(&romaji, &romaji));
    }
}
