//! Untrusted text made safe for one line of the panel or a tooltip.

use vsa_types::text::escape_hidden;

/// Longest status line kept (characters, the ellipsis included). The panel
/// truncates what does not fit; the tooltip shows the whole line.
pub const MAX_STATUS_CHARS: usize = 240;

/// `text` as one line of at most `max_chars` characters: runs of
/// whitespace (line breaks and tabs included) become one space, the ends
/// are trimmed, every remaining control or hidden format character is
/// shown as a visible `\u{..}` escape ([`escape_hidden`]), and a cut line
/// ends with `…`.
pub fn one_line(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let escaped = escape_hidden(&collapsed);
    cap(&escaped, max_chars)
}

/// At most `max_chars` characters; a cut string ends with `…`.
pub fn cap(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_collapses_to_one_line() {
        assert_eq!(one_line("  two\n lines\t here ", 40), "two lines here");
        assert_eq!(one_line("", 40), "");
    }

    #[test]
    fn hidden_and_control_characters_stay_visible_as_escapes() {
        assert_eq!(one_line("a\u{202E}b", 40), "a\\u{202e}b");
        assert_eq!(one_line("\u{1b}[2Jhi", 40), "\\u{1b}[2Jhi");
        assert!(
            !one_line("x\u{7}y\u{200B}z", 40)
                .chars()
                .any(char::is_control)
        );
    }

    #[test]
    fn long_text_is_capped_with_an_ellipsis() {
        assert_eq!(one_line("abcdefghij", 5), "abcd…");
        assert_eq!(one_line("日本語のテキスト", 4), "日本語…");
        assert_eq!(one_line("abcde", 5), "abcde");
        assert_eq!(one_line("abc", 0), "");
        let long = "x".repeat(1000);
        assert_eq!(
            one_line(&long, MAX_STATUS_CHARS).chars().count(),
            MAX_STATUS_CHARS
        );
    }
}
