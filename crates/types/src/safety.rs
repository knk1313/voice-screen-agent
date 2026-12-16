//! Safety verdicts and the gate contract.
//!
//! Every command passes the gate before it runs. Assessment (rules plus a
//! risk score) has no side effects and may run concurrently for several
//! streamed commands; finalising (asking the user) happens in command order.

use async_trait::async_trait;

use crate::command::ParsedCommand;
use crate::event::HeldState;
use crate::frame::SharedFrame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Needs the user's yes before it may run.
    Confirm,
    Deny,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Confirm => "confirm",
            Self::Deny => "deny",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Assessment {
    pub verdict: Verdict,
    pub reason: String,
    /// Normalised 0..=1 when a risk score was taken.
    pub risk: Option<f64>,
    pub decision_ms: Option<f64>,
    pub backend: String,
    /// True when nobody judged the command: it needed a risk score and no
    /// decider answered, or only one that cannot see the screen did. With
    /// confirmations turned off such a `Confirm` becomes `Deny`, never
    /// `Allow`.
    pub unjudged: bool,
    /// True when the gate asked the user about this command (the confirmer
    /// was called), whatever the answer. The screen may have changed while
    /// the question was open.
    pub asked: bool,
    /// `Autonomy::Auto` only: a fixed rule (no decider) would have asked
    /// about this command. It is allowed, and the brain pauses before it
    /// runs (`BrainConfig::auto_pause`) so the user can stop it.
    pub pause: bool,
}

impl Assessment {
    pub fn allow() -> Self {
        Self {
            verdict: Verdict::Allow,
            reason: String::new(),
            risk: None,
            decision_ms: None,
            backend: String::new(),
            unjudged: false,
            asked: false,
            pause: false,
        }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            verdict: Verdict::Deny,
            reason: reason.into(),
            ..Self::allow()
        }
    }

    pub fn confirm(reason: impl Into<String>) -> Self {
        Self {
            verdict: Verdict::Confirm,
            reason: reason.into(),
            ..Self::allow()
        }
    }

    /// `Confirm` because nobody could judge the command (see
    /// [`Assessment::unjudged`]).
    pub fn unjudged(reason: impl Into<String>) -> Self {
        Self {
            unjudged: true,
            ..Self::confirm(reason)
        }
    }
}

/// An app that input may reach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppRef {
    pub pid: i32,
    /// Display name, for messages only: never compare identities by it.
    pub name: String,
    /// The bundle identifier (`com.apple.Terminal`), when the app has one.
    pub bundle_id: Option<String>,
}

/// What is true at the moment a command would run, for the rules that
/// depend on it.
#[derive(Clone, Copy, Debug)]
pub struct Situation<'a> {
    /// What the agent holds right now (keys and button a rule may combine
    /// with this command).
    pub held: &'a HeldState,
    /// The app the input would reach: the frontmost app in Drive, the target
    /// app in Background. `None` when unknown (and in a dry run with no
    /// target).
    pub receiver: Option<&'a AppRef>,
}

impl<'a> Situation<'a> {
    /// Holding `held`, receiver unknown.
    pub fn held(held: &'a HeldState) -> Self {
        Self {
            held,
            receiver: None,
        }
    }
}

#[async_trait]
pub trait SafetyGate: Send + Sync {
    /// Rules plus risk score. No user interaction, no state change.
    /// `context` is short free text (task, recent commands) for the risk
    /// question.
    async fn assess(
        &self,
        cmd: &ParsedCommand,
        frame: Option<SharedFrame>,
        context: &str,
    ) -> Assessment;

    /// Turn an assessment into the final verdict, asking the user when it
    /// says `Confirm`. Called in command order, just before the command
    /// would run, so `now` is the situation at that moment: what the agent
    /// holds and which app would receive the input. Rules that depend on it
    /// (held keys, the terminal that runs the agent) apply here.
    ///
    /// The result is `Allow` or `Deny` when the gate can ask. A result of
    /// `Confirm` means "could not ask": when not live the caller reports
    /// "would ask"; when live the caller must not execute the command.
    async fn finalize(
        &self,
        cmd: &ParsedCommand,
        assessment: Assessment,
        now: &Situation<'_>,
    ) -> Assessment;
}

/// Asks the user whether a command may run. No answer means no.
#[async_trait]
pub trait Confirmer: Send + Sync {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructors_set_unjudged_only_for_unjudged() {
        assert!(!Assessment::allow().unjudged);
        assert!(!Assessment::deny("x").unjudged);
        assert!(!Assessment::confirm("x").unjudged);
        let u = Assessment::unjudged("risk model unavailable");
        assert_eq!((u.verdict, u.unjudged), (Verdict::Confirm, true));
        assert_eq!(u.reason, "risk model unavailable");
    }

    #[test]
    fn situation_from_held_has_no_receiver() {
        let held = HeldState::default();
        let s = Situation::held(&held);
        assert!(s.receiver.is_none() && s.held.is_empty());
    }
}
