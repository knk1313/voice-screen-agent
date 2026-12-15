//! Turning commands into OS input events, and running those events.
//!
//! * [`plan_events`] is pure: a [`vsa_types::Command`] becomes a list of
//!   [`vsa_types::OsEvent`]s, so dry-run shows exactly what a live run posts.
//! * [`RecordingBackend`] is an input backend that only remembers what it was
//!   asked to post.
//! * [`EventExecutor`] is the command sink for dry-run and Drive modes.

mod executor;
mod plan;
mod recording;

pub use executor::EventExecutor;
pub use plan::{
    HOVER_MS, PlanError, SCROLL_PX_PER_LINE, TYPE_CHUNK_UNITS, TYPE_PACE_MS, plan_events,
    release_all_events,
};
pub use recording::RecordingBackend;
