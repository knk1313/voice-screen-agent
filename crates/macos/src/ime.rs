//! When typed text must bypass the active input method.
//!
//! Text is posted as key events carrying a Unicode string. With a composing
//! input method active (Japanese, Chinese, Korean...) the app hands those
//! events to the input method, which can turn "hello" into kana or leave it
//! in an uncommitted composition. Before typing, the CGEvent backend selects
//! the current ASCII-capable input source and restores the user's source
//! afterwards. This module holds the platform-free decision.

use std::sync::atomic::{AtomicBool, Ordering};

/// Set when selecting the user's input source again failed.
static RESTORE_FAILED: AtomicBool = AtomicBool::new(false);

/// Record that giving the user's input source back failed (the backend
/// cannot print; the CLI reads this with [`take_restore_failure`]).
pub(crate) fn note_restore_failure() {
    RESTORE_FAILED.store(true, Ordering::SeqCst);
}

/// Whether giving the user's input source back after typed text failed
/// since the last call (their keyboard may still be on an ASCII layout).
pub fn take_restore_failure() -> bool {
    RESTORE_FAILED.swap(false, Ordering::SeqCst)
}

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
/// ASCII-capable one such as a full-width or romaji mode). A plain keyboard
/// layout passes text through unchanged whatever its letters (Russian,
/// Greek, Hebrew...): the posted events carry their own Unicode string, and
/// a layout has no input method that could take them.
pub fn needs_ascii_switch(current: &SourceInfo, ascii: &SourceInfo) -> bool {
    let plain = current.kind == KEYBOARD_LAYOUT_TYPE;
    !plain && current.id != ascii.id
}

/// The user's input source while typed text goes through an ASCII one,
/// and when to give it back. Generic over the saved source so the rules
/// are tested without TIS.
///
/// The switch must not outlive a command. The backend
/// gives the source back before its next non-text event, when a command
/// ends (`settle`), when it is dropped, and, as a backstop that needs no
/// caller, when nothing was typed for a short idle time.
#[derive(Debug)]
pub struct SwitchSlot<S> {
    saved: Option<S>,
    /// Bumped on every text event; an idle restore only runs when it has
    /// not changed since the restore was scheduled.
    generation: u64,
}

impl<S> Default for SwitchSlot<S> {
    fn default() -> Self {
        Self {
            saved: None,
            generation: 0,
        }
    }
}

impl<S> SwitchSlot<S> {
    /// True while an ASCII source is selected on our behalf.
    pub fn is_switched(&self) -> bool {
        self.saved.is_some()
    }

    /// Remember the source to select again (after a switch happened).
    pub fn switched(&mut self, saved: S) {
        self.saved = Some(saved);
    }

    /// A text event was posted; returns the generation an idle restore
    /// must still see to run.
    pub fn typed(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Give the source back now (once).
    pub fn take(&mut self) -> Option<S> {
        self.saved.take()
    }

    /// Give the source back only when nothing was typed since `generation`
    /// was handed out.
    pub fn take_if_idle(&mut self, generation: u64) -> Option<S> {
        if self.generation == generation {
            self.saved.take()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_restore_is_reported_once() {
        assert!(!take_restore_failure());
        note_restore_failure();
        assert!(take_restore_failure());
        assert!(!take_restore_failure());
    }

    #[test]
    fn idle_restore_waits_for_typing_to_stop() {
        let mut slot = SwitchSlot::<&str>::default();
        assert!(!slot.is_switched());
        slot.switched("kotoeri");
        let first = slot.typed();
        let second = slot.typed();
        // The restore scheduled after the first event finds more typing.
        assert_eq!(slot.take_if_idle(first), None);
        assert!(slot.is_switched());
        assert_eq!(slot.take_if_idle(second), Some("kotoeri"));
        assert!(!slot.is_switched());
    }

    #[test]
    fn the_source_is_given_back_exactly_once() {
        let mut slot = SwitchSlot::<&str>::default();
        slot.switched("kotoeri");
        let g = slot.typed();
        assert_eq!(slot.take(), Some("kotoeri"));
        assert_eq!(slot.take(), None);
        assert_eq!(slot.take_if_idle(g), None);
    }

    fn src(id: &str, kind: &str, ascii: bool) -> SourceInfo {
        SourceInfo {
            id: id.to_owned(),
            kind: kind.to_owned(),
            ascii_capable: ascii,
        }
    }

    #[test]
    fn composing_input_methods_switch_to_ascii_and_plain_layouts_do_not() {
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
        // A plain layout that is not ASCII-capable composes nothing.
        assert!(!needs_ascii_switch(&russian, &abc));
        // Already plain, or nothing else to switch to.
        assert!(!needs_ascii_switch(&abc, &abc));
        assert!(!needs_ascii_switch(
            &src("com.apple.keylayout.French", KEYBOARD_LAYOUT_TYPE, true),
            &abc
        ));
        assert!(!needs_ascii_switch(&romaji, &romaji));
    }
}
