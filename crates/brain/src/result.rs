//! How a run ended.

use std::fmt;

use crate::timing::ActionTiming;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    /// The task is complete (verified, or nothing could verify it).
    Done,
    /// The model put a question to the user (`say` only); the user answers
    /// with a new request.
    Asked,
    /// The model said done but the decider did not confirm it.
    Unverified,
    MaxTurns,
    Timeout,
    /// The kill switch fired.
    Stopped,
    Error,
}

impl RunStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Asked => "asked",
            Self::Unverified => "unverified",
            Self::MaxTurns => "max_turns",
            Self::Timeout => "timeout",
            Self::Stopped => "stopped",
            Self::Error => "error",
        }
    }

    /// The status [`RunStatus::name`] gives this name.
    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::Done,
            Self::Asked,
            Self::Unverified,
            Self::MaxTurns,
            Self::Timeout,
            Self::Stopped,
            Self::Error,
        ]
        .into_iter()
        .find(|s| s.name() == name)
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Clone, Debug)]
pub struct RunResult {
    pub status: RunStatus,
    pub summary: String,
    /// Planner turns that ran (a turn abandoned by early done is not counted).
    pub turns: u32,
    /// Command lines the model wrote (rejected lines not counted).
    pub commands: u32,
    pub timings: Vec<ActionTiming>,
    pub error: Option<String>,
    /// `step_done` probability when the run was verified.
    pub verified_p: Option<f64>,
}

impl RunResult {
    /// A run that could not start (or ended in an error), with the reason.
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            ..Self::new(RunStatus::Error)
        }
    }

    pub(crate) fn new(status: RunStatus) -> Self {
        Self {
            status,
            summary: String::new(),
            turns: 0,
            commands: 0,
            timings: Vec::new(),
            error: None,
            verified_p: None,
        }
    }

    pub(crate) fn set(&mut self, status: RunStatus, summary: impl Into<String>) {
        self.status = status;
        self.summary = summary.into();
    }

    pub(crate) fn fail(&mut self, status: RunStatus, error: impl Into<String>) {
        self.status = status;
        self.error = Some(error.into());
    }
}
