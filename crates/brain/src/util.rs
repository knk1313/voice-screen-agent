//! Small helpers: task guards, deadlines, and pure command/element logic.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Notify, watch};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::{Instant, sleep_until};
use vsa_types::limits::MAX_LABEL_CHARS;
use vsa_types::{
    Command, CommandSink, Element, ElementTable, EventLog, GlobalPoint, InterruptFlag, Mapping,
    ParsedCommand, Point, Presenter, StopFlag, quote,
};

use crate::log::kinds;

/// A spawned task that is aborted when its handle is dropped, so a cancelled
/// turn never leaves assessments running behind it.
pub(crate) struct AbortOnDrop<T>(JoinHandle<T>);

impl<T: Send + 'static> AbortOnDrop<T> {
    pub(crate) fn spawn<F>(fut: F) -> Self
    where
        F: Future<Output = T> + Send + 'static,
    {
        Self(tokio::spawn(fut))
    }

    pub(crate) async fn join(mut self) -> Result<T, JoinError> {
        (&mut self.0).await
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// "Nothing more of this reply runs": set by the dispatcher (the screen
/// moved, `open` ran, the agent may not act) or by the producer (the reply
/// failed). Queued commands are dropped, and the producer stops reading
/// the reply as soon as it is set instead of reading it to the end.
pub(crate) struct Abort(watch::Sender<bool>);

impl Default for Abort {
    fn default() -> Self {
        Self(watch::Sender::new(false))
    }
}

impl Abort {
    pub(crate) fn set(&self) {
        self.0.send_replace(true);
    }

    pub(crate) fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once the reply is aborted (at once if it already is).
    pub(crate) async fn wait(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|aborted| *aborted).await;
    }
}

/// Where released input is reported: the log always, the presenter when the
/// run is live (only then did a release reach the OS).
#[derive(Clone)]
pub(crate) struct ReleaseReport {
    pub log: Arc<dyn EventLog>,
    pub presenter: Arc<dyn Presenter>,
    pub live: bool,
}

/// The run's handle on the sink: releases held keys and buttons however the
/// run ends, including when the run future is dropped.
pub(crate) struct SinkGuard<'a> {
    sink: &'a mut dyn CommandSink,
    report: ReleaseReport,
}

impl<'a> SinkGuard<'a> {
    pub(crate) fn new(sink: &'a mut dyn CommandSink, report: ReleaseReport) -> Self {
        Self { sink, report }
    }

    pub(crate) fn sink(&mut self) -> &mut dyn CommandSink {
        &mut *self.sink
    }

    /// Release everything held; reports what was released.
    pub(crate) fn release(&mut self) {
        release(&mut *self.sink, &self.report);
    }
}

/// Release everything `sink` holds and report what was released (nothing
/// is reported when nothing was held, so calling it twice is harmless): to
/// the log, and in a live run to [`Presenter::released`].
pub(crate) fn release(sink: &mut dyn CommandSink, report: &ReleaseReport) {
    let events = sink.release_all();
    if !events.is_empty() {
        let shown: Vec<String> = events.iter().map(ToString::to_string).collect();
        report
            .log
            .event(kinds::RELEASED, json!({ "events": shown }));
        if report.live {
            report.presenter.released(&events);
        }
    }
}

/// Time spent waiting for the user's answer to a confirmation. It does not
/// count against the run's time budget: the deadline moves by it, and while
/// a prompt is open the deadline cannot pass.
#[derive(Default)]
pub(crate) struct Pauses {
    state: Mutex<PauseState>,
    changed: Notify,
}

#[derive(Default)]
struct PauseState {
    total: Duration,
    open_since: Option<Instant>,
}

impl Pauses {
    fn state(&self) -> MutexGuard<'_, PauseState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forget earlier runs' pauses.
    pub(crate) fn reset(&self) {
        *self.state() = PauseState::default();
        self.changed.notify_waiters();
    }

    /// A prompt opens; it closes when the guard is dropped (also when the
    /// prompt is abandoned). Returns how long it was open on close.
    pub(crate) fn begin(&self) -> PauseGuard<'_> {
        let now = Instant::now();
        self.state().open_since = Some(now);
        self.changed.notify_waiters();
        PauseGuard { pauses: self }
    }

    /// `base` moved by the pauses so far; `None` while a prompt is open.
    fn deadline(&self, base: Instant) -> Option<Instant> {
        let st = self.state();
        if st.open_since.is_some() {
            return None;
        }
        Some(base.checked_add(st.total).unwrap_or(base))
    }

    /// `base` moved by the pauses that have ended.
    pub(crate) fn moved(&self, base: Instant) -> Instant {
        let total = self.state().total;
        base.checked_add(total).unwrap_or(base)
    }

    /// True when the (moved) deadline has passed and no prompt is open.
    pub(crate) fn passed(&self, base: Instant) -> bool {
        self.deadline(base).is_some_and(|d| Instant::now() >= d)
    }
}

/// An open prompt, from [`Pauses::begin`] until dropped.
pub(crate) struct PauseGuard<'a> {
    pauses: &'a Pauses,
}

impl Drop for PauseGuard<'_> {
    fn drop(&mut self) {
        {
            let mut st = self.pauses.state();
            if let Some(since) = st.open_since.take() {
                st.total = st.total.saturating_add(since.elapsed());
            }
        }
        self.pauses.changed.notify_waiters();
    }
}

/// `fut`, or `Err(())` once the run's deadline (`base` moved by the time
/// spent at prompts) has passed. Woken by the deadline and by prompts
/// opening and closing; no polling.
pub(crate) async fn until_deadline<F: Future>(
    pauses: &Pauses,
    base: Instant,
    fut: F,
) -> Result<F::Output, ()> {
    tokio::pin!(fut);
    loop {
        let changed = pauses.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        match pauses.deadline(base) {
            None => {
                tokio::select! {
                    biased;
                    v = &mut fut => return Ok(v),
                    () = &mut changed => {}
                }
            }
            Some(end) => {
                tokio::select! {
                    biased;
                    v = &mut fut => return Ok(v),
                    () = &mut changed => {}
                    () = sleep_until(end) => {
                        if pauses.passed(base) {
                            return Err(());
                        }
                    }
                }
            }
        }
    }
}

/// Resolves once the kill switch fires or the user takes over. Woken by the
/// flags themselves: no polling.
pub(crate) async fn halted(stop: &StopFlag, interrupt: &InterruptFlag) {
    tokio::select! {
        () = stop.stopped() => {}
        () = interrupt.wait_set() => {}
    }
}

/// Push `item`, keeping only the newest `cap` items.
pub(crate) fn push_capped<T>(items: &mut Vec<T>, item: T, cap: usize) {
    items.push(item);
    if items.len() > cap {
        let extra = items.len() - cap;
        items.drain(..extra);
    }
}

/// `text` on one line: line breaks and other control characters become
/// spaces, so text from the screen or a model cannot start a new prompt
/// line (e.g. forge a `Feedback:` line).
pub(crate) fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

impl Drop for SinkGuard<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

/// `now + d`, saturating far in the future instead of overflowing.
pub(crate) fn deadline_after(d: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(d)
        .or_else(|| now.checked_add(Duration::from_secs(365 * 24 * 3600)))
        .unwrap_or(now)
}

/// Seconds as a duration; negative or not-a-number is zero.
pub(crate) fn secs(s: f64) -> Duration {
    Duration::try_from_secs_f64(s).unwrap_or(Duration::ZERO)
}

/// `AXButton` -> `button`, `AXTextField` -> `textfield`.
pub(crate) fn role_name(role: &str) -> String {
    let r = role.strip_prefix("AX").unwrap_or(role).to_lowercase();
    if r.is_empty() {
        "element".to_owned()
    } else {
        r
    }
}

/// The first `n` characters.
pub(crate) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// The element's name, trimmed, when it has one.
pub(crate) fn element_name(el: &Element) -> Option<&str> {
    el.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
}

/// `button "Send"`: role and name (capped), for prompts and the gate.
/// App text: callers mark it as untrusted.
pub(crate) fn describe_element(el: &Element, max_name: usize) -> String {
    match element_name(el) {
        Some(name) => format!("{} {}", role_name(&el.role), quote(&cut(name, max_name))),
        None => role_name(&el.role),
    }
}

/// `point X Y` on an element of this turn's table becomes `point #N`: the
/// overlay then points at the element itself instead of the model's guess.
/// The smallest element under the point wins; with none, the line stays.
pub(crate) fn snap_point(cmd: ParsedCommand, table: Option<&ElementTable>) -> ParsedCommand {
    let (Command::PointAt { at, label }, Some(table)) = (&cmd.command, table) else {
        return cmd;
    };
    let hit = table
        .elements
        .iter()
        .filter(|e| e.rect.contains(*at))
        .min_by_key(|e| (e.rect.area(), e.id));
    let Some(el) = hit else {
        return cmd;
    };
    let command = Command::PointElement {
        id: el.id,
        label: label.clone(),
    };
    ParsedCommand {
        line: command.to_string(),
        source: Some(cmd.as_written().to_owned()),
        command,
        index: cmd.index,
    }
}

/// The label shown for `point #N`: the model's, else the element's name.
pub(crate) fn point_label(label: Option<&str>, el: &Element) -> String {
    match label {
        Some(l) if !l.is_empty() => l.to_owned(),
        _ => element_name(el)
            .map(|n| cut(n, MAX_LABEL_CHARS))
            .unwrap_or_default(),
    }
}

/// Shortcuts the system handles, not the app in front.
const GLOBAL_COMBOS: &[&[&str]] = &[
    &["cmd", "space"],
    &["cmd", "option", "space"],
    &["control", "space"],
    &["cmd", "tab"],
    &["cmd", "shift", "tab"],
];

/// True for a `press` of a system-wide shortcut such as cmd+space.
pub(crate) fn global_shortcut(cmd: &Command) -> bool {
    GLOBAL_COMBOS.iter().any(|combo| cmd.is_combo(combo))
}

/// Where a pointer command acts, in frame pixels.
pub(crate) fn pointer_target(cmd: &Command) -> Option<Point> {
    match cmd {
        Command::Move { at }
        | Command::Click { at, .. }
        | Command::Double { at }
        | Command::Scroll { at, .. } => Some(*at),
        Command::Drag { from, .. } => Some(*from),
        _ => None,
    }
}

/// The top-left corner of pixel `p` in global points (`to_global` gives the
/// pixel's centre).
pub(crate) fn corner(m: &Mapping, p: Point) -> GlobalPoint {
    let c = m.to_global(p);
    let (hx, hy) = m.scale_delta(0.5, 0.5);
    GlobalPoint::new(c.x - hx, c.y - hy)
}

/// Is `front` (the frontmost app's name) what `open "opened"` asked for?
/// Loose: "Chrome" matches "Google Chrome"; a folder opens in Finder.
pub(crate) fn same_app(opened: &str, front: &str) -> bool {
    let norm = |s: &str| {
        let s = s.trim().to_lowercase();
        s.strip_suffix(".app").unwrap_or(&s).trim().to_owned()
    };
    let (a, b) = (norm(opened), norm(front));
    !a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a) || b == "finder")
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_grammar::keys::parse_combo;
    use vsa_types::Rect;

    fn press(combo: &str) -> Command {
        Command::Press {
            keys: parse_combo(combo).unwrap_or_default(),
        }
    }

    #[test]
    fn global_shortcuts_match_whole_combos_only() {
        assert!(global_shortcut(&press("cmd+space")));
        assert!(global_shortcut(&press("rightcmd+space")));
        assert!(global_shortcut(&press("cmd+shift+tab")));
        assert!(global_shortcut(&press("ctrl+space")));
        assert!(!global_shortcut(&press("cmd+t")));
        assert!(!global_shortcut(&press("tab")));
        assert!(!global_shortcut(&press("cmd+shift+space")));
    }

    fn el(id: u32, rect: Rect, name: Option<&str>) -> Element {
        Element {
            id,
            role: "AXButton".to_owned(),
            name: name.map(str::to_owned),
            value: None,
            enabled: true,
            rect,
        }
    }

    #[test]
    fn point_snaps_to_the_smallest_element_under_it() {
        let table = ElementTable {
            table_id: 1,
            frame_seq: 1,
            width: 800,
            height: 600,
            elements: vec![
                el(1, Rect::new(0, 0, 400, 300), Some("Pane")),
                el(2, Rect::new(90, 90, 40, 20), Some("OK")),
            ],
            truncated: false,
        };
        let parsed = |line: &str| match vsa_grammar::parse_line(
            line,
            0,
            &vsa_grammar::ParserConfig::pixels(800, 600),
        ) {
            Some(vsa_types::Parsed::Command(c)) => c,
            other => panic!("{other:?}"),
        };
        let snapped = snap_point(parsed("point 100 95"), Some(&table));
        assert_eq!(
            snapped.command,
            Command::PointElement { id: 2, label: None }
        );
        assert_eq!(snapped.line, "point #2");
        assert_eq!(snapped.as_written(), "point 100 95");
        let labelled = snap_point(parsed("point 100 95 \"Here\""), Some(&table));
        assert_eq!(labelled.line, "point #2 \"Here\"");
        let miss = snap_point(parsed("point 700 500"), Some(&table));
        assert_eq!(miss.line, "point 700 500");
        assert_eq!(point_label(None, &table.elements[1]), "OK");
        assert_eq!(point_label(Some("Here"), &table.elements[1]), "Here");
    }

    #[test]
    fn roles_and_descriptions() {
        assert_eq!(role_name("AXTextField"), "textfield");
        assert_eq!(role_name(""), "element");
        let e = el(3, Rect::new(0, 0, 1, 1), Some("Send \"now\""));
        assert_eq!(describe_element(&e, 80), "button \"Send \\\"now\\\"\"");
        assert_eq!(
            describe_element(&el(4, Rect::new(0, 0, 1, 1), None), 80),
            "button"
        );
    }

    #[test]
    fn same_app_is_loose() {
        assert!(same_app("Chrome", "Google Chrome"));
        assert!(same_app("Notes.app", "notes"));
        assert!(same_app("Downloads", "Finder"));
        assert!(!same_app("Safari", "Mail"));
        assert!(!same_app("", "Mail"));
    }

    #[tokio::test(start_paused = true)]
    async fn time_at_a_prompt_moves_the_deadline() {
        let pauses = Pauses::default();
        let base = Instant::now() + Duration::from_secs(2);
        let work = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let guard = pauses.begin();
            // A prompt open past the deadline does not end the run.
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(guard);
            tokio::time::sleep(Duration::from_millis(900)).await;
            "finished"
        };
        assert_eq!(until_deadline(&pauses, base, work).await, Ok("finished"));
        // The moved deadline still ends work that runs past it.
        let late = until_deadline(&pauses, base, tokio::time::sleep(Duration::from_secs(60)));
        assert_eq!(late.await, Err(()));
        assert!(pauses.passed(base));
        pauses.reset();
    }

    #[test]
    fn secs_never_panics() {
        assert_eq!(secs(-1.0), Duration::ZERO);
        assert_eq!(secs(f64::NAN), Duration::ZERO);
        assert_eq!(secs(1.5), Duration::from_millis(1500));
        let _ = deadline_after(Duration::MAX);
    }
}
