//! State of one run (one task), owned by the run and lent to each turn.

use tokio::sync::watch;
use vsa_types::{SharedFrame, Via};

use crate::brain::Shared;
use crate::timing::ActionTiming;

/// What the producer (assessment context) and the replan watch may read
/// while the dispatcher owns the run: published after every dispatch.
#[derive(Clone, Debug, Default)]
pub(crate) struct View {
    /// The newest confirmed lines (at most 6), oldest first.
    pub recent: Vec<String>,
    /// Session time of the last mutating dispatch.
    pub last_dispatch_t: Option<f64>,
}

const VIEW_RECENT: usize = 6;

pub(crate) struct Run {
    pub task: String,
    /// The task came from a partial transcript: the first final one that
    /// differs replaces it.
    pub from_partial: bool,
    /// Commands that ran (or were refused or skipped), with their results.
    pub confirmed: Vec<String>,
    /// For the next turn's context; cleared when a turn reads it.
    pub feedback: Vec<String>,
    pub timings: Vec<ActionTiming>,
    /// Inspect crops for the next turn.
    pub extra_images: Vec<SharedFrame>,
    /// `say` lines, in order.
    pub said: Vec<String>,
    /// Name of the last `open "..."` that ran.
    pub opened: Option<String>,
    pub last_dispatch_t: Option<f64>,
    /// The previous turn changed something (an early `step_done` is worth it).
    pub turn_mutated: bool,
    pub view: watch::Sender<View>,
}

impl Run {
    pub(crate) fn new(task: &str, from_partial: bool) -> Self {
        Self {
            task: task.to_owned(),
            from_partial,
            confirmed: Vec::new(),
            feedback: Vec::new(),
            timings: Vec::new(),
            extra_images: Vec::new(),
            said: Vec::new(),
            opened: None,
            last_dispatch_t: None,
            turn_mutated: false,
            view: watch::Sender::new(View::default()),
        }
    }

    /// Record a confirmed line and publish the view.
    pub(crate) fn confirm(&mut self, line: String) {
        self.confirmed.push(line);
        self.publish();
    }

    pub(crate) fn publish(&self) {
        let start = self.confirmed.len().saturating_sub(VIEW_RECENT);
        let recent = self.confirmed.get(start..).unwrap_or(&[]).to_vec();
        self.view.send_replace(View {
            recent,
            last_dispatch_t: self.last_dispatch_t,
        });
    }

    /// The newest `n` confirmed lines joined for a gate's context.
    pub(crate) fn recent(view: &View, n: usize) -> String {
        let start = view.recent.len().saturating_sub(n);
        view.recent.get(start..).unwrap_or(&[]).join("; ")
    }

    /// A final transcript arrived.
    pub(crate) fn heard(&mut self, text: &str) {
        if self.from_partial {
            self.from_partial = false;
            if text.trim() != self.task.trim() {
                self.feedback.push(format!(
                    "The user finished speaking; full request: {text:?}"
                ));
                self.task = text.to_owned();
            }
        }
    }
}

/// Fill `app_response_t` from the frames still in the feed: the first
/// changed frame after a real (not dry-run) mutating dispatch, within the
/// app-response timeout. Pure lookup: no tasks outlive a turn for this.
pub(crate) fn fill_app_responses(timings: &mut [ActionTiming], sh: &Shared) {
    let frames = sh.feed.latest(64);
    let limit = sh.cfg.app_response_timeout.as_secs_f64();
    for t in timings.iter_mut() {
        let real = matches!(t.via, Some(v) if !matches!(v, Via::DryRun | Via::Noop | Via::Overlay));
        let (Some(d), true, true, None) = (t.dispatched_t, t.mutating, real, t.app_response_t)
        else {
            continue;
        };
        if let Some(f) = frames
            .iter()
            .filter(|f| f.changed && f.t > d && f.t <= d + limit)
            .min_by(|a, b| a.t.total_cmp(&b.t))
        {
            t.app_response_t = Some(f.t);
            t.app_frame_seq = Some(f.seq);
        }
    }
}

/// Wait (bounded) until the screen shows a reaction to the last action.
/// Only in acting modes: in dry-run the screen never changes.
pub(crate) async fn settle(sh: &Shared, last_dispatch_t: Option<f64>) {
    if let (true, Some(t)) = (sh.cfg.mode.acts(), last_dispatch_t) {
        let _ = sh
            .feed
            .wait_change_after(t, sh.cfg.app_response_timeout)
            .await;
    }
}
