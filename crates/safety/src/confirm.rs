//! Pure helpers for asking the user: the prompt line and the answer rule.
//!
//! The terminal confirmer itself lives in the CLI (it owns the terminal);
//! these are shared so every prompt looks the same and cannot be forged.

use std::fmt::Write as _;

use vsa_types::{Assessment, ParsedCommand};

/// Invisible format characters (bidi overrides, zero-width, tags) that can
/// make shown text read differently from what it is. Same set as the
/// accessibility text cleaner.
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

/// Untrusted text made safe for one terminal line: every control character
/// (C0, DEL, C1, so also ESC and CSI) and every invisible format character
/// is shown as a visible `\u{..}` escape. No escape sequence survives, and
/// the user still sees that the text contained one.
pub(crate) fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() || is_format(c) {
            // Writing to a String cannot fail.
            let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// The one-line confirmation prompt, without a line break:
/// `[confirm] <line> (<reason>). Run it? [y/N] `. The canonical line and the
/// reason (which may quote app text, such as an element's name) are passed
/// through [`sanitize`], so model or app text cannot write terminal control
/// sequences or fake a second line.
pub fn confirmation_prompt(cmd: &ParsedCommand, assessment: &Assessment) -> String {
    let line = sanitize(&cmd.line);
    if assessment.reason.is_empty() {
        format!("[confirm] {line}. Run it? [y/N] ")
    } else {
        let reason = sanitize(&assessment.reason);
        format!("[confirm] {line} ({reason}). Run it? [y/N] ")
    }
}

/// True only for "y" or "yes" (any case, surrounding whitespace ignored).
/// Anything else, including an empty line, is no.
pub fn parse_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::Command;

    fn typed(line: &str) -> ParsedCommand {
        ParsedCommand {
            command: Command::Type { text: "x".into() },
            line: line.into(),
            source: None,
            index: 0,
        }
    }

    #[test]
    fn yes_answers_approve() {
        for a in ["y\n", "Y\n", "yes\n", "YES\n", " yes \r\n", "y"] {
            assert!(parse_yes(a), "{a:?}");
        }
    }

    #[test]
    fn everything_else_declines() {
        for a in [
            "n\n",
            "no\n",
            "\n",
            "yep\n",
            "ye\n",
            "yes please\n",
            "ok\n",
            "",
            "\u{1b}[Ay\n",
            "y\u{0}",
        ] {
            assert!(!parse_yes(a), "{a:?}");
        }
    }

    #[test]
    fn prompt_shows_line_and_reason_on_one_line() {
        let cmd = typed("type \"ab\"");
        assert_eq!(
            confirmation_prompt(&cmd, &Assessment::confirm("risk 0.75 >= 0.6")),
            "[confirm] type \"ab\" (risk 0.75 >= 0.6). Run it? [y/N] "
        );
        assert_eq!(
            confirmation_prompt(&cmd, &Assessment::allow()),
            "[confirm] type \"ab\". Run it? [y/N] "
        );
    }

    #[test]
    fn s_c1_prompt_cannot_carry_terminal_control_sequences() {
        let cmd = typed("type \"a\u{1b}]0;owned\u{7}\u{1b}[2Jb\u{9b}31m\"");
        let reason = "target: button \"Send\u{202e}gnp.exe\u{200b}\"\n[confirm] fake";
        let p = confirmation_prompt(&cmd, &Assessment::confirm(reason));
        assert!(!p.chars().any(|c| c.is_control() || is_format(c)), "{p:?}");
        assert_eq!(
            p,
            "[confirm] type \"a\\u{1b}]0;owned\\u{7}\\u{1b}[2Jb\\u{9b}31m\" \
             (target: button \"Send\\u{202e}gnp.exe\\u{200b}\"\\u{a}[confirm] fake). \
             Run it? [y/N] "
        );
    }

    #[test]
    fn sanitize_keeps_ordinary_text() {
        assert_eq!(sanitize("café 日本 \"q\" \\n"), "café 日本 \"q\" \\n");
        assert_eq!(sanitize("ok\u{3}"), "ok\\u{3}");
    }
}
