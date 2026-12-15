//! Character classes for untrusted text (model output, screen text,
//! transcripts) before it reaches `say` or `open`.

/// Control characters (C0, DEL, C1) and invisible format characters: bidi
/// overrides and isolates, zero-width characters, line and paragraph
/// separators, tag characters. They can make text read differently from
/// what it is, and none of them belongs in speech or an app name. Same set
/// as `vsa-macos-ax`'s text cleaner.
pub fn is_hidden_or_control(c: char) -> bool {
    c.is_control()
        || matches!(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s_m7_controls_and_bidi_overrides_are_hidden() {
        for c in [
            '\u{1b}',
            '\u{7}',
            '\u{7f}',
            '\u{85}',
            '\u{202E}',
            '\u{2066}',
            '\u{200B}',
            '\u{FEFF}',
            '\u{E0041}',
        ] {
            assert!(is_hidden_or_control(c), "{:?}", c);
        }
        for c in ['a', ' ', 'é', 'あ', '-', '/'] {
            assert!(!is_hidden_or_control(c), "{:?}", c);
        }
    }
}
