//! Safety verdicts and the gate contract.
//!
//! Every command passes the gate before it runs. Assessment (rules plus a
//! risk score) has no side effects and may run concurrently for several
//! streamed commands; finalising (asking the user) happens in command order.

use async_trait::async_trait;

use crate::command::ParsedCommand;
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
}

impl Assessment {
    pub fn allow() -> Self {
        Self {
            verdict: Verdict::Allow,
            reason: String::new(),
            risk: None,
            decision_ms: None,
            backend: String::new(),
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
    /// says `Confirm`. Called in command order. The result is `Allow` or
    /// `Deny` when the gate can ask; a gate that cannot ask (dry-run)
    /// returns `Confirm` unchanged and the caller reports "would ask".
    async fn finalize(&self, cmd: &ParsedCommand, assessment: Assessment) -> Assessment;
}

/// Asks the user whether a command may run. No answer means no.
#[async_trait]
pub trait Confirmer: Send + Sync {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool;
}
