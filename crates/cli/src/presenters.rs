//! What the user sees in the terminal, the fan-out that sends every
//! presentation call to the terminal, the overlay and speech at once, and
//! the speech wrapper that mutes the microphone while the agent talks.
//!
//! The brain reports progress through `Presenter::{turn, command, refused,
//! released}`; nothing here reads log events. Every value that came from a
//! model, an app, a transcript or a command goes through [`shown`]. The
//! wording of an outcome is `vsa_brain::status_text`, shared with the log.

use std::sync::Arc;
use std::time::Duration;

use vsa_brain::status_text;
use vsa_types::{
    AgentState, Assessment, ExecOutcome, GlobalPoint, Ink, OsEvent, ParsedCommand, Presenter,
    Verdict, Via,
};
use vsa_voice::MuteGate;

use crate::term::{Printer, shown};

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

/// The terminal line for a state change.
pub fn state_line(state: AgentState, detail: &str) -> String {
    if detail.is_empty() {
        format!("state: {}", state_name(state))
    } else {
        format!("state: {} ({})", state_name(state), shown(detail))
    }
}

pub fn target_line(at: GlobalPoint, label: &str) -> String {
    if label.is_empty() {
        format!("point at ({:.0}, {:.0})", at.x, at.y)
    } else {
        format!("point at ({:.0}, {:.0}): {}", at.x, at.y, shown(label))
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

/// The terminal text for one command the brain judged and ran (or not):
/// the canonical line, the verdict, what happened, and the input events
/// it would post (dry run) or posted (live). Pauses (`Sleep`) are plan
/// detail and not shown.
pub fn command_text(cmd: &ParsedCommand, verdict: &Assessment, outcome: &ExecOutcome) -> String {
    let line = shown(&cmd.line);
    if verdict.verdict == Verdict::Deny {
        return format!("x denied {line}: {}", shown(&verdict.reason));
    }
    let status = shown(&status_text(verdict, outcome));
    let mut out = format!("> {line}  [{}] {status}", verdict.verdict.name());
    if let Some(r) = verdict.risk {
        out.push_str(&format!(" (risk {r:.2})"));
    }
    let label = if outcome.via == Via::DryRun {
        Some("would post")
    } else if outcome.injected {
        Some("posted")
    } else {
        None
    };
    if let Some(label) = label {
        for e in outcome.events.iter().filter(|e| !e.is_sleep()) {
            out.push_str(&format!("\n    {label}: {}", shown(&e.to_string())));
        }
    }
    out
}

/// The terminal line for held input that was released: `released: cmd,
/// left button`. `None` when nothing was released.
pub fn released_line(events: &[OsEvent]) -> Option<String> {
    let names: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            OsEvent::KeyUp { key, .. } => Some(key.name().to_owned()),
            OsEvent::MouseUp { button, .. } => Some(format!("{button} button")),
            _ => None,
        })
        .collect();
    (!names.is_empty()).then(|| format!("released: {}", shown(&names.join(", "))))
}

/// Prints progress, state changes and `say` lines. Pointing and ink are
/// printed only when asked (guide mode, where they are the answer).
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

impl Presenter for TerminalPresenter {
    fn state(&self, state: AgentState, detail: &str) {
        self.printer.line(&state_line(state, detail));
    }

    fn say(&self, text: &str) {
        self.printer.line(&format!("say: {}", shown(text)));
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

    fn turn(&self, turn: u32, frame_seq: u64) {
        self.printer
            .line(&format!("turn {turn} (frame #{frame_seq})"));
    }

    fn command(&self, cmd: &ParsedCommand, verdict: &Assessment, outcome: &ExecOutcome) {
        self.printer.line(&command_text(cmd, verdict, outcome));
    }

    fn refused(&self, line: &str, reason: &str) {
        self.printer
            .line(&format!("x {}: {}", shown(line), shown(reason)));
    }

    fn released(&self, events: &[OsEvent]) {
        if let Some(line) = released_line(events) {
            self.printer.line(&line);
        }
    }

    fn pausing(&self, cmd: &ParsedCommand, reason: &str, seconds: f64) {
        self.printer.line(&pausing_line(cmd, reason, seconds));
    }
}

/// The terminal line before an auto pause.
pub fn pausing_line(cmd: &ParsedCommand, reason: &str, seconds: f64) -> String {
    format!(
        "pausing {seconds:.1} s before {} ({}): stop or take over now to skip it",
        shown(&cmd.line),
        shown(reason)
    )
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
        self.items.iter().for_each(|p| p.state(state, detail));
    }

    fn say(&self, text: &str) {
        self.items.iter().for_each(|p| p.say(text));
    }

    fn target(&self, at: GlobalPoint, label: &str) {
        self.items.iter().for_each(|p| p.target(at, label));
    }

    fn ink(&self, ink: Ink) {
        self.items.iter().for_each(|p| p.ink(ink.clone()));
    }

    fn clear(&self) {
        self.items.iter().for_each(|p| p.clear());
    }

    fn turn(&self, turn: u32, frame_seq: u64) {
        self.items.iter().for_each(|p| p.turn(turn, frame_seq));
    }

    fn command(&self, cmd: &ParsedCommand, verdict: &Assessment, outcome: &ExecOutcome) {
        self.items
            .iter()
            .for_each(|p| p.command(cmd, verdict, outcome));
    }

    fn refused(&self, line: &str, reason: &str) {
        self.items.iter().for_each(|p| p.refused(line, reason));
    }

    fn released(&self, events: &[OsEvent]) {
        self.items.iter().for_each(|p| p.released(events));
    }

    fn pausing(&self, cmd: &ParsedCommand, reason: &str, seconds: f64) {
        self.items
            .iter()
            .for_each(|p| p.pausing(cmd, reason, seconds));
    }
}

/// How long the microphone stays muted after the agent stops speaking (the
/// room still echoes, and `say` ends a little after its process).
pub const MUTE_TAIL: Duration = Duration::from_millis(300);

/// Speech output that mutes the voice pipeline before it speaks. A task
/// started with [`SpokenWithMute::watch`] opens the gate again once speech
/// has ended and the tail has passed (`MuteGate::unmute_after`, which
/// sleeps while nothing is muted).
pub struct SpokenWithMute {
    speech: Arc<vsa_macos::SpeechPresenter>,
    gate: MuteGate,
}

impl SpokenWithMute {
    pub fn new(speech: Arc<vsa_macos::SpeechPresenter>, gate: MuteGate) -> Self {
        Self { speech, gate }
    }

    /// Unmute after each `say`. Abort the task when the session ends.
    pub fn watch(&self) -> tokio::task::JoinHandle<()> {
        let speech = Arc::clone(&self.speech);
        let gate = self.gate.clone();
        tokio::spawn(async move {
            gate.unmute_after(move || speech.is_speaking(), MUTE_TAIL)
                .await;
        })
    }
}

impl Presenter for SpokenWithMute {
    fn state(&self, state: AgentState, detail: &str) {
        self.speech.state(state, detail);
    }

    fn say(&self, text: &str) {
        self.gate.mute();
        self.speech.say(text);
    }

    fn clear(&self) {
        self.speech.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use vsa_types::{Command, ExecError, Key, Modifiers, OsEvent, Point};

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
        fn turn(&self, turn: u32, seq: u64) {
            self.push(format!("turn {turn} {seq}"));
        }
        fn command(&self, cmd: &ParsedCommand, _v: &Assessment, _o: &ExecOutcome) {
            self.push(format!("command {}", cmd.line));
        }
        fn refused(&self, line: &str, reason: &str) {
            self.push(format!("refused {line} {reason}"));
        }
        fn released(&self, events: &[OsEvent]) {
            self.push(format!("released {}", events.len()));
        }
    }

    fn click() -> ParsedCommand {
        ParsedCommand::canonical(
            Command::Click {
                at: Point::new(10, 20),
                button: vsa_types::MouseButton::Left,
                count: 1,
            },
            0,
        )
    }

    fn key_up(name: &str) -> OsEvent {
        OsEvent::KeyUp {
            key: Key::canonical(name).expect("key"),
            flags: Modifiers::empty(),
        }
    }

    fn events() -> Vec<OsEvent> {
        vec![
            OsEvent::MouseMove {
                at: GlobalPoint::new(10.5, 20.5),
                flags: Modifiers::empty(),
            },
            OsEvent::Sleep { ms: 15 },
            OsEvent::KeyDown {
                key: Key::canonical("a").expect("key"),
                flags: Modifiers::empty(),
            },
        ]
    }

    #[test]
    fn fan_out_reaches_every_presenter_in_order() {
        let a = Arc::new(Spy::default());
        let b = Arc::new(Spy::default());
        let all = Presenters::new().with(a.clone()).with(b.clone());
        all.state(AgentState::Thinking, "turn 1");
        all.say("hi");
        all.turn(2, 7);
        all.command(&click(), &Assessment::allow(), &ExecOutcome::noop(None));
        all.refused("click 1 1", "guide mode never acts");
        all.released(&[key_up("cmd")]);
        let want = vec![
            "state Thinking turn 1".to_owned(),
            "say hi".to_owned(),
            "turn 2 7".to_owned(),
            "command click 10 20 left".to_owned(),
            "refused click 1 1 guide mode never acts".to_owned(),
            "released 1".to_owned(),
        ];
        assert_eq!(a.calls(), want);
        assert_eq!(b.calls(), want);
        Presenters::new().say("nobody listens");
    }

    #[test]
    fn dry_run_commands_show_would_post_without_pauses() {
        let mut v = Assessment::allow();
        v.risk = Some(0.25);
        let outcome = ExecOutcome {
            events: events(),
            posted_t: None,
            injected: false,
            via: Via::DryRun,
            error: None,
        };
        assert_eq!(
            command_text(&click(), &v, &outcome),
            "> click 10 20 left  [allow] ok, simulated (risk 0.25)\n    would post: \
             mouse_move(10.5,20.5)\n    would post: key_down(a)"
        );
    }

    #[test]
    fn live_noop_denied_and_failed_commands() {
        let live = ExecOutcome {
            events: events(),
            posted_t: Some(1.0),
            injected: true,
            via: Via::HidEvents,
            error: None,
        };
        let text = command_text(&click(), &Assessment::allow(), &live);
        assert!(
            text.contains("[allow] ok") && text.contains("posted: key_down(a)"),
            "{text}"
        );
        assert!(!text.contains("sleep"), "{text}");
        let noop = command_text(&click(), &Assessment::allow(), &ExecOutcome::noop(None));
        assert_eq!(noop, "> click 10 20 left  [allow] ok");
        let denied = command_text(
            &click(),
            &Assessment::deny("dangerous \u{1b}[2J"),
            &ExecOutcome::noop(None),
        );
        assert_eq!(denied, "x denied click 10 20 left: dangerous \\u{1b}[2J");
        let failed = command_text(
            &click(),
            &Assessment::confirm("risk 0.8"),
            &ExecOutcome::failed(ExecError::Interrupted),
        );
        // The wording is the brain's (`status_text`), shared with the log.
        let status = status_text(
            &Assessment::confirm("risk 0.8"),
            &ExecOutcome::failed(ExecError::Interrupted),
        );
        assert!(
            failed.starts_with("> click 10 20 left  [confirm] "),
            "{failed}"
        );
        assert!(failed.ends_with(&status), "{failed}");
    }

    #[test]
    fn released_input_is_named() {
        let up = OsEvent::MouseUp {
            at: None,
            button: vsa_types::MouseButton::Left,
            click_state: 1,
            flags: Modifiers::empty(),
        };
        assert_eq!(
            released_line(&[key_up("cmd"), up]).as_deref(),
            Some("released: cmd, left button")
        );
        assert_eq!(released_line(&[OsEvent::Sleep { ms: 1 }]), None);
        assert_eq!(released_line(&[]), None);
    }

    #[test]
    fn untrusted_text_is_escaped_in_every_line() {
        let say = ParsedCommand {
            command: Command::Say { text: "x".into() },
            line: "say \"\u{1b}]0;owned\u{7}\"".into(),
            source: None,
            index: 0,
        };
        let text = command_text(&say, &Assessment::allow(), &ExecOutcome::noop(None));
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(text.contains("\\u{1b}]0;owned\\u{7}"), "{text}");
        assert_eq!(
            state_line(AgentState::Error, "error: model said \u{1b}[2J\nfake"),
            "state: error (error: model said \\u{1b}[2J\\u{a}fake)"
        );
        assert_eq!(
            target_line(GlobalPoint::new(10.4, 20.6), "OK\u{202e}"),
            "point at (10, 21): OK\\u{202e}"
        );
    }

    #[test]
    fn lines() {
        assert_eq!(state_line(AgentState::Done, ""), "state: done");
        assert_eq!(
            ink_line(&Ink::Arrow {
                from: GlobalPoint::new(0.0, 0.0),
                to: GlobalPoint::new(5.0, 6.0)
            }),
            "arrow (0, 0) -> (5, 6)"
        );
    }
}
