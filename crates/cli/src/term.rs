//! The terminal: one printer for everything the user reads, the shared
//! sanitiser for text that comes from models, apps, transcripts and
//! commands, and the one stdin reader that every prompt shares.
//!
//! Untrusted text never reaches the terminal raw: control characters (so
//! every escape sequence) and invisible format characters (bidi overrides,
//! zero-width) are shown as `\u{..}` by `vsa_types::text::escape_hidden`,
//! the one sanitiser of the workspace. A model cannot clear the screen, set
//! the title, write the clipboard or restyle a prompt.
//!
//! Nothing here panics when the terminal is gone (SIGHUP) or stdout is a
//! closed pipe: every write ignores its error ([`outln!`], [`errln!`]).

use std::io::{BufRead, IsTerminal, Write};
use std::time::Duration;

use tokio::sync::{Mutex, mpsc};
use vsa_types::SessionClock;
use vsa_types::text::escape_hidden;

/// Like `println!`, but a closed stdout is ignored instead of a panic.
macro_rules! outln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($arg)*);
    }};
}

/// Like `eprintln!`, but a closed stderr is ignored instead of a panic.
macro_rules! errln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

pub(crate) use {errln, outln};

/// How long a prompt waits after it is printed before it accepts a line:
/// whatever reaches the terminal in that time (keys posted just before the
/// prompt, still on their way) is thrown away. No person answers faster.
pub const ASK_SETTLE: Duration = Duration::from_millis(300);
/// Lines queued while no prompt is open; more are dropped.
const QUEUED_LINES: usize = 4;

/// Untrusted text made safe for one terminal line: every control character
/// (line breaks included) and every invisible format character becomes a
/// visible `\u{..}` escape.
pub fn shown(text: &str) -> String {
    escape_hidden(text)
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

/// True when standard output is a terminal.
pub fn stdout_is_terminal() -> bool {
    std::io::stdout().is_terminal()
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
    rx: Mutex<mpsc::Receiver<String>>,
}

impl StdinLines {
    /// Start the reader thread. It ends at end of input; the thread is
    /// detached, so a read that is still waiting never delays exit.
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel(QUEUED_LINES);
        let spawned = std::thread::Builder::new()
            .name("vsa-stdin".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut lock = stdin.lock();
                loop {
                    let mut line = String::new();
                    match lock.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        // Lines typed while no prompt is open are not kept
                        // beyond a few: every prompt drops them anyway.
                        Ok(_) => match tx.try_send(line) {
                            Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                            Err(mpsc::error::TrySendError::Closed(_)) => break,
                        },
                    }
                }
            });
        // Without the thread every prompt times out, which reads as "no".
        drop(spawned);
        Self { rx: Mutex::new(rx) }
    }

    /// A reader fed by the returned sender instead of stdin (tests).
    #[cfg(test)]
    pub fn from_channel() -> (mpsc::Sender<String>, Self) {
        let (tx, rx) = mpsc::channel(QUEUED_LINES);
        (tx, Self { rx: Mutex::new(rx) })
    }

    /// Discard pending input, print `prompt`, wait [`ASK_SETTLE`], discard
    /// again, and return the next line typed within `timeout` (`None`: no
    /// answer, or input closed).
    pub async fn ask(&self, printer: &Printer, prompt: &str, timeout: Duration) -> Option<String> {
        let mut rx = self.rx.lock().await;
        drain(&mut rx);
        printer.prompt(prompt);
        // Keys posted just before the prompt reach the tty some
        // milliseconds later: they must not count as the answer.
        tokio::time::sleep(ASK_SETTLE).await;
        drain(&mut rx);
        let answer = tokio::time::timeout(timeout, rx.recv())
            .await
            .ok()
            .flatten();
        if answer.is_none() {
            // End the prompt's line.
            printer.block("");
        }
        answer
    }
}

/// Throw away unread terminal input and every queued line.
fn drain(rx: &mut mpsc::Receiver<String>) {
    discard_pending_input();
    while rx.try_recv().is_ok() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_format_characters_are_shown_escaped() {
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
            assert!(!shown(s).chars().any(vsa_types::text::is_hidden_or_control));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_prompt_ignores_lines_that_arrive_before_or_just_after_it() {
        let (tx, lines) = StdinLines::from_channel();
        let printer = Printer::new(SessionClock::new());
        let _ = tx.send("y\n".to_owned()).await;
        let late = tx.clone();
        tokio::spawn(async move {
            // Still on its way when the prompt is printed.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = late.send("y\n".to_owned()).await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            let _ = late.send("n\n".to_owned()).await;
        });
        let answer = lines.ask(&printer, "ok? ", Duration::from_secs(5)).await;
        assert_eq!(answer.as_deref(), Some("n\n"));
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_is_none_after_the_timeout() {
        let (_tx, lines) = StdinLines::from_channel();
        let printer = Printer::new(SessionClock::new());
        assert_eq!(
            lines.ask(&printer, "? ", Duration::from_secs(1)).await,
            None
        );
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
