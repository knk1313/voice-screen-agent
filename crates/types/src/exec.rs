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

#[derive(Clone, Debug)]
pub struct ExecOutcome {
    /// The OS events the command maps to (planned in dry-run, posted live).
    pub events: Vec<OsEvent>,
    /// Session time the last event was posted (or planned, in dry-run).
    pub posted_t: Option<f64>,
    /// True when something really reached the OS.
    pub injected: bool,
    pub via: Via,
    /// Short machine-readable reason, e.g. "stale_target", "no_target_app",
    /// "stopped". `None` means the command ran.
    pub error: Option<String>,
}

impl ExecOutcome {
    pub fn failed(reason: impl Into<String>) -> Self {
        Self {
            events: Vec::new(),
            posted_t: None,
            injected: false,
            via: Via::Noop,
            error: Some(reason.into()),
        }
    }

    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

/// Runs commands in order. One implementation per mode family: the event
/// executor in `vsa-act` (dry-run and drive) and the background executor in
/// `vsa-macos-ax`. The planner loop only ever sees this trait.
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
    /// `check_only` resolves the name without opening anything (dry-run).
    fn open(&self, name: &str, activate: bool, check_only: bool) -> Result<(), String>;
}
