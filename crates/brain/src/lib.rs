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

mod brain;
mod config;
mod decide;
mod dispatch;
mod inbox;
mod inspect;
mod log;
pub mod prompt;
mod result;
mod run;
pub mod tasks;
mod timing;
mod turn;
mod util;

pub use brain::Brain;
pub use config::{BrainConfig, BrainDeps, CursorFn, FrontmostAppFn};
pub use inbox::Inbox;
pub use log::{JsonlLog, read_log};
pub use result::{RunResult, RunStatus};
pub use tasks::{Task, TaskStatus, TaskStore};
pub use timing::{ActionTiming, Clocks, timing_table};

#[cfg(test)]
mod tests;
