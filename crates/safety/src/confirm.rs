//! Asking the user in the terminal.

use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use vsa_types::{Assessment, Confirmer, ParsedCommand};

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

/// Asks `y/N` on the terminal and waits up to 60 seconds. Anything but "y" or
/// "yes", a closed stdin, an I/O error or a timeout counts as no.
#[derive(Clone, Copy, Debug, Default)]
pub struct TerminalConfirmer;

impl TerminalConfirmer {
    pub fn new() -> Self {
        Self
    }
}

fn prompt_text(cmd: &ParsedCommand, assessment: &Assessment) -> String {
    // Only the canonical line the user could see in the terminal anyway.
    let line: String = cmd.line.chars().filter(|c| !c.is_control()).collect();
    if assessment.reason.is_empty() {
        format!("\n[confirm] {line}. Run it? [y/N] ")
    } else {
        format!("\n[confirm] {line} ({}). Run it? [y/N] ", assessment.reason)
    }
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Print `prompt` to `out`, read one line from `input`, give up after
/// `timeout`. Split from the trait impl so it can be tested with in-memory
/// streams.
async fn ask<R, W>(input: &mut R, out: &mut W, prompt: &str, timeout: Duration) -> bool
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let exchange = async {
        out.write_all(prompt.as_bytes()).await.ok()?;
        out.flush().await.ok()?;
        let mut line = String::new();
        let n = input.read_line(&mut line).await.ok()?;
        (n > 0).then_some(line)
    };
    match tokio::time::timeout(timeout, exchange).await {
        Ok(Some(line)) => is_yes(&line),
        _ => false,
    }
}

#[async_trait]
impl Confirmer for TerminalConfirmer {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool {
        let prompt = prompt_text(cmd, assessment);
        let mut stdin = BufReader::new(tokio::io::stdin());
        let mut stderr = tokio::io::stderr();
        ask(&mut stdin, &mut stderr, &prompt, ANSWER_TIMEOUT).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::Command;

    async fn answer(input: &[u8]) -> bool {
        let mut reader = BufReader::new(input);
        let mut out = Vec::new();
        ask(&mut reader, &mut out, "p? ", Duration::from_secs(1)).await
    }

    #[tokio::test]
    async fn yes_answers_approve() {
        for a in ["y\n", "Y\n", "yes\n", "YES\n", " yes \r\n", "y"] {
            assert!(answer(a.as_bytes()).await, "{a:?}");
        }
    }

    #[tokio::test]
    async fn everything_else_declines() {
        for a in [
            "n\n",
            "no\n",
            "\n",
            "yep\n",
            "ye\n",
            "yes please\n",
            "ok\n",
            "",
        ] {
            assert!(!answer(a.as_bytes()).await, "{a:?}");
        }
    }

    #[tokio::test]
    async fn prompt_is_written_before_reading() {
        let mut reader = BufReader::new(&b"n\n"[..]);
        let mut out = Vec::new();
        ask(&mut reader, &mut out, "hello? ", Duration::from_secs(1)).await;
        assert_eq!(out, b"hello? ");
    }

    #[tokio::test(start_paused = true)]
    async fn silence_times_out_as_no() {
        let (_keep_open, theirs) = tokio::io::duplex(64);
        let mut reader = BufReader::new(theirs);
        let mut out = Vec::new();
        let ok = ask(&mut reader, &mut out, "p? ", Duration::from_secs(60)).await;
        assert!(!ok);
    }

    #[test]
    fn prompt_shows_line_and_reason_without_control_chars() {
        let cmd = ParsedCommand {
            command: Command::Type { text: "x".into() },
            line: "type \"a\u{1b}b\"".into(),
            source: None,
            index: 0,
        };
        let p = prompt_text(&cmd, &Assessment::confirm("risk 0.75 >= 0.6"));
        assert_eq!(
            p,
            "\n[confirm] type \"ab\" (risk 0.75 >= 0.6). Run it? [y/N] "
        );
        let p = prompt_text(&cmd, &Assessment::allow());
        assert_eq!(p, "\n[confirm] type \"ab\". Run it? [y/N] ");
    }
}
