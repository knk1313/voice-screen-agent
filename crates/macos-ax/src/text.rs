//! Cleaning untrusted text from accessibility attributes.

/// Longest text kept from one attribute, in characters.
pub(crate) const MAX_TEXT: usize = 200;

/// Invisible format characters that can hide or reorder text (zero-width
/// spaces, bidi overrides, tag characters...). Treated like control
/// characters: replaced by a space.
fn is_format(c: char) -> bool {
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

fn is_printable(c: char) -> bool {
    !c.is_control() && !is_format(c)
}

/// One line of printable text: non-printable characters become spaces,
/// runs of whitespace collapse to one space, the ends are trimmed, and the
/// result is capped at [`MAX_TEXT`] characters. `None` when nothing is left.
pub(crate) fn clean_text(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut count = 0usize;
    let mapped = raw
        .chars()
        .map(|c| if is_printable(c) { c } else { ' ' })
        .collect::<String>();
    for word in mapped.split_whitespace() {
        let sep = usize::from(!out.is_empty());
        if count + sep >= MAX_TEXT {
            break;
        }
        if sep == 1 {
            out.push(' ');
            count += 1;
        }
        for c in word.chars() {
            if count >= MAX_TEXT {
                break;
            }
            out.push(c);
            count += 1;
        }
    }
    let trimmed = out.trim_end();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// [`clean_text`] over an optional value.
pub(crate) fn clean_opt(raw: Option<String>) -> Option<String> {
    raw.as_deref().and_then(clean_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_to_one_printable_line() {
        let cases: &[(&str, Option<&str>)] = &[
            ("Search", Some("Search")),
            ("  two\nlines\r\n here ", Some("two lines here")),
            ("tab\there", Some("tab here")),
            ("bell\u{7}char", Some("bell char")),
            ("zero\u{200B}width", Some("zero width")),
            ("rtl\u{202E}override", Some("rtl override")),
            ("nbsp\u{A0}space", Some("nbsp space")),
            ("ideographic\u{3000}space", Some("ideographic space")),
            ("日本語 テキスト", Some("日本語 テキスト")),
            ("", None),
            ("   \n\t ", None),
            ("\u{200B}\u{FEFF}", None),
        ];
        for (raw, want) in cases {
            assert_eq!(clean_text(raw).as_deref(), *want, "input {raw:?}");
        }
    }

    #[test]
    fn caps_at_200_characters() {
        let long = "é".repeat(500);
        let got = clean_text(&long).unwrap_or_default();
        assert_eq!(got.chars().count(), MAX_TEXT);

        let words = "ab ".repeat(150);
        let got = clean_text(&words).unwrap_or_default();
        assert!(got.chars().count() <= MAX_TEXT);
        assert!(!got.ends_with(' '));
    }

    #[test]
    fn optional_wrapper() {
        assert_eq!(clean_opt(None), None);
        assert_eq!(clean_opt(Some(" x ".into())).as_deref(), Some("x"));
    }
}
