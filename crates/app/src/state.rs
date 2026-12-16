//! The app's state machine, free of AppKit: what each UI action and each
//! agent event does, and what the panel and the status item show.
//!
//! The macOS layer feeds events in, carries out the returned [`Effect`]s and
//! renders [`AppModel::view`]. Agent events carry the id of the task they
//! belong to; events of any other task (a late event after a stop) are
//! ignored.

use vsa_brain::RunStatus;
use vsa_types::{AgentState, Verdict};

use crate::errors::{StartError, message};
use crate::text::{MAX_STATUS_CHARS, one_line};

pub type TaskId = u64;

/// Longest task text accepted.
pub const MAX_TASK_CHARS: usize = 2000;

/// How a task ended, as the app needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskOutcome {
    pub status: RunStatus,
    pub summary: String,
    pub error: Option<String>,
}

impl TaskOutcome {
    pub fn stopped() -> Self {
        Self {
            status: RunStatus::Stopped,
            summary: String::new(),
            error: None,
        }
    }
}

/// What the agent reported, already reduced to what the app shows.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    /// The agent is running (after the focus hand-back and the short wait).
    Started,
    State {
        state: AgentState,
        detail: String,
    },
    Say(String),
    Command {
        line: String,
        verdict: Verdict,
        reason: String,
        error: Option<String>,
    },
    Refused {
        line: String,
        reason: String,
    },
    Released,
    Finished(TaskOutcome),
    StartFailed(StartError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// Handing focus back and starting the agent.
    Starting,
    Running,
    Finished,
    Error,
}

/// The status item's look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Idle,
    Running,
    /// Brief, after a task finished well.
    Done,
    /// Until the panel is opened: the task ended without doing the job.
    Attention,
}

/// Work for the macOS layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    ClosePanel,
    /// Hand focus back, wait, start the agent.
    StartTask {
        id: TaskId,
        text: String,
    },
    StopTask {
        id: TaskId,
    },
    /// Call [`AppModel::icon_timer`] with this generation in a few seconds.
    ResetIconLater {
        generation: u64,
    },
    /// Close any confirmation alert (its task is over).
    DismissConfirm,
}

/// Seconds the Done icon stays.
pub const DONE_ICON_SECONDS: f64 = 4.0;

/// What the panel and the status item show.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub phase: Phase,
    pub status_line: String,
    pub stop_visible: bool,
    pub input_enabled: bool,
    pub icon: Icon,
    /// The status item's tooltip.
    pub tooltip: String,
}

#[derive(Debug)]
pub struct AppModel {
    phase: Phase,
    next_id: TaskId,
    current: Option<TaskId>,
    status_line: String,
    stopping: bool,
    last_say: Option<String>,
    icon: Icon,
    icon_generation: u64,
}

impl Default for AppModel {
    fn default() -> Self {
        Self::new()
    }
}

const IDLE_HINT: &str = "Type a task and press Return. Esc stops a running task.";

fn status(text: &str) -> String {
    one_line(text, MAX_STATUS_CHARS)
}

/// The line that says how a task ended.
pub fn outcome_line(outcome: &TaskOutcome, last_say: Option<&str>) -> String {
    let summary = outcome.summary.trim();
    let said = last_say.map(str::trim).filter(|s| !s.is_empty());
    let text = match outcome.status {
        RunStatus::Done => match (summary, said) {
            ("", Some(s)) => format!("Done: {s}"),
            ("", None) => "Done.".to_owned(),
            (s, _) => format!("Done: {s}"),
        },
        RunStatus::Asked => match (said, summary) {
            (Some(s), _) => format!("The agent asks: {s}"),
            (None, "") => "The agent has a question. Type your answer as a new task.".to_owned(),
            (None, s) => format!("The agent asks: {s}"),
        },
        RunStatus::Unverified => {
            if summary.is_empty() {
                "Finished, but it could not confirm the task is done.".to_owned()
            } else {
                format!("Finished, not confirmed: {summary}")
            }
        }
        RunStatus::MaxTurns => {
            "Stopped at the turn limit. Raise Max turns in Settings for longer tasks.".to_owned()
        }
        RunStatus::Timeout => {
            "Stopped at the time limit. Raise Max seconds in Settings for longer tasks.".to_owned()
        }
        RunStatus::Stopped => "Stopped.".to_owned(),
        RunStatus::Error => match outcome.error.as_deref().map(str::trim) {
            Some(e) if !e.is_empty() => format!("Error: {e}"),
            _ if !summary.is_empty() => format!("Error: {summary}"),
            _ => "The task failed.".to_owned(),
        },
    };
    status(&text)
}

fn state_line(state: AgentState, detail: &str) -> String {
    let detail = detail.trim();
    if !detail.is_empty() {
        return status(detail);
    }
    let text = match state {
        AgentState::Idle => "Waiting…",
        AgentState::Listening => "Listening…",
        AgentState::Thinking => "Thinking…",
        AgentState::Working => "Working…",
        AgentState::Paused => "Paused.",
        AgentState::Error => "Something went wrong.",
        AgentState::Done => "Checking the result…",
    };
    text.to_owned()
}

impl AppModel {
    pub fn new() -> Self {
        Self {
            phase: Phase::Idle,
            next_id: 1,
            current: None,
            status_line: IDLE_HINT.to_owned(),
            stopping: false,
            last_say: None,
            icon: Icon::Idle,
            icon_generation: 0,
        }
    }

    #[cfg(test)]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The task that is starting or running.
    pub fn current_task(&self) -> Option<TaskId> {
        self.current
    }

    fn busy(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Running)
    }

    /// Return was pressed in the task field.
    pub fn submit(&mut self, text: &str) -> Vec<Effect> {
        if self.busy() {
            return Vec::new();
        }
        let text = text.trim();
        if text.is_empty() {
            self.status_line = "Type what the agent should do first.".to_owned();
            return Vec::new();
        }
        if text.chars().count() > MAX_TASK_CHARS {
            self.status_line =
                format!("That task is too long (at most {MAX_TASK_CHARS} characters).");
            return Vec::new();
        }
        let id = self.next_id;
        self.next_id += 1;
        self.current = Some(id);
        self.phase = Phase::Starting;
        self.stopping = false;
        self.last_say = None;
        self.status_line = "Starting…".to_owned();
        self.set_icon(Icon::Running);
        vec![
            Effect::ClosePanel,
            Effect::StartTask {
                id,
                text: text.to_owned(),
            },
        ]
    }

    /// The Stop button (or Esc in the panel while a task runs).
    pub fn stop(&mut self) -> Vec<Effect> {
        match (self.busy(), self.current) {
            (true, Some(id)) => {
                self.stopping = true;
                self.status_line = "Stopping…".to_owned();
                vec![Effect::StopTask { id }]
            }
            _ => Vec::new(),
        }
    }

    /// Esc in the panel: stops a task, otherwise closes the panel.
    pub fn escape(&mut self) -> Vec<Effect> {
        if self.busy() {
            self.stop()
        } else {
            vec![Effect::ClosePanel]
        }
    }

    /// The panel was opened: the user has now seen how the last task ended.
    pub fn panel_opened(&mut self) {
        if matches!(self.icon, Icon::Attention | Icon::Done) && !self.busy() {
            self.set_icon(Icon::Idle);
        }
    }

    /// A [`Effect::ResetIconLater`] timer fired.
    pub fn icon_timer(&mut self, generation: u64) {
        if generation == self.icon_generation && self.icon == Icon::Done {
            self.set_icon(Icon::Idle);
        }
    }

    fn set_icon(&mut self, icon: Icon) {
        self.icon = icon;
        self.icon_generation += 1;
    }

    /// An event of task `id`.
    pub fn agent(&mut self, id: TaskId, event: AgentEvent) -> Vec<Effect> {
        if self.current != Some(id) || !self.busy() {
            return Vec::new();
        }
        match event {
            AgentEvent::Started => {
                self.phase = Phase::Running;
                if !self.stopping {
                    self.status_line = "Working…".to_owned();
                }
                Vec::new()
            }
            AgentEvent::Finished(outcome) => self.finish(&outcome),
            AgentEvent::StartFailed(err) => {
                self.phase = Phase::Error;
                self.current = None;
                self.status_line = message(&err);
                self.set_icon(Icon::Attention);
                vec![Effect::DismissConfirm]
            }
            other => {
                self.phase = Phase::Running;
                if self.stopping {
                    return Vec::new();
                }
                if let Some(line) = self.progress_line(other) {
                    self.status_line = line;
                }
                Vec::new()
            }
        }
    }

    fn progress_line(&mut self, event: AgentEvent) -> Option<String> {
        match event {
            AgentEvent::State { state, detail } => Some(state_line(state, &detail)),
            AgentEvent::Say(text) => {
                let text = status(&text);
                if text.is_empty() {
                    return None;
                }
                self.last_say = Some(text.clone());
                Some(status(&format!("Says: {text}")))
            }
            AgentEvent::Command {
                line,
                verdict,
                reason,
                error,
            } => Some(status(&match (verdict, error) {
                (Verdict::Allow, None) => line,
                (Verdict::Allow, Some(e)) => format!("{line}: {e}"),
                (Verdict::Deny, _) if reason.trim().is_empty() => format!("Blocked: {line}"),
                (Verdict::Deny, _) => format!("Blocked: {line} ({reason})"),
                (Verdict::Confirm, _) => format!("Not run: {line}"),
            })),
            AgentEvent::Refused { line, reason } => {
                Some(status(&format!("Skipped: {line} ({reason})")))
            }
            AgentEvent::Released => Some("Released held keys and buttons.".to_owned()),
            AgentEvent::Started | AgentEvent::Finished(_) | AgentEvent::StartFailed(_) => None,
        }
    }

    fn finish(&mut self, outcome: &TaskOutcome) -> Vec<Effect> {
        self.current = None;
        self.stopping = false;
        self.status_line = outcome_line(outcome, self.last_say.as_deref());
        let mut effects = vec![Effect::DismissConfirm];
        match outcome.status {
            RunStatus::Done => {
                self.phase = Phase::Finished;
                self.set_icon(Icon::Done);
                effects.push(Effect::ResetIconLater {
                    generation: self.icon_generation,
                });
            }
            RunStatus::Stopped => {
                self.phase = Phase::Finished;
                self.set_icon(Icon::Idle);
            }
            RunStatus::Error => {
                self.phase = Phase::Error;
                self.set_icon(Icon::Attention);
            }
            RunStatus::Asked | RunStatus::Unverified | RunStatus::MaxTurns | RunStatus::Timeout => {
                self.phase = Phase::Finished;
                self.set_icon(Icon::Attention);
            }
        }
        effects
    }

    pub fn view(&self) -> View {
        let busy = self.busy();
        let tooltip = match self.phase {
            Phase::Idle => "VoiceScreenAgent".to_owned(),
            _ => format!("VoiceScreenAgent: {}", self.status_line),
        };
        View {
            phase: self.phase,
            status_line: self.status_line.clone(),
            stop_visible: busy,
            input_enabled: !busy,
            icon: self.icon,
            tooltip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(m: &mut AppModel, text: &str) -> TaskId {
        let effects = m.submit(text);
        match effects.as_slice() {
            [Effect::ClosePanel, Effect::StartTask { id, text: t }] => {
                assert_eq!(t, text.trim());
                *id
            }
            other => panic!("unexpected effects {other:?}"),
        }
    }

    fn outcome(status: RunStatus, summary: &str) -> TaskOutcome {
        TaskOutcome {
            status,
            summary: summary.into(),
            error: None,
        }
    }

    #[test]
    fn idle_shows_a_hint_and_an_enabled_field() {
        let v = AppModel::new().view();
        assert_eq!(v.phase, Phase::Idle);
        assert!(v.input_enabled && !v.stop_visible);
        assert_eq!(v.icon, Icon::Idle);
        assert!(v.status_line.contains("Return"));
    }

    #[test]
    fn submit_closes_the_panel_and_starts_a_task() {
        let mut m = AppModel::new();
        let id = started(&mut m, "  open the calendar ");
        let v = m.view();
        assert_eq!(v.phase, Phase::Starting);
        assert!(v.stop_visible && !v.input_enabled);
        assert_eq!(v.icon, Icon::Running);
        assert_eq!(m.current_task(), Some(id));
    }

    #[test]
    fn empty_or_too_long_text_does_not_start() {
        let mut m = AppModel::new();
        assert!(m.submit("   ").is_empty());
        assert!(m.view().status_line.contains("Type what"));
        assert!(m.submit(&"x".repeat(MAX_TASK_CHARS + 1)).is_empty());
        assert_eq!(m.phase(), Phase::Idle);
    }

    #[test]
    fn a_second_submit_while_busy_is_ignored() {
        let mut m = AppModel::new();
        let id = started(&mut m, "a");
        assert!(m.submit("b").is_empty());
        m.agent(id, AgentEvent::Started);
        assert!(m.submit("b").is_empty());
        assert_eq!(m.current_task(), Some(id));
    }

    #[test]
    fn progress_events_update_the_status_line() {
        let mut m = AppModel::new();
        let id = started(&mut m, "task");
        m.agent(id, AgentEvent::Started);
        assert_eq!(m.view().phase, Phase::Running);
        assert_eq!(m.view().status_line, "Working…");
        m.agent(
            id,
            AgentEvent::State {
                state: AgentState::Thinking,
                detail: String::new(),
            },
        );
        assert_eq!(m.view().status_line, "Thinking…");
        m.agent(
            id,
            AgentEvent::Command {
                line: "click 10 20".into(),
                verdict: Verdict::Allow,
                reason: String::new(),
                error: None,
            },
        );
        assert_eq!(m.view().status_line, "click 10 20");
        m.agent(
            id,
            AgentEvent::Command {
                line: "type \"rm -rf\"".into(),
                verdict: Verdict::Deny,
                reason: "dangerous".into(),
                error: None,
            },
        );
        assert_eq!(m.view().status_line, "Blocked: type \"rm -rf\" (dangerous)");
        m.agent(
            id,
            AgentEvent::Command {
                line: "press #4".into(),
                verdict: Verdict::Allow,
                reason: String::new(),
                error: Some("element changed".into()),
            },
        );
        assert_eq!(m.view().status_line, "press #4: element changed");
        m.agent(
            id,
            AgentEvent::Refused {
                line: "fly".into(),
                reason: "unknown command".into(),
            },
        );
        assert_eq!(m.view().status_line, "Skipped: fly (unknown command)");
        m.agent(id, AgentEvent::Say("Opening\nCalendar".into()));
        assert_eq!(m.view().status_line, "Says: Opening Calendar");
        m.agent(id, AgentEvent::Released);
        assert!(m.view().status_line.starts_with("Released"));
        assert!(m.view().tooltip.starts_with("VoiceScreenAgent: "));
    }

    #[test]
    fn a_progress_event_before_started_means_running() {
        let mut m = AppModel::new();
        let id = started(&mut m, "task");
        m.agent(id, AgentEvent::Say("hi".into()));
        assert_eq!(m.phase(), Phase::Running);
    }

    #[test]
    fn status_text_from_the_agent_is_cleaned_and_capped() {
        let mut m = AppModel::new();
        let id = started(&mut m, "task");
        m.agent(
            id,
            AgentEvent::Say(format!("\u{1b}[31mred\u{202E} {}", "y".repeat(1000))),
        );
        let line = m.view().status_line;
        assert!(!line.chars().any(char::is_control));
        assert!(line.contains("\\u{1b}") && line.contains("\\u{202e}"));
        assert_eq!(line.chars().count(), MAX_STATUS_CHARS);
    }

    #[test]
    fn stop_while_running_asks_the_runner_and_waits_for_the_end() {
        let mut m = AppModel::new();
        let id = started(&mut m, "task");
        m.agent(id, AgentEvent::Started);
        assert_eq!(m.stop(), vec![Effect::StopTask { id }]);
        assert_eq!(m.view().status_line, "Stopping…");
        assert!(
            m.view().stop_visible,
            "still running until the runner says so"
        );
        m.agent(id, AgentEvent::Say("late".into()));
        assert_eq!(
            m.view().status_line,
            "Stopping…",
            "progress after stop is not shown"
        );
        let fx = m.agent(id, AgentEvent::Finished(TaskOutcome::stopped()));
        assert_eq!(fx, vec![Effect::DismissConfirm]);
        let v = m.view();
        assert_eq!((v.phase, v.icon), (Phase::Finished, Icon::Idle));
        assert_eq!(v.status_line, "Stopped.");
        assert!(v.input_enabled && !v.stop_visible);
    }

    #[test]
    fn stop_while_starting_also_stops() {
        let mut m = AppModel::new();
        let id = started(&mut m, "task");
        assert_eq!(m.stop(), vec![Effect::StopTask { id }]);
        m.agent(id, AgentEvent::Started);
        assert_eq!(m.view().status_line, "Stopping…");
    }

    #[test]
    fn stop_and_escape_when_idle() {
        let mut m = AppModel::new();
        assert!(m.stop().is_empty());
        assert_eq!(m.escape(), vec![Effect::ClosePanel]);
        let id = started(&mut m, "task");
        assert_eq!(m.escape(), vec![Effect::StopTask { id }]);
    }

    #[test]
    fn events_of_another_task_are_ignored() {
        let mut m = AppModel::new();
        let first = started(&mut m, "one");
        m.agent(first, AgentEvent::Finished(outcome(RunStatus::Done, "ok")));
        let second = started(&mut m, "two");
        assert!(
            m.agent(first, AgentEvent::Finished(TaskOutcome::stopped()))
                .is_empty()
        );
        m.agent(first, AgentEvent::Say("old".into()));
        assert_eq!(m.view().status_line, "Starting…");
        assert_eq!(m.current_task(), Some(second));
        assert_ne!(first, second);
    }

    #[test]
    fn done_shows_the_result_and_a_brief_done_icon() {
        let mut m = AppModel::new();
        let id = started(&mut m, "task");
        let fx = m.agent(
            id,
            AgentEvent::Finished(outcome(RunStatus::Done, "Event created")),
        );
        let generation = match fx.as_slice() {
            [
                Effect::DismissConfirm,
                Effect::ResetIconLater { generation },
            ] => *generation,
            other => panic!("unexpected {other:?}"),
        };
        let v = m.view();
        assert_eq!((v.phase, v.icon), (Phase::Finished, Icon::Done));
        assert_eq!(v.status_line, "Done: Event created");
        m.icon_timer(generation.wrapping_sub(1));
        assert_eq!(m.view().icon, Icon::Done, "a stale timer does nothing");
        m.icon_timer(generation);
        assert_eq!(m.view().icon, Icon::Idle);
        assert_eq!(
            m.view().status_line,
            "Done: Event created",
            "the result stays"
        );
    }

    #[test]
    fn a_new_task_outlives_the_old_done_timer() {
        let mut m = AppModel::new();
        let id = started(&mut m, "one");
        let fx = m.agent(id, AgentEvent::Finished(outcome(RunStatus::Done, "")));
        let Some(Effect::ResetIconLater { generation }) = fx.last().cloned() else {
            panic!("no timer");
        };
        started(&mut m, "two");
        m.icon_timer(generation);
        assert_eq!(m.view().icon, Icon::Running);
    }

    #[test]
    fn unfinished_endings_need_attention_until_the_panel_opens() {
        for status in [
            RunStatus::Asked,
            RunStatus::Unverified,
            RunStatus::MaxTurns,
            RunStatus::Timeout,
            RunStatus::Error,
        ] {
            let mut m = AppModel::new();
            let id = started(&mut m, "task");
            m.agent(id, AgentEvent::Finished(outcome(status, "")));
            assert_eq!(m.view().icon, Icon::Attention, "{status}");
            m.panel_opened();
            assert_eq!(m.view().icon, Icon::Idle, "{status}");
            assert!(m.view().input_enabled);
        }
    }

    #[test]
    fn a_start_failure_shows_the_plain_message() {
        let mut m = AppModel::new();
        let id = started(&mut m, "task");
        m.agent(
            id,
            AgentEvent::StartFailed(StartError::MissingKey {
                env: "ANTHROPIC_API_KEY".into(),
            }),
        );
        let v = m.view();
        assert_eq!((v.phase, v.icon), (Phase::Error, Icon::Attention));
        assert!(v.status_line.starts_with("Add your API key in Settings"));
        assert!(v.input_enabled);
        assert_eq!(m.current_task(), None);
    }

    #[test]
    fn outcome_lines_in_plain_words() {
        assert_eq!(outcome_line(&outcome(RunStatus::Done, ""), None), "Done.");
        assert_eq!(
            outcome_line(&outcome(RunStatus::Done, ""), Some("Saved")),
            "Done: Saved"
        );
        assert_eq!(
            outcome_line(
                &outcome(RunStatus::Asked, "summary"),
                Some("Which calendar?")
            ),
            "The agent asks: Which calendar?"
        );
        assert!(outcome_line(&outcome(RunStatus::MaxTurns, ""), None).contains("Max turns"));
        assert!(outcome_line(&outcome(RunStatus::Timeout, ""), None).contains("Max seconds"));
        assert!(outcome_line(&outcome(RunStatus::Unverified, "x"), None).contains("not confirmed"));
        let err = TaskOutcome {
            status: RunStatus::Error,
            summary: String::new(),
            error: Some("model said\nno".into()),
        };
        assert_eq!(outcome_line(&err, None), "Error: model said no");
        assert_eq!(
            outcome_line(&outcome(RunStatus::Error, ""), None),
            "The task failed."
        );
    }

    #[test]
    fn the_say_of_this_task_only_is_used_for_the_result() {
        let mut m = AppModel::new();
        let id = started(&mut m, "one");
        m.agent(id, AgentEvent::Say("first answer".into()));
        m.agent(id, AgentEvent::Finished(outcome(RunStatus::Done, "")));
        let id = started(&mut m, "two");
        m.agent(id, AgentEvent::Finished(outcome(RunStatus::Done, "")));
        assert_eq!(m.view().status_line, "Done.");
    }
}
