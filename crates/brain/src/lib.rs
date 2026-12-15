//! vsa-brain: the planner loop.
//!
//! Per turn the brain takes the newest screen frame, rebuilds one system
//! prompt and one user message from its own state (there is no chat
//! history), streams the planner model, and turns every complete line into a
//! command while the model is still writing. Each command gets a safety
//! assessment at once (concurrently with the stream) and then runs strictly
//! in order through one dispatcher. After a turn that acted, the brain waits
//! for the screen to react and plans again; `done` is checked by a decision
//! model before the run ends.
//!
//! Everything outside the planner (models, capture, execution, safety,
//! presentation, logging) arrives as trait objects in [`BrainDeps`].
//! See `docs/DESIGN.md` section 4.7.
//!
//! Front ends call [`Brain::run`] (a task for the planner),
//! [`Brain::run_instant`] / [`Brain::run_request`] (instant commands such
//! as "scroll down" without a model call) and [`run_voice`] (routes the
//! voice pipeline's events with a [`VoiceRouter`]). Log events are named by
//! [`log::kinds`]; [`RunSummary`] reads a run back from them;
//! [`status_text`] is the one wording of a command's outcome.

mod brain;
mod config;
mod decide;
mod dispatch;
mod inbox;
mod inspect;
pub mod log;
pub mod prompt;
mod result;
mod run;
pub mod tasks;
mod timing;
mod turn;
mod util;
mod voice;

pub use brain::Brain;
pub use config::{BrainConfig, BrainDeps, CanActFn, CursorFn, FrontmostAppFn, ReceiverFn};
pub use dispatch::status_text;
pub use inbox::Inbox;
pub use log::{JsonlLog, RunSummary, read_log};
pub use result::{RunResult, RunStatus};
pub use tasks::{Task, TaskStatus, TaskStore};
pub use timing::{ActionTiming, timing_table};
pub use voice::{MAX_QUEUED, VoiceNotice, VoiceRouter, VoiceStep, run_voice};
pub use vsa_grammar::instant::LastScroll;

#[cfg(test)]
mod tests;
