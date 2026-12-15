//! What the user sees in the terminal, plus the fan-out that sends every
//! presentation call to the terminal, the overlay and speech at once.

use std::io::Write;
use std::sync::Arc;

use serde_json::Value;
use vsa_types::{AgentState, EventLog, GlobalPoint, Ink, Presenter, SessionClock};

/// Prints lines prefixed with session seconds.
#[derive(Clone, Copy, Debug)]
pub struct Printer {
    clock: SessionClock,
}

impl Printer {
    pub fn new(clock: SessionClock) -> Self {
        Self { clock }
    }

    /// One line (or several, each prefixed) on stdout.
    pub fn line(&self, text: &str) {
        let t = self.clock.now();
        let mut out = std::io::stdout().lock();
        for l in text.lines() {
            // A closed stdout must not take the agent down.
            let _ = writeln!(out, "{}", stamp(t, l));
        }
        let _ = out.flush();
    }
}

/// `[  1.234] text`
pub fn stamp(t: f64, text: &str) -> String {
    format!("[{t:>7.3}] {text}")
}

fn state_name(s: AgentState) -> &'static str {
    match s {
        AgentState::Idle => "idle",
        AgentState::Listening => "listening",
        AgentState::Thinking => "thinking",
        AgentState::Working => "working",
        AgentState::Paused => "paused",
        AgentState::Error => "error",
        AgentState::Done => "done",
    }
}

/// Prints state changes and `say` lines. Pointing and ink are printed only
/// when asked (guide mode, where they are the answer).
pub struct TerminalPresenter {
    printer: Printer,
    show_targets: bool,
}

impl TerminalPresenter {
    pub fn new(printer: Printer, show_targets: bool) -> Self {
        Self {
            printer,
            show_targets,
        }
    }
}

/// The terminal line for a state change.
pub fn state_line(state: AgentState, detail: &str) -> String {
    if detail.is_empty() {
        format!("state: {}", state_name(state))
    } else {
        format!("state: {} ({detail})", state_name(state))
    }
}

pub fn target_line(at: GlobalPoint, label: &str) -> String {
    if label.is_empty() {
        format!("point at ({:.0}, {:.0})", at.x, at.y)
    } else {
        format!("point at ({:.0}, {:.0}): {label}", at.x, at.y)
    }
}

pub fn ink_line(ink: &Ink) -> String {
    match ink {
        Ink::Circle { center, radius } => {
            format!("circle at ({:.0}, {:.0}) r={radius:.0}", center.x, center.y)
        }
        Ink::Arrow { from, to } => format!(
            "arrow ({:.0}, {:.0}) -> ({:.0}, {:.0})",
            from.x, from.y, to.x, to.y
        ),
        Ink::Highlight {
            origin,
            width,
            height,
        } => format!(
            "highlight ({:.0}, {:.0}) {width:.0}x{height:.0}",
            origin.x, origin.y
        ),
    }
}

impl Presenter for TerminalPresenter {
    fn state(&self, state: AgentState, detail: &str) {
        self.printer.line(&state_line(state, detail));
    }

    fn say(&self, text: &str) {
        self.printer.line(&format!("say: {text}"));
    }

    fn target(&self, at: GlobalPoint, label: &str) {
        if self.show_targets {
            self.printer.line(&target_line(at, label));
        }
    }

    fn ink(&self, ink: Ink) {
        if self.show_targets {
            self.printer.line(&ink_line(&ink));
        }
    }

    fn clear(&self) {
        if self.show_targets {
            self.printer.line("clear");
        }
    }
}

/// Sends every call to each presenter in order.
#[derive(Default)]
pub struct Presenters {
    items: Vec<Arc<dyn Presenter>>,
}

impl Presenters {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, p: Arc<dyn Presenter>) -> Self {
        self.items.push(p);
        self
    }
}

impl Presenter for Presenters {
    fn state(&self, state: AgentState, detail: &str) {
        for p in &self.items {
            p.state(state, detail);
        }
    }

    fn say(&self, text: &str) {
        for p in &self.items {
            p.say(text);
        }
    }

    fn target(&self, at: GlobalPoint, label: &str) {
        for p in &self.items {
            p.target(at, label);
        }
    }

    fn ink(&self, ink: Ink) {
        for p in &self.items {
            p.ink(ink.clone());
        }
    }

    fn clear(&self) {
        for p in &self.items {
            p.clear();
        }
    }
}

/// Writes every event to the run log and prints the ones a person follows
/// (turns, commands with their verdicts and OS events, refusals, errors).
pub struct TerminalLog {
    inner: Arc<dyn EventLog>,
    printer: Printer,
}

impl TerminalLog {
    pub fn new(inner: Arc<dyn EventLog>, printer: Printer) -> Self {
        Self { inner, printer }
    }
}

impl EventLog for TerminalLog {
    fn event(&self, kind: &str, fields: Value) {
        if let Some(text) = describe_event(kind, &fields) {
            self.printer.line(&text);
        }
        self.inner.event(kind, fields);
    }
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The terminal text for one brain log event, or `None` for events that
/// are only for the log file.
pub fn describe_event(kind: &str, v: &Value) -> Option<String> {
    match kind {
        "turn" => Some(format!(
            "turn {} (frame #{})",
            v.get("turn").and_then(Value::as_u64).unwrap_or(0),
            v.get("frame_seq").and_then(Value::as_u64).unwrap_or(0)
        )),
        "instant" => {
            let lines: Vec<&str> = v
                .get("lines")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            Some(format!("instant command, no model: {}", lines.join("; ")))
        }
        "command" => {
            let mut out = format!(
                "> {}  [{}] {}",
                s(v, "line"),
                s(v, "verdict"),
                s(v, "status")
            );
            if let Some(r) = v.get("risk").and_then(Value::as_f64) {
                out.push_str(&format!(" (risk {r:.2})"));
            }
            let label = if s(v, "via") == "dry-run" {
                Some("would post")
            } else if v.get("injected").and_then(Value::as_bool) == Some(true) {
                Some("posted")
            } else {
                None
            };
            if let (Some(label), Some(events)) = (label, v.get("events").and_then(Value::as_array))
            {
                for e in events.iter().filter_map(Value::as_str) {
                    out.push_str(&format!("\n    {label}: {e}"));
                }
            }
            Some(out)
        }
        "rejected" => Some(format!("x rejected {:?}: {}", s(v, "raw"), s(v, "reason"))),
        "denied" => Some(format!("x denied {}: {}", s(v, "line"), s(v, "reason"))),
        "guide_refused" => Some(format!(
            "x refused (guide mode never acts): {}",
            s(v, "line")
        )),
        "background_refused" => Some(format!(
            "x refused (system shortcut in background mode): {}",
            s(v, "line")
        )),
        "provider_error" => Some(format!("model error: {}", s(v, "error"))),
        "interrupt" => Some("interrupted by your input; waiting until you stop".to_owned()),
        "released" => {
            let events: Vec<&str> = v
                .get("events")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            Some(format!("released held input: {}", events.join(", ")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct Spy {
        calls: Mutex<Vec<String>>,
    }

    impl Spy {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
        fn push(&self, s: String) {
            if let Ok(mut c) = self.calls.lock() {
                c.push(s);
            }
        }
    }

    impl Presenter for Spy {
        fn state(&self, state: AgentState, detail: &str) {
            self.push(format!("state {state:?} {detail}"));
        }
        fn say(&self, text: &str) {
            self.push(format!("say {text}"));
        }
        fn target(&self, at: GlobalPoint, label: &str) {
            self.push(format!("target {} {} {label}", at.x, at.y));
        }
        fn ink(&self, ink: Ink) {
            self.push(format!("ink {ink:?}"));
        }
        fn clear(&self) {
            self.push("clear".into());
        }
    }

    #[test]
    fn fan_out_reaches_every_presenter_in_order() {
        let a = Arc::new(Spy::default());
        let b = Arc::new(Spy::default());
        let all = Presenters::new().with(a.clone()).with(b.clone());
        all.state(AgentState::Thinking, "turn 1");
        all.say("hi");
        all.target(GlobalPoint::new(1.0, 2.0), "Search");
        all.ink(Ink::Circle {
            center: GlobalPoint::new(0.0, 0.0),
            radius: 3.0,
        });
        all.clear();
        let want = vec![
            "state Thinking turn 1".to_owned(),
            "say hi".to_owned(),
            "target 1 2 Search".to_owned(),
            "ink Circle { center: GlobalPoint { x: 0.0, y: 0.0 }, radius: 3.0 }".to_owned(),
            "clear".to_owned(),
        ];
        assert_eq!(a.calls(), want);
        assert_eq!(b.calls(), want);
    }

    #[test]
    fn empty_fan_out_is_harmless() {
        let none = Presenters::new();
        none.say("nobody listens");
    }

    #[test]
    fn stamps_and_lines() {
        assert_eq!(stamp(1.5, "x"), "[  1.500] x");
        assert_eq!(state_line(AgentState::Done, ""), "state: done");
        assert_eq!(
            state_line(AgentState::Working, "turn 2"),
            "state: working (turn 2)"
        );
        assert_eq!(
            target_line(GlobalPoint::new(10.4, 20.6), "OK"),
            "point at (10, 21): OK"
        );
        assert_eq!(
            ink_line(&Ink::Arrow {
                from: GlobalPoint::new(0.0, 0.0),
                to: GlobalPoint::new(5.0, 6.0)
            }),
            "arrow (0, 0) -> (5, 6)"
        );
    }

    #[test]
    fn dry_run_commands_show_would_post_events() {
        let v = json!({
            "line": "click 10 20 left", "verdict": "allow", "status": "ok, simulated",
            "via": "dry-run", "injected": false, "risk": 0.25,
            "events": ["mouse_move(10.5,20.5)", "mouse_down(10.5,20.5) left"],
        });
        let text = describe_event("command", &v).expect("printed");
        assert_eq!(
            text,
            "> click 10 20 left  [allow] ok, simulated (risk 0.25)\n    would post: \
             mouse_move(10.5,20.5)\n    would post: mouse_down(10.5,20.5) left"
        );
    }

    #[test]
    fn live_commands_show_posted_and_noops_show_nothing() {
        let live = json!({"line": "press return", "verdict": "allow", "status": "ok",
            "via": "hid-events", "injected": true, "events": ["key_down(return)"]});
        assert!(
            describe_event("command", &live)
                .expect("printed")
                .contains("posted: key_down(return)")
        );
        let noop = json!({"line": "say \"hi\"", "verdict": "allow", "status": "ok",
            "via": "noop", "injected": false, "events": []});
        assert_eq!(
            describe_event("command", &noop).as_deref(),
            Some("> say \"hi\"  [allow] ok")
        );
    }

    #[test]
    fn other_events() {
        assert_eq!(
            describe_event("turn", &json!({"turn": 2, "frame_seq": 7})).as_deref(),
            Some("turn 2 (frame #7)")
        );
        assert_eq!(
            describe_event(
                "rejected",
                &json!({"raw": "click 9999 1", "reason": "out of bounds"})
            )
            .as_deref(),
            Some("x rejected \"click 9999 1\": out of bounds")
        );
        assert_eq!(
            describe_event("instant", &json!({"lines": ["scroll 1 2 0 360"]})).as_deref(),
            Some("instant command, no model: scroll 1 2 0 360")
        );
        assert!(describe_event("timing", &json!({})).is_none());
        assert!(describe_event("run_done", &json!({})).is_none());
    }

    #[test]
    fn terminal_log_forwards_everything() {
        #[derive(Default)]
        struct Rec(Mutex<Vec<String>>);
        impl EventLog for Rec {
            fn event(&self, kind: &str, _fields: Value) {
                if let Ok(mut v) = self.0.lock() {
                    v.push(kind.to_owned());
                }
            }
        }
        let rec = Arc::new(Rec::default());
        let log = TerminalLog::new(rec.clone(), Printer::new(SessionClock::new()));
        log.event("timing", json!({}));
        log.event("run_done", json!({}));
        let kinds = rec.0.lock().map(|v| v.clone()).unwrap_or_default();
        assert_eq!(kinds, vec!["timing", "run_done"]);
    }
}
