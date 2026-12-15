//! Presentation: what the user sees and hears while the agent works.
//!
//! The terminal printer, the on-screen overlay and speech are all
//! [`Presenter`]s. Calls must return quickly and never fail the run.

use crate::geometry::GlobalPoint;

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
}

/// Shows nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullPresenter;

impl Presenter for NullPresenter {}
