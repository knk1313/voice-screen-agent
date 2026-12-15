//! Asking the user at the terminal: the start-up "yes" of a live run and
//! the y/N confirmation of risky commands ([`TtyConfirmer`]).
//!
//! The agent must never answer its own question. So every prompt:
//! - needs a real terminal on stdin (checked before a live run starts),
//! - discards pending terminal input right before it is printed,
//! - reads through the one shared [`StdinLines`] reader,
//! - holds the input arbiter's prompt guard and rejects the answer when the
//!   agent posted a key while it was open (that key may be in the terminal),
//! - defaults to no on timeout, on end of input and on a stop.
//!
//! In a live drive run the agent's keys go to the frontmost app. If that is
//! the terminal running vsa, they land in the shell; [`focus_check`] tells
//! the start-up and every approved command to wait for another app.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use vsa_safety::{InputArbiter, confirmation_prompt, parse_yes};
use vsa_types::{Assessment, Confirmer, ParsedCommand, StopFlag};

use crate::term::{Printer, StdinLines, shown};

/// How long a confirmation waits for an answer.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the start-up question waits.
pub const START_TIMEOUT: Duration = Duration::from_secs(120);
/// After an approval in drive mode, how long to wait for the user to leave
/// the terminal before the command is dropped.
pub const REFOCUS_WAIT: Duration = Duration::from_secs(10);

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

/// App names for a `TERM_PROGRAM` value, when it is one we know.
pub fn host_terminal_apps(term_program: Option<&str>) -> Option<&'static [&'static str]> {
    Some(match term_program?.trim() {
        "Apple_Terminal" => &["Terminal"],
        "iTerm.app" => &["iTerm2", "iTerm"],
        "vscode" => &[
            "Code",
            "Visual Studio Code",
            "Cursor",
            "VSCodium",
            "Windsurf",
        ],
        "WezTerm" => &["WezTerm"],
        "ghostty" => &["Ghostty"],
        "WarpTerminal" => &["Warp"],
        "Hyper" => &["Hyper"],
        "Tabby" => &["Tabby"],
        _ => return None,
    })
}

/// Whether the agent's keys would land in the terminal that runs vsa.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    /// Another app is in front.
    Clear,
    /// This terminal (by name) is in front.
    Terminal(String),
    /// Cannot tell; the reason is for a warning.
    Unknown(String),
}

/// Compare the frontmost app with the apps `TERM_PROGRAM` names.
pub fn focus_check(host: Option<&[&str]>, frontmost: Option<&str>) -> Focus {
    let Some(front) = frontmost else {
        return Focus::Unknown("the frontmost app is unknown".to_owned());
    };
    let Some(host) = host else {
        return Focus::Unknown(format!(
            "cannot tell whether {} is the terminal that runs vsa ($TERM_PROGRAM is not one I know)",
            shown(front)
        ));
    };
    if host.iter().any(|h| h.eq_ignore_ascii_case(front.trim())) {
        Focus::Terminal(front.to_owned())
    } else {
        Focus::Clear
    }
}

/// [`focus_check`] for this process, now.
pub fn focus_now() -> Focus {
    let term = std::env::var("TERM_PROGRAM").ok();
    let front = vsa_macos::frontmost_app().map(|a| a.name);
    focus_check(host_terminal_apps(term.as_deref()), front.as_deref())
}

/// The terminal confirmer: y/N on the terminal with the safeguards in the
/// module doc.
pub struct TtyConfirmer {
    lines: Arc<StdinLines>,
    arbiter: Arc<InputArbiter>,
    printer: Printer,
    stop: StopFlag,
    /// Live drive: after a yes, wait until this terminal is not in front.
    refocus: bool,
}

impl TtyConfirmer {
    pub fn new(
        lines: Arc<StdinLines>,
        arbiter: Arc<InputArbiter>,
        printer: Printer,
        stop: StopFlag,
        refocus: bool,
    ) -> Self {
        Self {
            lines,
            arbiter,
            printer,
            stop,
            refocus,
        }
    }

    /// Wait (bounded) until the terminal that runs vsa is no longer the
    /// frontmost app. False when it still is, or on a stop.
    async fn wait_for_other_app(&self) -> bool {
        let end = Instant::now() + REFOCUS_WAIT;
        let mut told = false;
        loop {
            match focus_now() {
                Focus::Terminal(name) => {
                    if !told {
                        told = true;
                        self.printer.line(&format!(
                            "approved: switch back to the app to work in within {} s; it will \
                             not run while {} is in front.",
                            REFOCUS_WAIT.as_secs(),
                            shown(&name)
                        ));
                    }
                }
                Focus::Clear | Focus::Unknown(_) => return true,
            }
            if Instant::now() >= end || self.stop.is_stopped() {
                self.printer.line("this terminal stayed in front: not run");
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

#[async_trait]
impl Confirmer for TtyConfirmer {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool {
        if self.stop.is_stopped() {
            return false;
        }
        let guard = self.arbiter.open_prompt();
        let prompt = confirmation_prompt(cmd, assessment);
        let answer = tokio::select! {
            biased;
            () = self.stop.stopped() => None,
            a = self.lines.ask(&self.printer, &prompt, CONFIRM_TIMEOUT) => a,
        };
        let decision = decide(answer.as_deref(), guard.agent_typed());
        drop(guard);
        match decision {
            Decision::Approved => !self.refocus || self.wait_for_other_app().await,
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

    #[test]
    fn start_needs_the_whole_word() {
        assert!(is_yes("yes\n"));
        assert!(is_yes(" YES "));
        for no in ["y", "", "no", "yes please", "yess"] {
            assert!(!is_yes(no), "{no}");
        }
    }

    #[test]
    fn s_c1_answers_while_the_agent_typed_are_no() {
        assert_eq!(decide(Some("y\n"), false), Decision::Approved);
        assert_eq!(decide(Some("yes\n"), false), Decision::Approved);
        assert!(
            matches!(decide(Some("y\n"), true), Decision::Declined(r) if r.contains("agent typed"))
        );
        assert!(matches!(decide(None, false), Decision::Declined(r) if r.contains("no answer")));
        assert!(matches!(decide(Some("\n"), false), Decision::Declined(_)));
        assert!(matches!(decide(Some("n\n"), false), Decision::Declined(_)));
    }

    #[test]
    fn known_terminals_and_focus() {
        let apple = host_terminal_apps(Some("Apple_Terminal"));
        assert_eq!(apple, Some(&["Terminal"][..]));
        assert!(host_terminal_apps(Some("tmux")).is_none());
        assert!(host_terminal_apps(None).is_none());
        assert_eq!(
            focus_check(apple, Some("Terminal")),
            Focus::Terminal("Terminal".into())
        );
        assert_eq!(focus_check(apple, Some("TextEdit")), Focus::Clear);
        assert_eq!(
            focus_check(host_terminal_apps(Some("iTerm.app")), Some("iTerm2")),
            Focus::Terminal("iTerm2".into())
        );
        assert!(matches!(focus_check(apple, None), Focus::Unknown(_)));
        let Focus::Unknown(why) = focus_check(None, Some("Ter\u{1b}minal")) else {
            panic!("unknown host");
        };
        assert!(
            why.contains("TERM_PROGRAM") && !why.contains('\u{1b}'),
            "{why}"
        );
    }

    #[tokio::test]
    async fn a_stopped_run_is_never_confirmed() {
        use vsa_safety::Takeover;
        use vsa_types::{Command, InterruptFlag};
        let stop = StopFlag::new();
        let arbiter = Arc::new(InputArbiter::new(
            stop.clone(),
            InterruptFlag::new(),
            Takeover::Ignore,
        ));
        let c = TtyConfirmer::new(
            Arc::new(StdinLines::spawn()),
            arbiter,
            Printer::new(vsa_types::SessionClock::new()),
            stop.clone(),
            false,
        );
        stop.trigger("test");
        let cmd = ParsedCommand::canonical(Command::Type { text: "x".into() }, 0);
        assert!(!c.confirm(&cmd, &Assessment::confirm("risky")).await);
    }
}
