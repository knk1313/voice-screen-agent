//! Key names -> macOS virtual key codes, modifier flags, and the pure part of
//! building a character table for the active keyboard layout.
//!
//! Named keys and modifiers have fixed codes (they do not move between
//! layouts). Character keys never use a fixed table: virtual key codes are
//! positions, not letters (on AZERTY code 0 types "q"), so characters are
//! resolved through the active layout with [`build_layout_table`].

use std::collections::HashMap;

#[cfg(test)]
use vsa_types::key::Key;
use vsa_types::key::Modifiers;

/// Virtual key code of Escape (the kill-switch key).
pub const ESCAPE_KEY_CODE: u16 = 53;

/// `CGEventFlags` bits for the modifiers.
pub mod cg_flag {
    pub const SHIFT: u64 = 0x0002_0000;
    pub const CONTROL: u64 = 0x0004_0000;
    pub const OPTION: u64 = 0x0008_0000;
    pub const CMD: u64 = 0x0010_0000;
    pub const FN: u64 = 0x0080_0000;
}

/// Fixed codes for every named key and modifier (`kVK_*` in Carbon's
/// `Events.h`).
const NAMED_CODES: &[(&str, u16)] = &[
    ("return", 36),
    ("tab", 48),
    ("space", 49),
    ("delete", 51),
    ("escape", ESCAPE_KEY_CODE),
    ("forwarddelete", 117),
    ("home", 115),
    ("end", 119),
    ("pageup", 116),
    ("pagedown", 121),
    ("left", 123),
    ("right", 124),
    ("down", 125),
    ("up", 126),
    ("f1", 122),
    ("f2", 120),
    ("f3", 99),
    ("f4", 118),
    ("f5", 96),
    ("f6", 97),
    ("f7", 98),
    ("f8", 100),
    ("f9", 101),
    ("f10", 109),
    ("f11", 103),
    ("f12", 111),
    ("cmd", 55),
    ("shift", 56),
    ("option", 58),
    ("control", 59),
    ("fn", 63),
    ("rightcmd", 54),
    ("rightshift", 60),
    ("rightoption", 61),
    ("rightcontrol", 62),
];

/// The fixed virtual key code of a named key or modifier. `None` for
/// character keys (resolve those through the layout) and unknown names.
pub fn named_key_code(name: &str) -> Option<u16> {
    NAMED_CODES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
}

/// True when `key` is typed by a layout-dependent character key.
#[cfg(test)]
pub fn is_character_key(key: &Key) -> bool {
    named_key_code(key.name()).is_none() && key.character().is_some()
}

/// `Modifiers` -> `CGEventFlags` bits.
pub fn cg_flags(m: Modifiers) -> u64 {
    let mut f = 0;
    if m.contains(Modifiers::CMD) {
        f |= cg_flag::CMD;
    }
    if m.contains(Modifiers::SHIFT) {
        f |= cg_flag::SHIFT;
    }
    if m.contains(Modifiers::OPTION) {
        f |= cg_flag::OPTION;
    }
    if m.contains(Modifiers::CONTROL) {
        f |= cg_flag::CONTROL;
    }
    if m.contains(Modifiers::FN) {
        f |= cg_flag::FN;
    }
    f
}

/// Flags for a `Unicode` (typed text) event: never cmd, control or option.
/// Text posted with those flags is delivered as a shortcut (`hold cmd` then
/// `type "q"` would quit the app), so they are dropped whatever the plan
/// says; shift and fn are harmless and kept.
pub fn text_flags(m: Modifiers) -> u64 {
    cg_flags(m - (Modifiers::CMD | Modifiers::CONTROL | Modifiers::OPTION))
}

/// `CGEventFlags` bits -> `Modifiers` (other bits are ignored).
#[cfg(test)]
pub fn modifiers_from_cg(f: u64) -> Modifiers {
    let mut m = Modifiers::empty();
    for (bit, flag) in [
        (cg_flag::CMD, Modifiers::CMD),
        (cg_flag::SHIFT, Modifiers::SHIFT),
        (cg_flag::OPTION, Modifiers::OPTION),
        (cg_flag::CONTROL, Modifiers::CONTROL),
        (cg_flag::FN, Modifiers::FN),
    ] {
        if f & bit != 0 {
            m |= flag;
        }
    }
    m
}

/// A key code plus the layer modifiers needed to type a character with it
/// (e.g. Shift+0 for "=" on some ISO layouts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    pub code: u16,
    /// `CGEventFlags` bits to add to the event's own flags.
    pub flags: u64,
}

/// Modifier-state values for `UCKeyTranslate` (`(EventModifiers >> 8) & 0xff`).
pub const UC_SHIFT: u32 = 0x02;
pub const UC_OPTION: u32 = 0x08;

/// Keep a layout probe's result only when the key is not a dead key.
///
/// `text` is what the key types with dead keys suppressed (for a dead key,
/// that is the accent itself, e.g. `´`); `dead_state` is the dead-key state
/// left after translating the same key again with dead keys enabled.
/// Non-zero means the key only starts a dead-key sequence in the target app,
/// so posting it would not type `text`: the character is then left out of
/// the table (and typed as text instead).
pub fn unless_dead_key(text: Option<String>, dead_state: u32) -> Option<String> {
    if dead_state != 0 { None } else { text }
}

/// Build the character -> stroke table for one layout.
///
/// `probe(code, uc_modifiers)` returns what the key types with those
/// modifiers (or `None`). Main keyboard keys are scanned across the plain,
/// Shift, Option and Shift+Option layers before keypad and extended codes,
/// so keypad keys never shadow shifted punctuation. The first hit wins;
/// characters are stored lower-cased; control characters are skipped.
pub fn build_layout_table(
    mut probe: impl FnMut(u16, u32) -> Option<String>,
) -> HashMap<char, Stroke> {
    let layers: [(u32, u64); 4] = [
        (0, 0),
        (UC_SHIFT, cg_flag::SHIFT),
        (UC_OPTION, cg_flag::OPTION),
        (UC_SHIFT | UC_OPTION, cg_flag::SHIFT | cg_flag::OPTION),
    ];
    let main_codes: Vec<u16> = (0u16..=50).chain([93, 94]).collect();
    let aux_codes: Vec<u16> = (65u16..128).collect();
    let mut out = HashMap::new();
    for codes in [&main_codes, &aux_codes] {
        for (uc_mod, cg) in layers {
            for &code in codes {
                let Some(s) = probe(code, uc_mod) else {
                    continue;
                };
                let lower = s.to_lowercase();
                let mut it = lower.chars();
                let (Some(c), None) = (it.next(), it.next()) else {
                    continue;
                };
                if c.is_control() || u32::from(c) < 0x20 {
                    continue;
                }
                out.entry(c).or_insert(Stroke { code, flags: cg });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::key::{MODIFIER_KEYS, NAMED_KEYS};

    #[test]
    fn s_c2_text_never_carries_shortcut_modifiers() {
        let all = Modifiers::CMD | Modifiers::SHIFT | Modifiers::OPTION | Modifiers::CONTROL;
        assert_eq!(text_flags(all), cg_flag::SHIFT);
        assert_eq!(text_flags(Modifiers::CMD), 0);
        assert_eq!(text_flags(Modifiers::FN), cg_flag::FN);
    }

    #[test]
    fn l5_dead_keys_are_left_out_of_the_table() {
        assert_eq!(unless_dead_key(Some("´".into()), 3), None);
        assert_eq!(unless_dead_key(Some("a".into()), 0), Some("a".into()));
        assert_eq!(unless_dead_key(None, 0), None);
        // A layout where option+e is a dead key: the accent is not mapped.
        let table = build_layout_table(|code, m| match (code, m) {
            (14, 0) => Some("e".into()),
            (14, UC_OPTION) => unless_dead_key(Some("´".into()), 1),
            _ => None,
        });
        assert!(table.contains_key(&'e'));
        assert!(!table.contains_key(&'´'));
    }

    #[test]
    fn every_named_key_and_modifier_has_a_code() {
        for name in NAMED_KEYS {
            assert!(named_key_code(name).is_some(), "missing code for {name}");
        }
        for (name, _) in MODIFIER_KEYS {
            assert!(named_key_code(name).is_some(), "missing code for {name}");
        }
    }

    #[test]
    fn codes_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for (name, code) in NAMED_CODES {
            assert!(seen.insert(*code), "duplicate code for {name}");
        }
    }

    #[test]
    fn known_codes() {
        assert_eq!(named_key_code("escape"), Some(53));
        assert_eq!(named_key_code("return"), Some(36));
        assert_eq!(named_key_code("delete"), Some(51));
        assert_eq!(named_key_code("forwarddelete"), Some(117));
        assert_eq!(named_key_code("cmd"), Some(55));
        assert_eq!(named_key_code("rightcmd"), Some(54));
        assert_eq!(named_key_code("a"), None);
    }

    #[test]
    fn character_keys_are_not_named() {
        assert!(is_character_key(&Key::canonical("a").unwrap()));
        assert!(is_character_key(&Key::canonical("=").unwrap()));
        assert!(!is_character_key(&Key::canonical("return").unwrap()));
        assert!(!is_character_key(&Key::canonical("cmd").unwrap()));
    }

    #[test]
    fn flags_round_trip() {
        for (_, m) in MODIFIER_KEYS {
            assert_eq!(modifiers_from_cg(cg_flags(*m)), *m);
        }
        let all = Modifiers::all();
        assert_eq!(modifiers_from_cg(cg_flags(all)), all);
        assert_eq!(cg_flags(Modifiers::CMD | Modifiers::SHIFT), 0x0012_0000);
        assert_eq!(
            modifiers_from_cg(0x100 | cg_flag::OPTION),
            Modifiers::OPTION
        );
    }

    /// A tiny fake layout: code 0 types "q" (AZERTY-like), code 29 types "à"
    /// plain and "0" with Shift, code 24 types "=" plain, keypad 81 types "=".
    fn fake(code: u16, m: u32) -> Option<String> {
        match (code, m) {
            (0, 0) => Some("q".into()),
            (0, UC_SHIFT) => Some("Q".into()),
            (29, 0) => Some("à".into()),
            (29, UC_SHIFT) => Some("0".into()),
            (24, UC_SHIFT) => Some("+".into()),
            (81, 0) => Some("=".into()),
            (27, UC_OPTION) => Some("=".into()),
            (36, 0) => Some("\r".into()),
            (1, 0) => Some("ab".into()),
            _ => None,
        }
    }

    #[test]
    fn layout_table_prefers_main_keys_and_plain_layer() {
        let t = build_layout_table(fake);
        assert_eq!(t.get(&'q'), Some(&Stroke { code: 0, flags: 0 }));
        assert_eq!(
            t.get(&'0'),
            Some(&Stroke {
                code: 29,
                flags: cg_flag::SHIFT
            })
        );
        // Option layer of a main key beats the keypad's plain layer.
        assert_eq!(
            t.get(&'='),
            Some(&Stroke {
                code: 27,
                flags: cg_flag::OPTION
            })
        );
        assert_eq!(t.get(&'à'), Some(&Stroke { code: 29, flags: 0 }));
        assert!(!t.contains_key(&'\r'));
        assert!(!t.contains_key(&'a'));
    }
}
