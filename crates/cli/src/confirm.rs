//! Asking the user at the terminal: the start-up "yes" of a live run and
//! the y/N confirmation of risky commands ([`TtyConfirmer`]).
//!
//! The agent must never answer its own question. So every prompt:
//! - needs a real terminal on stdin and stdout (checked before a live run
//!   starts),
//! - discards pending terminal input right before it is printed and again
//!   a moment after (`StdinLines::ask`),
//! - reads through the one shared [`StdinLines`] reader,
//! - holds the input arbiter's prompt guard and rejects the answer when the
//!   agent posted a key while it was open (that key may be in the terminal),
//! - defaults to no on timeout, on end of input and on a stop.
//!
//! In a live drive run the user has to come to the terminal to answer. After
//! a yes the confirmer brings back the app that was in front before the
//! prompt (`vsa_macos::activate_app`) while the prompt guard is still open,
//! so the user's own way back cannot interrupt the approved command. When
//! that app is unknown, was the terminal, or does not come back, the
//! command does not run.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use vsa_macos::AppInfo;
use vsa_safety::{InputArbiter, confirmation_prompt, parse_yes};
use vsa_types::{Assessment, Confirmer, ParsedCommand};

use crate::focus::{HostTerminal, return_target};
use crate::term::{Printer, StdinLines, shown};

/// How long a confirmation waits for an answer.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the start-up question waits.
pub const START_TIMEOUT: Duration = Duration::from_secs(120);
/// How long bringing the previous app back may take
/// (`vsa_macos::activate_app` gives up after about 3 s).
const ACTIVATE_WAIT: Duration = Duration::from_millis(3500);
/// How long an app that came back to the front gets before the approved
/// command runs, so its key window is ready for typed text.
const SETTLE_AFTER_RETURN: Duration = Duration::from_millis(150);

/// The start-up answer: only the whole word "yes".
pub fn is_yes(answer: &str) -> bool {
    answer.trim().eq_ignore_ascii_case("yes")
}

/// What a confirmation answer means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Approved,
    /// Not approved, with the reason to show.
    Declined(&'static str),
}

/// The rule for one confirmation: no answer is no, an answer while the
/// agent typed is no, otherwise `parse_yes`.
pub fn decide(answer: Option<&str>, agent_typed: bool) -> Decision {
    match answer {
        None => Decision::Declined("no answer: not run"),
        Some(_) if agent_typed => {
            Decision::Declined("the agent typed while asking: answer ignored, not run")
        }
        Some(a) if parse_yes(a) => Decision::Approved,
        Some(_) => Decision::Declined("not run"),
    }
}

/// Live drive: what the confirmer needs to bring the app back after a yes.
#[derive(Clone, Debug)]
pub struct Return {
    pub host: HostTerminal,
}

/// The terminal confirmer: y/N on the terminal with the safeguards in the
/// module doc.
pub struct TtyConfirmer {
    lines: Arc<StdinLines>,
    /// Also says which stop flag is the running task's.
    arbiter: Arc<InputArbiter>,
    printer: Printer,
    /// Live drive: return to the previous app after a yes.
    refocus: Option<Return>,
}

impl TtyConfirmer {
    pub fn new(
        lines: Arc<StdinLines>,
        arbiter: Arc<InputArbiter>,
        printer: Printer,
        refocus: Option<Return>,
    ) -> Self {
        Self {
            lines,
            arbiter,
            printer,
            refocus,
        }
    }

    /// Bring `before` back to the front. False (and a line saying why)
    /// when it cannot be the target or does not come back in time.
    async fn return_to(&self, before: Option<AppInfo>, host: &HostTerminal) -> bool {
        let app = match return_target(before, host) {
            Ok(app) => app,
            Err(why) => {
                self.printer
                    .line(&format!("(approved, but {why}: not run)"));
                return false;
            }
        };
        let pid = app.pid;
        let activate = tokio::task::spawn_blocking(move || vsa_macos::activate_app(pid));
        let stop = self.arbiter.stop_flag();
        let back = tokio::select! {
            biased;
            () = stop.stopped() => false,
            r = tokio::time::timeout(ACTIVATE_WAIT, activate) => matches!(r, Ok(Ok(true))),
        };
        if !back {
            self.printer.line(&format!(
                "(could not return to {}: not run)",
                shown(&app.name)
            ));
            return false;
        }
        tokio::time::sleep(SETTLE_AFTER_RETURN).await;
        true
    }
}

#[async_trait]
impl Confirmer for TtyConfirmer {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool {
        let stop = self.arbiter.stop_flag();
        if stop.is_stopped() {
            return false;
        }
        // The app the user works in, before they come here to answer.
        let before = match &self.refocus {
            Some(_) => vsa_macos::frontmost_app(),
            None => None,
        };
        let guard = self.arbiter.open_prompt();
        let prompt = confirmation_prompt(cmd, assessment);
        let answer = tokio::select! {
            biased;
            () = stop.stopped() => None,
            a = self.lines.ask(&self.printer, &prompt, CONFIRM_TIMEOUT) => a,
        };
        match decide(answer.as_deref(), guard.agent_typed()) {
            Decision::Approved => match &self.refocus {
                None => true,
                // The guard stays open until the app is back: switching
                // back is not the user taking over.
                Some(r) => {
                    let back = self.return_to(before, &r.host).await;
                    drop(guard);
                    back
                }
            },
            Decision::Declined(why) => {
                self.printer.line(&format!("({why})"));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::StopFlag;

    #[test]
    fn start_needs_the_whole_word() {
        assert!(is_yes("yes\n"));
        assert!(is_yes(" YES "));
        for no in ["y", "", "no", "yes please", "yess"] {
            assert!(!is_yes(no), "{no}");
        }
    }

    #[test]
    fn answers_while_the_agent_typed_are_no() {
        assert_eq!(decide(Some("y\n"), false), Decision::Approved);
        assert_eq!(decide(Some("yes\n"), false), Decision::Approved);
        assert!(
            matches!(decide(Some("y\n"), true), Decision::Declined(r) if r.contains("agent typed"))
        );
        assert!(matches!(decide(None, false), Decision::Declined(r) if r.contains("no answer")));
        assert!(matches!(decide(Some("\n"), false), Decision::Declined(_)));
        assert!(matches!(decide(Some("n\n"), false), Decision::Declined(_)));
    }

    fn confirmer(
        stop: &StopFlag,
        refocus: Option<Return>,
    ) -> (tokio::sync::mpsc::Sender<String>, TtyConfirmer) {
        use vsa_safety::Takeover;
        use vsa_types::InterruptFlag;
        let arbiter = Arc::new(InputArbiter::new(
            stop.clone(),
            InterruptFlag::new(),
            Takeover::Ignore,
        ));
        let (tx, lines) = StdinLines::from_channel();
        let c = TtyConfirmer::new(
            Arc::new(lines),
            arbiter,
            Printer::new(vsa_types::SessionClock::new()),
            refocus,
        );
        (tx, c)
    }

    fn typed() -> ParsedCommand {
        use vsa_types::Command;
        ParsedCommand::canonical(Command::Type { text: "x".into() }, 0)
    }

    #[tokio::test]
    async fn a_stopped_run_is_never_confirmed() {
        let stop = StopFlag::new();
        let (_tx, c) = confirmer(&stop, None);
        stop.trigger("test");
        assert!(!c.confirm(&typed(), &Assessment::confirm("risky")).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_yes_runs_in_background_mode() {
        let stop = StopFlag::new();
        let (tx, c) = confirmer(&stop, None);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _ = tx.send("y\n".to_owned()).await;
        });
        assert!(c.confirm(&typed(), &Assessment::confirm("risky")).await);
    }

    #[tokio::test(start_paused = true)]
    async fn in_drive_mode_a_yes_without_an_app_to_return_to_does_not_run() {
        // Off macOS the frontmost app is unknown: cannot tell is "no".
        if cfg!(target_os = "macos") {
            return;
        }
        let stop = StopFlag::new();
        let refocus = Return {
            host: HostTerminal::default(),
        };
        let (tx, c) = confirmer(&stop, Some(refocus));
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _ = tx.send("y\n".to_owned()).await;
        });
        assert!(!c.confirm(&typed(), &Assessment::confirm("risky")).await);
    }
}
