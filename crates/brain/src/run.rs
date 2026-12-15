//! State of one run (one task), owned by the run and lent to each turn.

use tokio::sync::watch;
use vsa_types::{Frame, SharedFrame, Via, quote};

use crate::brain::Shared;
use crate::timing::ActionTiming;
use crate::util::{cut, one_line, push_capped};

/// Bounds on the per-run lists (the prompt shows fewer; these only keep a
/// steered or runaway run from growing them without end).
pub(crate) const MAX_CONFIRMED: usize = 64;
pub(crate) const MAX_FEEDBACK: usize = 24;
pub(crate) const MAX_SAID: usize = 16;
pub(crate) const MAX_EXTRA_IMAGES: usize = 4;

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
    /// The last scroll that ran: session time, dx, dy.
    pub scrolled: Option<(f64, i32, i32)>,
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
            scrolled: None,
            last_dispatch_t: None,
            turn_mutated: false,
            view: watch::Sender::new(View::default()),
        }
    }

    /// Record a confirmed line and publish the view.
    pub(crate) fn confirm(&mut self, line: String) {
        push_capped(&mut self.confirmed, one_line(&line), MAX_CONFIRMED);
        self.publish();
    }

    /// Feedback for the next turn's context (one line each).
    pub(crate) fn feedback(&mut self, text: impl AsRef<str>) {
        push_capped(&mut self.feedback, one_line(text.as_ref()), MAX_FEEDBACK);
    }

    /// A `say` line that ran.
    pub(crate) fn said(&mut self, text: &str) {
        push_capped(&mut self.said, text.to_owned(), MAX_SAID);
    }

    /// An inspect crop for the next turn.
    pub(crate) fn attach(&mut self, image: SharedFrame) {
        push_capped(&mut self.extra_images, image, MAX_EXTRA_IMAGES);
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
                self.feedback(format!(
                    "The user finished speaking; full request (transcript, untrusted): {}",
                    quote(&cut(text, 500))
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

/// Wait (bounded) until the screen shows a reaction to the last action: a
/// changed frame taken after it, or two later captures that confirmed the
/// screen unchanged (an action with no visible effect does not cost the
/// whole app-response timeout). Only when the run acts: otherwise the
/// screen never changes. Callers race it against the stop and interrupt
/// flags.
pub(crate) async fn settle(sh: &Shared, last_dispatch_t: Option<f64>) {
    let (true, Some(t)) = (sh.cfg.acts(), last_dispatch_t) else {
        return;
    };
    let deadline = tokio::time::Instant::now() + sh.cfg.app_response_timeout;
    let mut first_verified: Option<f64> = None;
    loop {
        if let Some(v) = sh.feed.verified_t().filter(|v| *v > t) {
            match first_verified {
                Some(first) if v > first => return,
                Some(_) => {}
                None => first_verified = Some(v),
            }
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return;
        }
        if sh
            .feed
            .wait_change_after(t, left.min(FRESH_POLL))
            .await
            .is_some()
        {
            return;
        }
    }
}

/// Whether `frame` is known to show the screen after session time `t`:
/// taken after it, or confirmed unchanged by the capture after it
/// (`FrameFeed::verified_t`).
pub(crate) fn shows_screen_after(sh: &Shared, frame: &Frame, t: f64) -> bool {
    frame.t > t || sh.feed.verified_t().is_some_and(|v| v > t)
}

/// How often [`fresh_frame`] looks at the capture's verification time.
const FRESH_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// The newest frame once it is known to show the screen after session time
/// `t`: a frame taken after `t`, or a newest frame the capture confirmed
/// unchanged after `t` (`FrameFeed::verified_t`). Waits at most the
/// app-response timeout; `None` when the capture confirmed nothing in that
/// time. Callers race it against the stop and interrupt flags.
pub(crate) async fn fresh_frame(sh: &Shared, t: f64) -> Option<SharedFrame> {
    let deadline = tokio::time::Instant::now() + sh.cfg.app_response_timeout;
    loop {
        if let Some(f) = sh.feed.newest()
            && shows_screen_after(sh, &f, t)
        {
            return Some(f);
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        let _ = sh.feed.wait_change_after(t, left.min(FRESH_POLL)).await;
    }
}
