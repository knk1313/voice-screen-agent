//! Pure helpers for asking the user: the prompt line and the answer rule.
//!
//! The terminal confirmer itself lives in the CLI (it owns the terminal);
//! these are shared so every prompt looks the same and cannot be forged.

use vsa_types::text::escape_hidden;
use vsa_types::{Assessment, ParsedCommand};

/// The one-line confirmation prompt, without a line break:
/// `[confirm] <line> (<reason>). Run it? [y/N] `. The canonical line and the
/// reason (which may quote app text, such as an element's name) are passed
/// through [`escape_hidden`], so model or app text cannot write terminal control
/// sequences or fake a second line.
pub fn confirmation_prompt(cmd: &ParsedCommand, assessment: &Assessment) -> String {
    let line = escape_hidden(&cmd.line);
    if assessment.reason.is_empty() {
        format!("[confirm] {line}. Run it? [y/N] ")
    } else {
        let reason = escape_hidden(&assessment.reason);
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
    fn prompt_cannot_carry_terminal_control_sequences() {
        let cmd = typed("type \"a\u{1b}]0;owned\u{7}\u{1b}[2Jb\u{9b}31m\"");
        let reason = "target: button \"Send\u{202e}gnp.exe\u{200b}\"\n[confirm] fake";
        let p = confirmation_prompt(&cmd, &Assessment::confirm(reason));
        assert!(
            !p.chars().any(vsa_types::text::is_hidden_or_control),
            "{p:?}"
        );
        assert_eq!(
            p,
            "[confirm] type \"a\\u{1b}]0;owned\\u{7}\\u{1b}[2Jb\\u{9b}31m\" \
             (target: button \"Send\\u{202e}gnp.exe\\u{200b}\"\\u{a}[confirm] fake). \
             Run it? [y/N] "
        );
    }

    #[test]
    fn prompt_text_keeps_ordinary_text() {
        assert_eq!(escape_hidden("café 日本 \"q\" \\n"), "café 日本 \"q\" \\n");
        assert_eq!(escape_hidden("ok\u{3}"), "ok\\u{3}");
    }
}
