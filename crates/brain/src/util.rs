//! Small helpers: task guards, deadlines, and pure command/element logic.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::task::{JoinError, JoinHandle};
use tokio::time::Instant;
use vsa_grammar::{MAX_LABEL_CHARS, format_command, quote};
use vsa_types::{
    Command, CommandSink, Element, ElementTable, EventLog, GlobalPoint, Mapping, ParsedCommand,
    Point,
};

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

/// The run's handle on the sink: releases held keys and buttons however the
/// run ends, including when the run future is dropped.
pub(crate) struct SinkGuard<'a> {
    sink: &'a mut dyn CommandSink,
    log: Arc<dyn EventLog>,
}

impl<'a> SinkGuard<'a> {
    pub(crate) fn new(sink: &'a mut dyn CommandSink, log: Arc<dyn EventLog>) -> Self {
        Self { sink, log }
    }

    pub(crate) fn sink(&mut self) -> &mut dyn CommandSink {
        &mut *self.sink
    }

    /// Release everything held; logs what was released.
    pub(crate) fn release(&mut self) {
        let events = self.sink.release_all();
        if !events.is_empty() {
            let shown: Vec<String> = events.iter().map(ToString::to_string).collect();
            self.log.event("released", json!({ "events": shown }));
        }
    }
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
        line: format_command(&command),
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
    let Command::Press { keys } = cmd else {
        return false;
    };
    let pressed: BTreeSet<&str> = keys.iter().map(|k| k.base_name()).collect();
    GLOBAL_COMBOS
        .iter()
        .any(|combo| combo.iter().copied().collect::<BTreeSet<_>>() == pressed)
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

    #[test]
    fn secs_never_panics() {
        assert_eq!(secs(-1.0), Duration::ZERO);
        assert_eq!(secs(f64::NAN), Duration::ZERO);
        assert_eq!(secs(1.5), Duration::from_millis(1500));
        let _ = deadline_after(Duration::MAX);
    }
}
