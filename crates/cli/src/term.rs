//! The terminal: one printer for everything the user reads, a sanitiser for
//! text that comes from models, apps, transcripts and commands, and the one
//! stdin reader that every prompt shares.
//!
//! Untrusted text never reaches the terminal raw: control characters (so
//! every escape sequence) and invisible format characters (bidi overrides,
//! zero-width) are shown as `\u{..}`, the same rule as
//! `vsa_safety::confirmation_prompt`. A model cannot clear the screen, set
//! the title, write the clipboard or restyle a prompt.

use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

use tokio::sync::{Mutex, mpsc};
use vsa_types::SessionClock;

/// Invisible format characters that make shown text read differently from
/// what it is. The set `vsa-safety` uses for its prompt.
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
/// (line breaks included) and every invisible format character becomes a
/// visible `\u{..}` escape.
pub fn shown(text: &str) -> String {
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

/// Prints lines prefixed with session seconds. Every line is sanitised
/// again on the way out, so a value that missed [`shown`] still cannot
/// carry an escape sequence (only the line breaks between lines are ours).
#[derive(Clone, Copy, Debug)]
pub struct Printer {
    clock: SessionClock,
}

impl Printer {
    pub fn new(clock: SessionClock) -> Self {
        Self { clock }
    }

    /// One line (or several, each stamped) on stdout.
    pub fn line(&self, text: &str) {
        let t = self.clock.now();
        let mut out = std::io::stdout().lock();
        for l in text.split('\n') {
            // A closed stdout must not take the agent down.
            let _ = writeln!(out, "{}", stamp(t, &shown(l)));
        }
        let _ = out.flush();
    }

    /// Lines without a stamp (tables), sanitised the same way.
    pub fn block(&self, text: &str) {
        let mut out = std::io::stdout().lock();
        for l in text.split('\n') {
            let _ = writeln!(out, "{}", shown(l));
        }
        let _ = out.flush();
    }

    /// A question without a line break, flushed so it shows at once.
    pub fn prompt(&self, text: &str) {
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "{}", stamp(self.clock.now(), &shown(text)));
        let _ = out.flush();
    }
}

/// `[  1.234] text`
pub fn stamp(t: f64, text: &str) -> String {
    format!("[{t:>7.3}] {text}")
}

/// True when standard input is a terminal (not a pipe or a file).
pub fn stdin_is_terminal() -> bool {
    std::io::stdin().is_terminal()
}

/// `TCIFLUSH`: flush data received but not read.
#[cfg(target_os = "linux")]
const TCIFLUSH: std::ffi::c_int = 0;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const TCIFLUSH: std::ffi::c_int = 1;

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
unsafe extern "C" {
    fn tcflush(fd: std::ffi::c_int, action: std::ffi::c_int) -> std::ffi::c_int;
}

/// Throw away whatever was typed into the terminal and not read yet, so a
/// prompt is only ever answered by what is typed after it appears (a stray
/// `y`, or one the agent typed into this terminal, is gone).
pub fn discard_pending_input() {
    if !stdin_is_terminal() {
        return;
    }
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        // SAFETY: tcflush only reads its two integer arguments; fd 0 is
        // stdin, checked above to be a terminal, and TCIFLUSH is this
        // platform's constant. A failure is reported through the return
        // value, which we ignore (nothing was discarded).
        let _ = unsafe { tcflush(0, TCIFLUSH) };
    }
}

/// The one reader of standard input. A thread reads lines and queues them;
/// every prompt first drops what was queued before it, then waits for the
/// next line. A prompt that timed out leaves no read behind that could eat
/// the answer to the next one.
pub struct StdinLines {
    rx: Mutex<mpsc::UnboundedReceiver<String>>,
}

impl StdinLines {
    /// Start the reader thread. It ends at end of input; the thread is
    /// detached, so a read that is still waiting never delays exit.
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let spawned = std::thread::Builder::new()
            .name("vsa-stdin".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut lock = stdin.lock();
                loop {
                    let mut line = String::new();
                    match lock.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if tx.send(line).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        // Without the thread every prompt times out, which reads as "no".
        drop(spawned);
        Self { rx: Mutex::new(rx) }
    }

    /// Discard pending input, print `prompt`, and return the next line
    /// typed within `timeout` (`None`: no answer, or input closed).
    pub async fn ask(&self, printer: &Printer, prompt: &str, timeout: Duration) -> Option<String> {
        let mut rx = self.rx.lock().await;
        discard_pending_input();
        while rx.try_recv().is_ok() {}
        printer.prompt(prompt);
        let answer = tokio::time::timeout(timeout, rx.recv())
            .await
            .ok()
            .flatten();
        if answer.is_none() {
            // End the prompt's line.
            println!();
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s_m7_control_and_format_characters_are_shown_escaped() {
        assert_eq!(
            shown("a\u{1b}]0;owned\u{7}\u{1b}[2Jb"),
            "a\\u{1b}]0;owned\\u{7}\\u{1b}[2Jb"
        );
        assert_eq!(shown("x\u{9b}31m"), "x\\u{9b}31m");
        assert_eq!(
            shown("Send\u{202e}exe\u{200b}"),
            "Send\\u{202e}exe\\u{200b}"
        );
        assert_eq!(shown("two\nlines\r"), "two\\u{a}lines\\u{d}");
        assert_eq!(shown("café 日本 \"q\" \\n"), "café 日本 \"q\" \\n");
        for s in ["\u{1b}c", "\u{7f}", "\u{85}", "\u{2028}"] {
            assert!(!shown(s).chars().any(|c| c.is_control() || is_format(c)));
        }
    }

    #[test]
    fn stamps() {
        assert_eq!(stamp(1.5, "x"), "[  1.500] x");
    }

    #[test]
    fn tty_helpers_do_not_fail_without_a_terminal() {
        // Under the test runner stdin is usually not a terminal: nothing to
        // flush, and no error.
        let _ = stdin_is_terminal();
        discard_pending_input();
    }
}
