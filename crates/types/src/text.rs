//! The one sanitiser for untrusted text (model replies, app labels,
//! transcripts) shown to a person.
//!
//! Every crate that shows such text uses these functions; no crate keeps its
//! own list of characters.

use std::fmt::Write as _;

/// Invisible format characters that can make shown text read differently
/// from what it is: bidi overrides and marks, zero-width characters, the
/// line and paragraph separators, tags, and the other Unicode `Cf`
/// characters that render as nothing.
pub fn is_hidden_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE007F
    )
}

/// A control character (C0, DEL, C1: so also ESC and CSI) or a hidden
/// format character.
pub fn is_hidden_or_control(c: char) -> bool {
    c.is_control() || is_hidden_format(c)
}

/// `text` safe for one terminal line: every character for which
/// [`is_hidden_or_control`] holds is shown as a visible `\u{..}` escape
/// (lowercase hex). No escape sequence survives, no line break, and the
/// reader still sees that the text contained one.
pub fn escape_hidden(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden_or_control(c) {
            // Writing to a String cannot fail.
            let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// Terminal columns of `c`: 2 for East Asian wide and fullwidth
/// characters (CJK, kana, hangul, fullwidth forms, most emoji), else 1.
/// A small range check, close enough for aligning tables.
pub fn char_width(c: char) -> usize {
    let wide = matches!(u32::from(c),
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F900..=0x1F9FF
        | 0x20000..=0x2FFFD
        | 0x30000..=0x3FFFD);
    if wide { 2 } else { 1 }
}

/// Terminal columns of `text` (see [`char_width`]).
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_text_is_unchanged() {
        assert_eq!(
            escape_hidden("café 日本 \"q\" \\n 👩‍💻"),
            "café 日本 \"q\" \\n 👩\\u{200d}💻"
        );
        assert_eq!(escape_hidden(""), "");
    }

    #[test]
    fn controls_and_format_characters_are_escaped() {
        assert_eq!(
            escape_hidden("a\u{1b}]0;x\u{7}\u{9b}31m\nb\u{202e}c\u{200b}\u{feff}\u{e0041}"),
            "a\\u{1b}]0;x\\u{7}\\u{9b}31m\\u{a}b\\u{202e}c\\u{200b}\\u{feff}\\u{e0041}"
        );
        let out = escape_hidden("\u{0}\u{7f}\u{2028}\u{2029}\u{ad}\u{61c}");
        assert!(!out.chars().any(is_hidden_or_control), "{out:?}");
    }

    #[test]
    fn classification() {
        for c in ['\u{1b}', '\u{9b}', '\u{7f}', '\n', '\t'] {
            assert!(is_hidden_or_control(c) && !is_hidden_format(c), "{c:?}");
        }
        for c in ['\u{200b}', '\u{202e}', '\u{2066}', '\u{2028}', '\u{e0001}'] {
            assert!(is_hidden_format(c), "{c:?}");
        }
        for c in ['a', 'é', '日', ' ', '😀', '\u{fe0f}'] {
            assert!(!is_hidden_or_control(c), "{c:?}");
        }
    }

    #[test]
    fn display_width_counts_east_asian_wide_characters_twice() {
        assert_eq!(display_width("type \"hi\""), 9);
        assert_eq!(display_width("日本語"), 6);
        assert_eq!(display_width("ｶ"), 1, "halfwidth katakana");
        assert_eq!(display_width("Ａ"), 2, "fullwidth A");
        assert_eq!(display_width("한글"), 4);
        assert_eq!(char_width('é'), 1);
    }
}
