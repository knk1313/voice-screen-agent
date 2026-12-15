//! Canonical key names, modifiers and mouse buttons.
//!
//! A [`Key`] is a canonical lower-case name. The grammar crate normalises what
//! models write ("Enter", "ctrl", "⌘") into these names; platform crates map
//! them to key codes. Both use [`NAMED_KEYS`] so they cannot drift apart.

use std::fmt;

use bitflags::bitflags;

bitflags! {
    /// Modifier flags carried by OS events.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
    pub struct Modifiers: u8 {
        const CMD = 1;
        const SHIFT = 1 << 1;
        const OPTION = 1 << 2;
        const CONTROL = 1 << 3;
        const FN = 1 << 4;
    }
}

/// Modifier key names. The `right*` variants are distinct keys with the same flag.
pub const MODIFIER_KEYS: &[(&str, Modifiers)] = &[
    ("cmd", Modifiers::CMD),
    ("shift", Modifiers::SHIFT),
    ("option", Modifiers::OPTION),
    ("control", Modifiers::CONTROL),
    ("fn", Modifiers::FN),
    ("rightcmd", Modifiers::CMD),
    ("rightshift", Modifiers::SHIFT),
    ("rightoption", Modifiers::OPTION),
    ("rightcontrol", Modifiers::CONTROL),
];

/// Non-character, non-modifier keys. `delete` is Backspace; `forwarddelete`
/// is the key that removes the next character.
pub const NAMED_KEYS: &[&str] = &[
    "return",
    "tab",
    "space",
    "delete",
    "forwarddelete",
    "escape",
    "up",
    "down",
    "left",
    "right",
    "home",
    "end",
    "pageup",
    "pagedown",
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "f11",
    "f12",
];

/// Keys that cannot activate, submit or delete anything, so a plain `press`
/// of them is neither risk-checked nor judged on the screen:
///
/// - arrows, `pageup`, `pagedown`, `home`, `end`: move the caret, the
///   selection or the scroll position. At most they change the value of a
///   focused list or slider, which another arrow undoes.
/// - `tab`: moves focus to the next control. It does not activate it; the
///   key that would (`space`, `return`) is checked.
/// - `escape`: by convention Cancel, the non-destructive choice of a dialog
///   (macOS binds Escape to Cancel, never to "Don't Save" or Delete). It can
///   close a sheet with typed input, but sends, deletes and buys nothing.
///
/// Never here: `space` (activates the focused button or checkbox, toggles
/// playback, opens Quick Look), `return` (activates the default button,
/// submits forms, sends messages), `delete`/`forwarddelete`, function keys.
pub const SAFE_KEYS: &[&str] = &[
    "up", "down", "left", "right", "tab", "escape", "pageup", "pagedown", "home", "end",
];

/// Navigation, view and clipboard combos that are neither risk-checked nor
/// judged on the screen (matched as exact key sets with
/// [`crate::Command::is_combo`]). Left out on purpose: `cmd+a` (select all,
/// after which one ordinary `type` replaces a whole document), `cmd+v`
/// (paste: into a terminal it runs as shell), `cmd+r` (Run in Xcode and
/// other IDEs, reload discards form input) and `cmd+tab`/`cmd+shift+tab`
/// (switch apps: they can bring the terminal that runs the agent to the
/// front).
pub const SAFE_COMBOS: &[&[&str]] = &[
    &["cmd", "l"],
    &["cmd", "t"],
    &["cmd", "f"],
    &["cmd", "c"],
    &["cmd", "z"],
    &["cmd", "space"],
    &["cmd", "shift", "t"],
    &["cmd", "["],
    &["cmd", "]"],
    &["cmd", "="],
    &["cmd", "+"],
    &["cmd", "-"],
    &["shift", "tab"],
    &["control", "tab"],
    &["control", "shift", "tab"],
];

/// A canonical key: a modifier name, a [`NAMED_KEYS`] entry, or one printable
/// lower-case character ("a", "1", "/", "=").
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key(String);

impl Key {
    /// Build a key from an already canonical name. Returns `None` for
    /// anything that is not canonical; use the grammar crate to normalise
    /// free-form input.
    pub fn canonical(name: &str) -> Option<Self> {
        let is_char = {
            let mut it = name.chars();
            matches!((it.next(), it.next()), (Some(c), None) if !c.is_control() && !c.is_uppercase() && c != ' ')
        };
        let known =
            is_char || NAMED_KEYS.contains(&name) || MODIFIER_KEYS.iter().any(|(n, _)| *n == name);
        known.then(|| Self(name.to_owned()))
    }

    pub fn name(&self) -> &str {
        &self.0
    }

    /// The flag this key sets while held, when it is a modifier.
    pub fn modifier(&self) -> Option<Modifiers> {
        MODIFIER_KEYS
            .iter()
            .find(|(n, _)| *n == self.0)
            .map(|(_, m)| *m)
    }

    pub fn is_modifier(&self) -> bool {
        self.modifier().is_some()
    }

    /// The same key without the `right` prefix ("rightcmd" -> "cmd").
    /// Rules that match shortcuts compare on this.
    pub fn base_name(&self) -> &str {
        match self.0.strip_prefix("right") {
            Some(rest) if !rest.is_empty() => rest,
            _ => &self.0,
        }
    }

    /// The single character this key types, when it is a character key.
    pub fn character(&self) -> Option<char> {
        let mut it = self.0.chars();
        match (it.next(), it.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

impl fmt::Display for MouseButton {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_accepts_only_canonical_names() {
        assert!(Key::canonical("cmd").is_some());
        assert!(Key::canonical("return").is_some());
        assert!(Key::canonical("a").is_some());
        assert!(Key::canonical("=").is_some());
        assert!(Key::canonical("A").is_none());
        assert!(Key::canonical("enter").is_none());
        assert!(Key::canonical("").is_none());
        assert!(Key::canonical(" ").is_none());
    }

    #[test]
    fn right_variants_share_flag_and_base_name() {
        let k = Key::canonical("rightcmd").unwrap();
        assert_eq!(k.modifier(), Some(Modifiers::CMD));
        assert_eq!(k.base_name(), "cmd");
        assert_eq!(Key::canonical("right").unwrap().base_name(), "right");
    }
}
