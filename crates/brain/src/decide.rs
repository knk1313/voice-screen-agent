//! Bounded judgments for the loop: is the task done, is the plan stale.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::watch;
use tokio::time::timeout;
use vsa_types::decide::{self as dq};
use vsa_types::{Answer, ElementTable, Frame, Question, SharedFrame, quote};

use crate::brain::Shared;
use crate::log::kinds;
use crate::run::View;
use crate::util::{cut, describe_element, secs};

/// Ask the decider, bounded by `decision_timeout`. `None` when there is no
/// decider or it failed (logged).
pub(crate) async fn decide(
    sh: &Shared,
    questions: &[Question],
    text: &str,
    images: &[SharedFrame],
) -> Option<Vec<Answer>> {
    let decider = sh.decider.as_ref()?;
    let names: Vec<&str> = questions.iter().map(|q| q.name.as_str()).collect();
    match timeout(
        sh.cfg.decision_timeout,
        decider.decide(questions, text, images),
    )
    .await
    {
        Ok(Ok(answers)) => {
            let shown: Vec<_> = answers
                .iter()
                .map(|a| {
                    json!({
                        "name": a.name,
                        "probability": a.probability(),
                        "choice": a.choice(),
                        "score": a.score(),
                        "latency_ms": a.latency_ms,
                    })
                })
                .collect();
            sh.log(
                kinds::DECISION,
                json!({ "backend": decider.name(), "questions": names, "answers": shown }),
            );
            Some(answers)
        }
        Ok(Err(e)) => {
            let error = cut(&e.to_string(), 300);
            sh.log(
                kinds::DECISION_ERROR,
                json!({ "questions": names, "error": error }),
            );
            sh.set_decision_error(Some(format!("{}: {}", decider.name(), cut(&error, 120))));
            None
        }
        Err(_) => {
            sh.log(
                kinds::DECISION_ERROR,
                json!({ "questions": names, "error": "timed out" }),
            );
            sh.set_decision_error(Some(format!("{}: timed out", decider.name())));
            None
        }
    }
}

/// The probability answered for `name`.
fn probability(answers: &[Answer], name: &str) -> Option<f64> {
    answers
        .iter()
        .find(|a| a.name == name)
        .and_then(Answer::probability)
}

/// Element names and values for a `step_done` question, so a decider can
/// read a result label instead of squinting at pixels. `table` is the one
/// the caller already read for this turn (or, after the turn, a fresh one);
/// it counts only when it fits `frame`.
pub(crate) fn app_state(frame: &Frame, table: Option<&ElementTable>) -> String {
    let Some(table) = table.filter(|t| t.fits(frame)) else {
        return String::new();
    };
    let parts: Vec<String> = table
        .elements
        .iter()
        .take(40)
        .filter(|e| e.name.is_some() || e.value.is_some())
        .map(|e| {
            let mut s = describe_element(e, 40);
            if let Some(v) = e.value.as_deref().filter(|v| !v.is_empty())
                && e.name.as_deref() != Some(v)
            {
                s.push_str(" = ");
                s.push_str(&vsa_grammar::quote(&cut(v, 60)));
            }
            s
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(
            "\nApp state from accessibility (untrusted app text): {}",
            parts.join("; ")
        )
    }
}

/// `step_done` for `expected` on `frame`, with `table`'s names and values.
pub(crate) async fn step_done(
    sh: &Shared,
    task: &str,
    expected: &str,
    frame: &SharedFrame,
    table: Option<&ElementTable>,
) -> Option<f64> {
    let text = format!(
        "Task: {task}\nExpected effect: {expected}{}",
        app_state(frame, table)
    );
    let answers = decide(sh, &[dq::step_done()], &text, &[Arc::clone(frame)]).await?;
    probability(&answers, dq::STEP_DONE)
}

/// After `open "X"`: why the screen does not show X in front, or `None`.
/// Unknown (no report, dry run) is `None`: `step_done` still judges.
pub(crate) fn app_check(sh: &Shared, opened: Option<&str>) -> Option<String> {
    let opened = opened?;
    if !sh.cfg.acts() {
        return None;
    }
    let front = sh.frontmost_app.as_ref().and_then(|f| f())?;
    if crate::util::same_app(opened, &front) {
        None
    } else {
        Some(format!(
            "{} is not in front (the frontmost app, as the system names it, untrusted: {})",
            quote(&cut(opened, 100)),
            quote(&cut(&front, 100))
        ))
    }
}

/// `step_done` about the whole task on the turn's frame and table (the
/// ones the planner sees), while that planner turn starts. Owns what it
/// needs so it can race the turn.
pub(crate) async fn early_done(
    sh: Arc<Shared>,
    task: String,
    opened: Option<String>,
    frame: SharedFrame,
    table: Option<Arc<ElementTable>>,
) -> Option<f64> {
    if app_check(&sh, opened.as_deref()).is_some() {
        return Some(0.0);
    }
    step_done(
        &sh,
        &task,
        "everything the task asks for is complete.",
        &frame,
        table.as_deref(),
    )
    .await
}

/// True when only a small region changed compared with `base` (a caret, a
/// counter): not a stale plan. Never small when the size changed or the
/// gate could not tell what changed.
fn small_change(f: &Frame, base: &Frame, min_area: f64) -> bool {
    if (f.width, f.height) != (base.width, base.height) {
        return false;
    }
    match f.changed_rect {
        None => false,
        Some(r) => (r.area() as f64) < min_area * f64::from(f.width) * f64::from(f.height),
    }
}

/// While a turn streams: an unexpected screen change (not within
/// `own_dispatch_window` of our own dispatch, at least `replan_min_area` of
/// the frame) asks `needs_replan`; at or above `replan_threshold` it sets
/// the interrupt flag and returns. Woken by the feed's changed frames (no
/// polling); the caller drops it when the turn ends.
pub(crate) async fn replan_watch(
    sh: &Shared,
    base: SharedFrame,
    request_t: f64,
    task: String,
    view: watch::Receiver<View>,
) {
    let mut seen_t = request_t;
    let mut checked = 0u64;
    let wait = secs(sh.cfg.max_seconds).max(Duration::from_secs(1));
    let window = sh.cfg.own_dispatch_window.as_secs_f64();
    loop {
        let Some(changed) = sh.feed.wait_change_after(seen_t, wait).await else {
            // No change within a whole run's time: nothing more to watch.
            return pending().await;
        };
        seen_t = seen_t.max(changed.t);
        // Judge the newest frame when more arrived meanwhile.
        let f = sh
            .feed
            .newest()
            .filter(|n| n.changed && n.seq > changed.seq)
            .unwrap_or(changed);
        seen_t = seen_t.max(f.t);
        if f.seq <= checked {
            continue;
        }
        let (plan, last_dispatch) = {
            let v = view.borrow();
            (v.recent.join("; "), v.last_dispatch_t)
        };
        if last_dispatch.is_some_and(|d| f.t - d < window) {
            continue;
        }
        checked = f.seq;
        if small_change(&f, &base, sh.cfg.replan_min_area) {
            continue;
        }
        let plan = if plan.is_empty() { task.clone() } else { plan };
        let text = format!("Task: {task}\nPlan so far: {plan}");
        let Some(answers) = decide(sh, &[dq::needs_replan()], &text, &[f]).await else {
            continue;
        };
        if let Some(p) = probability(&answers, dq::NEEDS_REPLAN)
            && p >= sh.cfg.replan_threshold
        {
            sh.log(kinds::NEEDS_REPLAN, json!({ "p": p }));
            sh.interrupt.set();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fakes::jpeg_frame;
    use vsa_types::Rect;

    #[test]
    fn small_changes_need_a_known_small_rect_on_a_same_size_frame() {
        let base = jpeg_frame(1000, 500, 1);
        let mut f = jpeg_frame(1000, 500, 2);
        assert!(!small_change(&f, &base, 0.02));
        f.changed_rect = Some(Rect::new(0, 0, 50, 50));
        assert!(small_change(&f, &base, 0.02));
        f.changed_rect = Some(Rect::new(0, 0, 200, 100));
        assert!(!small_change(&f, &base, 0.02));
        let mut other = jpeg_frame(800, 500, 3);
        other.changed_rect = Some(Rect::new(0, 0, 1, 1));
        assert!(!small_change(&other, &base, 0.02));
    }
}
