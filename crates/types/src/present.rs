//! Presentation: what the user sees and hears while the agent works.
//!
//! The terminal printer, the on-screen overlay and speech are all
//! [`Presenter`]s. Calls must return quickly and never fail the run.

use crate::command::ParsedCommand;
use crate::event::OsEvent;
use crate::exec::ExecOutcome;
use crate::geometry::GlobalPoint;
use crate::safety::Assessment;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    Idle,
    Listening,
    Thinking,
    Working,
    /// Waiting for the user (interrupted, or a confirmation is pending).
    Paused,
    Error,
    Done,
}

/// Drawings in global points.
#[derive(Clone, Debug, PartialEq)]
pub enum Ink {
    Circle {
        center: GlobalPoint,
        radius: f64,
    },
    Arrow {
        from: GlobalPoint,
        to: GlobalPoint,
    },
    Highlight {
        origin: GlobalPoint,
        width: f64,
        height: f64,
    },
}

pub trait Presenter: Send + Sync {
    /// The agent's state changed; `detail` is a short line for people.
    fn state(&self, _state: AgentState, _detail: &str) {}
    /// A reply for the user (`say "..."`).
    fn say(&self, _text: &str) {}
    /// Where the agent is about to act, or is pointing (guide mode).
    fn target(&self, _at: GlobalPoint, _label: &str) {}
    fn ink(&self, _ink: Ink) {}
    /// Erase ink and the target marker.
    fn clear(&self) {}
    /// A planner turn started on the frame with sequence number `frame_seq`.
    fn turn(&self, _turn: u32, _frame_seq: u64) {}
    /// A command was judged and handed to the executor (or not, when the
    /// final verdict was not `Allow`): the line, the verdict and what
    /// happened. `outcome.events` includes `Sleep`s; presenters filter them
    /// for display.
    fn command(&self, _cmd: &ParsedCommand, _verdict: &Assessment, _outcome: &ExecOutcome) {}
    /// A line was not run before reaching the gate (rejected by the parser,
    /// refused by the mode, skipped after an interrupt); `reason` says why.
    fn refused(&self, _line: &str, _reason: &str) {}
    /// Held input was released in a live run (stop, interrupt, end of run);
    /// `events` are the releases that were posted, never empty.
    fn released(&self, _events: &[OsEvent]) {}
    /// `Autonomy::Auto`: a command a fixed rule would ask about (the
    /// cmd+delete family, text that presses Return...) runs after a pause
    /// of `seconds`, unless the user stops or takes over meanwhile.
    /// `reason` is the rule's reason. Shown once, before the pause.
    fn pausing(&self, _cmd: &ParsedCommand, _reason: &str, _seconds: f64) {}
}

/// Shows nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullPresenter;

impl Presenter for NullPresenter {}
