//! Voice routing: what each [`VoiceEvent`] of the voice pipeline does.
//!
//! [`VoiceRouter`] is a pure state machine (no I/O, no time): given an
//! event and whether the brain is busy, it says to start a task, push a
//! transcript into the running task's [`crate::Inbox`], or do nothing.
//! [`run_voice`] is the async driver a front end calls: it connects the
//! pipeline's events to a [`Brain`], one run at a time.
//!
//! Rules, one utterance at a time (an utterance is `Partial`s, at most one
//! `Intent`, then a `Final` or an `Ignored`; a failed transcription may send
//! nothing at all):
//!
//! - An `Intent` while idle starts a planner task from the partial text
//!   (`from_partial`), unless the text is an instant command: those wait
//!   for the whole utterance.
//! - The `Final` of an utterance that started a task goes to that task's
//!   inbox (it upgrades the task); when that task already ended it is
//!   dropped, so the same request never runs twice.
//! - Any other `Final` starts a run when idle (an instant command when it
//!   is one, else a planner task) and goes to the running task's inbox when
//!   busy.
//! - A new `Intent` or an `Ignored` closes the previous utterance, so a
//!   missing final never swallows the next request (safety L8).
//! - Transcripts the running task never read (pushed during its last turn)
//!   are queued and started, oldest first, once it ends. At most
//!   [`MAX_QUEUED`] wait; older ones are dropped.

use std::collections::VecDeque;

use tokio::sync::mpsc;
use vsa_types::{AgentState, VoiceEvent};

use crate::brain::Brain;
use crate::result::RunResult;

/// Requests that can wait for the running task to end.
pub const MAX_QUEUED: usize = 4;

/// What the front end should do with one voice event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceStep {
    /// Start a run. `from_partial`: a planner task from an early intent
    /// (its final transcript follows through the inbox); otherwise try an
    /// instant command first ([`Brain::run_request`]).
    Start { text: String, from_partial: bool },
    /// Push this final transcript into the running task's inbox.
    Inbox(String),
    /// Nothing to run (the event is only shown).
    Nothing,
}

/// The utterance in progress.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Utterance {
    /// No intent seen since the last final.
    #[default]
    Open,
    /// An intent was seen; `started` when it started a task.
    Intent { started: bool },
}

/// Routes voice events to runs. See the module documentation for the rules.
#[derive(Clone, Debug, Default)]
pub struct VoiceRouter {
    utterance: Utterance,
    /// Finals pushed to the inbox as the upgrade of the task they started
    /// (never queued as new requests).
    upgrades: Vec<String>,
    queue: VecDeque<String>,
}

impl VoiceRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Route one event. `busy`: a run is in progress. `is_instant`: whether
    /// a text is an instant command right now ([`Brain::is_instant`]); only
    /// asked while idle.
    pub fn event(
        &mut self,
        ev: &VoiceEvent,
        busy: bool,
        is_instant: impl Fn(&str) -> bool,
    ) -> VoiceStep {
        match ev {
            VoiceEvent::Partial { .. } => VoiceStep::Nothing,
            VoiceEvent::Ignored { .. } => {
                // The utterance ended without a usable final.
                self.utterance = Utterance::Open;
                VoiceStep::Nothing
            }
            VoiceEvent::Intent { text, .. } => {
                // A new utterance: whatever the previous one left open is
                // closed now.
                let start = !busy && !is_instant(text);
                self.utterance = Utterance::Intent { started: start };
                if start {
                    VoiceStep::Start {
                        text: text.clone(),
                        from_partial: true,
                    }
                } else {
                    VoiceStep::Nothing
                }
            }
            VoiceEvent::Final { text } => {
                let started = matches!(
                    std::mem::take(&mut self.utterance),
                    Utterance::Intent { started: true }
                );
                match (started, busy) {
                    (true, true) => {
                        self.upgrades.push(text.clone());
                        VoiceStep::Inbox(text.clone())
                    }
                    // The task this utterance started already ended.
                    (true, false) => VoiceStep::Nothing,
                    (false, true) => VoiceStep::Inbox(text.clone()),
                    (false, false) => VoiceStep::Start {
                        text: text.clone(),
                        from_partial: false,
                    },
                }
            }
        }
    }

    /// A run ended. `unread`: transcripts pushed to its inbox that it never
    /// read; requests among them (not the upgrade of the task's own
    /// utterance) are queued.
    pub fn run_ended(&mut self, unread: Vec<String>) {
        let upgrades = std::mem::take(&mut self.upgrades);
        for text in unread {
            if upgrades.contains(&text) {
                continue;
            }
            if self.queue.len() >= MAX_QUEUED {
                self.queue.pop_front();
            }
            self.queue.push_back(text);
        }
    }

    /// The next queued request to start while idle.
    pub fn next_queued(&mut self) -> Option<VoiceStep> {
        self.queue.pop_front().map(|text| VoiceStep::Start {
            text,
            from_partial: false,
        })
    }
}

/// What [`run_voice`] reports to the front end.
#[derive(Debug)]
pub enum VoiceNotice<'a> {
    /// An event from the pipeline (for display).
    Heard(&'a VoiceEvent),
    /// A run is starting.
    Started { text: &'a str, from_partial: bool },
    /// A run ended.
    Finished(&'a RunResult),
}

/// Drive `brain` from the voice pipeline's events until the event stream
/// ends or the stop flag fires: one run at a time, routed by a
/// [`VoiceRouter`]. While a run is in progress, events keep arriving and
/// final transcripts go to its inbox. Reports `Listening` to the presenter
/// while waiting for speech and `Idle` when it returns.
///
/// Returns the status of the last run, `None` when no request was heard.
/// A stopped run ends the driver.
pub async fn run_voice(
    brain: &mut Brain,
    mut events: mpsc::Receiver<VoiceEvent>,
    mut on: impl FnMut(VoiceNotice<'_>),
) -> Option<crate::RunStatus> {
    let stop = brain.stop_flag().clone();
    let inbox = brain.inbox();
    let mut router = VoiceRouter::new();
    let mut last = None;
    let mut open = true;
    while open && !stop.is_stopped() {
        let step = match router.next_queued() {
            Some(step) => step,
            None => {
                brain.presenter().state(AgentState::Listening, "listening");
                let ev = tokio::select! {
                    biased;
                    () = stop.stopped() => break,
                    ev = events.recv() => ev,
                };
                let Some(ev) = ev else { break };
                on(VoiceNotice::Heard(&ev));
                router.event(&ev, false, |t| brain.is_instant(t))
            }
        };
        let VoiceStep::Start { text, from_partial } = step else {
            continue;
        };
        on(VoiceNotice::Started {
            text: &text,
            from_partial,
        });
        let result = {
            let run = async {
                if from_partial {
                    brain.run_from_partial(&text).await
                } else {
                    brain.run_request(&text).await
                }
            };
            tokio::pin!(run);
            loop {
                tokio::select! {
                    r = &mut run => break r,
                    ev = events.recv(), if open => match ev {
                        Some(ev) => {
                            on(VoiceNotice::Heard(&ev));
                            if let VoiceStep::Inbox(t) = router.event(&ev, true, |_| false) {
                                inbox.push(t);
                            }
                        }
                        None => open = false,
                    },
                }
            }
        };
        router.run_ended(brain.take_unread());
        on(VoiceNotice::Finished(&result));
        last = Some(result.status);
        if result.status == crate::RunStatus::Stopped {
            break;
        }
    }
    brain
        .presenter()
        .state(AgentState::Idle, "voice input ended");
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(t: &str) -> VoiceEvent {
        VoiceEvent::Intent {
            text: t.into(),
            probability: 0.9,
        }
    }
    fn fin(t: &str) -> VoiceEvent {
        VoiceEvent::Final { text: t.into() }
    }
    fn ignored(t: &str) -> VoiceEvent {
        VoiceEvent::Ignored {
            text: t.into(),
            reason: "not addressed".into(),
        }
    }
    fn partial(t: &str) -> VoiceEvent {
        VoiceEvent::Partial { text: t.into() }
    }
    fn instant(t: &str) -> bool {
        t.starts_with("scroll")
    }
    fn start(t: &str, from_partial: bool) -> VoiceStep {
        VoiceStep::Start {
            text: t.into(),
            from_partial,
        }
    }

    #[test]
    fn intent_starts_a_task_and_its_final_upgrades_it() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&partial("open the"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&intent("open the downloads"), false, instant),
            start("open the downloads", true)
        );
        assert_eq!(
            r.event(&fin("open the downloads folder"), true, instant),
            VoiceStep::Inbox("open the downloads folder".into())
        );
        // The run read it: nothing is queued.
        r.run_ended(Vec::new());
        assert_eq!(r.next_queued(), None);
    }

    #[test]
    fn a_final_after_its_task_ended_is_not_run_again() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("open mail"), false, instant),
            start("open mail", true)
        );
        r.run_ended(Vec::new());
        assert_eq!(
            r.event(&fin("open mail"), false, instant),
            VoiceStep::Nothing
        );
        // The next utterance runs normally.
        assert_eq!(
            r.event(&intent("scroll down"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&fin("scroll down"), false, instant),
            start("scroll down", false)
        );
    }

    #[test]
    fn instant_commands_wait_for_the_final() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("scroll down"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&fin("scroll down"), false, instant),
            start("scroll down", false)
        );
    }

    #[test]
    fn s_l8_missing_final_does_not_drop_the_next_instant_command() {
        // The final of an utterance that started a task never comes (its
        // transcription failed and the pipeline sent nothing).
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("open the downloads"), false, instant),
            start("open the downloads", true)
        );
        r.run_ended(Vec::new());
        // The next utterance is an instant command.
        assert_eq!(
            r.event(&intent("scroll down"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&fin("scroll down"), false, instant),
            start("scroll down", false)
        );
        // Same with an `Ignored` for the failed final.
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("open mail"), false, instant),
            start("open mail", true)
        );
        r.run_ended(Vec::new());
        assert_eq!(r.event(&ignored(""), false, instant), VoiceStep::Nothing);
        assert_eq!(
            r.event(&fin("scroll up"), false, instant),
            start("scroll up", false)
        );
    }

    #[test]
    fn busy_finals_go_to_the_inbox_and_unread_requests_are_queued() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&intent("rename the file"), false, instant),
            start("rename the file", true)
        );
        assert_eq!(
            r.event(&fin("rename the file to notes"), true, instant),
            VoiceStep::Inbox("rename the file to notes".into())
        );
        // A second request while busy never starts a run itself.
        assert_eq!(
            r.event(&intent("open safari"), true, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&fin("open safari"), true, instant),
            VoiceStep::Inbox("open safari".into())
        );
        // The run ended before reading either: the upgrade is dropped, the
        // new request is queued.
        r.run_ended(vec![
            "rename the file to notes".into(),
            "open safari".into(),
        ]);
        assert_eq!(r.next_queued(), Some(start("open safari", false)));
        assert_eq!(r.next_queued(), None);
    }

    #[test]
    fn the_queue_is_bounded() {
        let mut r = VoiceRouter::new();
        r.run_ended((0..10).map(|i| format!("r{i}")).collect());
        let mut got = Vec::new();
        while let Some(VoiceStep::Start { text, .. }) = r.next_queued() {
            got.push(text);
        }
        assert_eq!(got, ["r6", "r7", "r8", "r9"]);
    }

    #[test]
    fn partials_and_ignored_never_start_anything() {
        let mut r = VoiceRouter::new();
        assert_eq!(
            r.event(&partial("hello"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&ignored("hello"), false, instant),
            VoiceStep::Nothing
        );
        assert_eq!(
            r.event(&partial("hello"), true, instant),
            VoiceStep::Nothing
        );
    }
}
