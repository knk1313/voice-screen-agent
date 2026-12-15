//! The executor contract: run one validated command, report what happened.

use async_trait::async_trait;

use crate::command::ParsedCommand;
use crate::event::{HeldState, OsEvent};
use crate::frame::Frame;

/// How a command took effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// Planned and recorded only; nothing was posted.
    DryRun,
    /// Events on the system stream (real pointer and keyboard).
    HidEvents,
    /// Events delivered to one process.
    PidEvents,
    /// Accessibility: pressed a control.
    AxPress,
    /// Accessibility: moved keyboard focus.
    AxFocus,
    /// Accessibility: inserted text into a field.
    AxInsert,
    /// A helper process (`open`).
    Subprocess,
    /// Shown on the overlay (guide mode).
    Overlay,
    /// Nothing to do on the OS (say, note, done...).
    Noop,
}

impl Via {
    pub fn name(self) -> &'static str {
        match self {
            Self::DryRun => "dry-run",
            Self::HidEvents => "hid-events",
            Self::PidEvents => "pid-events",
            Self::AxPress => "ax-press",
            Self::AxFocus => "ax-focus",
            Self::AxInsert => "ax-insert",
            Self::Subprocess => "subprocess",
            Self::Overlay => "overlay",
            Self::Noop => "noop",
        }
    }
}

/// Why a command did not run (or did not finish). The `Display` text is
/// what the planner model gets back as feedback, so it is short and names
/// what to do differently.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ExecError {
    /// The kill switch was triggered before or while the command ran.
    #[error("stopped")]
    Stopped,
    /// The user took over (or the plan went stale) while the command ran.
    #[error("interrupted")]
    Interrupted,
    /// The element or app the command acted on is no longer what the frame
    /// showed; the detail says what changed.
    #[error("stale_target: {0}")]
    StaleTarget(String),
    /// `#N` is not in this turn's element table.
    #[error("unknown element #{0}")]
    UnknownElement(u32),
    /// An element command arrived but no table was read this turn.
    #[error("no element table this turn")]
    NoElementTable,
    #[error("element is disabled")]
    ElementDisabled,
    /// A pointer command needs a frame to map its coordinates.
    #[error("no frame to map coordinates")]
    NoMapping,
    /// This executor does not run this family of commands; the payload
    /// names it ("guide", "element").
    #[error("{0} commands need another executor")]
    WrongSink(&'static str),
    /// The platform cannot do this here (e.g. not macOS).
    #[error("unsupported on this system")]
    Unsupported,
    /// Anything else, with a short reason.
    #[error("{0}")]
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct ExecOutcome {
    /// The OS events the command maps to (planned when not live, posted live).
    pub events: Vec<OsEvent>,
    /// Session time the last event was posted (or planned, when not live).
    pub posted_t: Option<f64>,
    /// True when something really reached the OS.
    pub injected: bool,
    pub via: Via,
    /// `None` means the command ran.
    pub error: Option<ExecError>,
}

impl ExecOutcome {
    /// Nothing to do on the OS (say, note, done...): `Via::Noop`, no events.
    pub fn noop(posted_t: Option<f64>) -> Self {
        Self {
            events: Vec::new(),
            posted_t,
            injected: false,
            via: Via::Noop,
            error: None,
        }
    }

    /// The command did not run.
    pub fn failed(error: ExecError) -> Self {
        Self {
            error: Some(error),
            ..Self::noop(None)
        }
    }

    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

/// Runs commands in order. One implementation per mode family: the event
/// executor in `vsa-act` (drive) and the background executor in
/// `vsa-macos-ax`. Both take a `live` switch: when it is off they plan and
/// report (`Via::DryRun`) but post nothing. The planner loop only ever sees
/// this trait.
#[async_trait]
pub trait CommandSink: Send {
    /// Run one command. `frame` is the screenshot the command's coordinates
    /// refer to. Never panics on a bad command: report it in `error`.
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome;
    /// Keys and button currently held by the agent.
    fn held(&self) -> HeldState;
    /// Release everything held. Called however a run ends.
    fn release_all(&mut self) -> Vec<OsEvent>;
}

/// Opens or brings forward an app (or opens a folder) by the name a person
/// would say. `activate: false` must not take focus from the frontmost app.
pub trait AppOpener: Send + Sync {
    /// `Ok(())` when the name resolved and the open was requested.
    /// `check_only` resolves the name without opening anything (not live).
    fn open(&self, name: &str, activate: bool, check_only: bool) -> Result<(), String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_error_display_is_the_model_feedback() {
        for (e, want) in [
            (ExecError::Stopped, "stopped"),
            (
                ExecError::StaleTarget("window closed".into()),
                "stale_target: window closed",
            ),
            (ExecError::UnknownElement(12), "unknown element #12"),
            (ExecError::NoElementTable, "no element table this turn"),
            (ExecError::ElementDisabled, "element is disabled"),
            (ExecError::NoMapping, "no frame to map coordinates"),
            (
                ExecError::WrongSink("guide"),
                "guide commands need another executor",
            ),
            (ExecError::Unsupported, "unsupported on this system"),
            (ExecError::Failed("boom".into()), "boom"),
        ] {
            assert_eq!(e.to_string(), want);
        }
    }

    #[test]
    fn noop_and_failed_outcomes() {
        let n = ExecOutcome::noop(Some(1.5));
        assert!(n.ok());
        assert_eq!(
            (n.via, n.posted_t, n.injected),
            (Via::Noop, Some(1.5), false)
        );
        assert!(n.events.is_empty());
        let f = ExecOutcome::failed(ExecError::Stopped);
        assert!(!f.ok());
        assert_eq!(f.error, Some(ExecError::Stopped));
        assert_eq!((f.via, f.posted_t), (Via::Noop, None));
    }
}
