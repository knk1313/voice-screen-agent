//! From worker threads to the main thread: a bounded queue and a wake-up.
//!
//! Agent threads never touch AppKit. They push [`MainMsg`]s through a
//! [`Hub`] and then wake the main thread through a waker the main thread
//! installed (on macOS it dispatches a drain onto the main queue). Wake-ups
//! are coalesced: after one wake, further pushes do not wake again until the
//! main thread has drained (the same scheme as `vsa-overlay`).
//!
//! [`TaskEvents`] is the [`Presenter`] for one task: it tags every event with
//! the task's id. [`SwitchPresenter`] is the one presenter a long-lived
//! runtime holds; it forwards to the task that runs now. [`AppConfirmer`]
//! asks the main thread to show a confirmation and waits for the answer.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::oneshot;
use vsa_types::{AgentState, Assessment, Confirmer, OsEvent, ParsedCommand, Presenter};

use crate::errors::StartError;
use crate::state::{AgentEvent, TaskId, TaskOutcome};

/// Most messages waiting at once; the oldest progress message goes first
/// when full. The panel only shows the latest line.
pub const QUEUE_CAP: usize = 256;

/// How long a confirmation waits for an answer. No answer is no.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// Wakes the main thread. Called from whichever thread pushed.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// A question for the user. Answer through `reply`; dropping it is no.
#[derive(Debug)]
pub struct ConfirmRequest {
    /// The task it belongs to.
    pub task: Option<TaskId>,
    /// One line, already cleaned (`vsa_safety::confirmation_prompt`).
    pub prompt: String,
    pub reply: oneshot::Sender<bool>,
}

#[derive(Debug)]
pub enum MainMsg {
    Agent { id: TaskId, event: AgentEvent },
    Confirm(ConfirmRequest),
}

impl MainMsg {
    /// Messages that must never be dropped from a full queue.
    fn is_essential(&self) -> bool {
        match self {
            MainMsg::Confirm(_) => true,
            MainMsg::Agent { event, .. } => matches!(
                event,
                AgentEvent::Started | AgentEvent::Finished(_) | AgentEvent::StartFailed(_)
            ),
        }
    }
}

#[derive(Default)]
struct Shared {
    queue: Mutex<VecDeque<MainMsg>>,
    wake_pending: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, VecDeque<MainMsg>> {
        // push/pop only: a poisoned lock still holds a usable queue.
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn waker(&self) -> MutexGuard<'_, Option<Waker>> {
        self.waker.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The sending side. Cheap to clone; any thread.
#[derive(Clone)]
pub struct Hub {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("queued", &self.shared.queue().len())
            .finish_non_exhaustive()
    }
}

/// The main thread's side.
pub struct MainReceiver {
    shared: Arc<Shared>,
}

pub fn hub() -> (Hub, MainReceiver) {
    let shared = Arc::new(Shared::default());
    (
        Hub {
            shared: Arc::clone(&shared),
        },
        MainReceiver { shared },
    )
}

impl Hub {
    pub fn push(&self, msg: MainMsg) {
        {
            let mut q = self.shared.queue();
            while q.len() >= QUEUE_CAP {
                // Drop the oldest message that may be dropped; if all are
                // essential, the queue grows by this one (they are few).
                match q.iter().position(|m| !m.is_essential()) {
                    Some(i) => {
                        q.remove(i);
                    }
                    None => break,
                }
            }
            q.push_back(msg);
        }
        if self.shared.wake_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let waker = self.shared.waker().clone();
        if let Some(wake) = waker {
            wake();
        }
    }

    /// The presenter and reporter for task `id`.
    pub fn task(&self, id: TaskId) -> TaskEvents {
        TaskEvents {
            id,
            hub: self.clone(),
        }
    }
}

impl MainReceiver {
    /// Every waiting message, oldest first. Re-arms waking first, so a push
    /// after this point wakes again.
    pub fn drain(&self) -> Vec<MainMsg> {
        self.shared.wake_pending.store(false, Ordering::SeqCst);
        self.shared.queue().drain(..).collect()
    }

    /// Install (or remove) the waker. Messages queued before are found by
    /// the next drain.
    pub fn set_waker(&self, waker: Option<Waker>) {
        *self.shared.waker() = waker;
    }
}

/// Events of one task. Implements [`Presenter`]; also reports the start
/// and the end.
#[derive(Clone, Debug)]
pub struct TaskEvents {
    id: TaskId,
    hub: Hub,
}

impl TaskEvents {
    pub fn id(&self) -> TaskId {
        self.id
    }

    fn send(&self, event: AgentEvent) {
        self.hub.push(MainMsg::Agent { id: self.id, event });
    }

    pub fn started(&self) {
        self.send(AgentEvent::Started);
    }

    pub fn finished(&self, outcome: TaskOutcome) {
        self.send(AgentEvent::Finished(outcome));
    }

    pub fn start_failed(&self, err: StartError) {
        self.send(AgentEvent::StartFailed(err));
    }
}

impl Presenter for TaskEvents {
    fn state(&self, state: AgentState, detail: &str) {
        self.send(AgentEvent::State {
            state,
            detail: detail.to_owned(),
        });
    }

    fn say(&self, text: &str) {
        self.send(AgentEvent::Say(text.to_owned()));
    }

    fn command(&self, cmd: &ParsedCommand, verdict: &Assessment, outcome: &vsa_types::ExecOutcome) {
        self.send(AgentEvent::Command {
            line: cmd.line.clone(),
            verdict: verdict.verdict,
            reason: verdict.reason.clone(),
            error: outcome.error.as_ref().map(ToString::to_string),
        });
    }

    fn refused(&self, line: &str, reason: &str) {
        self.send(AgentEvent::Refused {
            line: line.to_owned(),
            reason: reason.to_owned(),
        });
    }

    fn released(&self, _events: &[OsEvent]) {
        self.send(AgentEvent::Released);
    }

    fn pausing(&self, cmd: &ParsedCommand, _reason: &str, seconds: f64) {
        self.send(AgentEvent::Say(format!(
            "Pausing {seconds:.0} s before: {} (Esc cancels)",
            cmd.line
        )));
    }
}

/// A presenter that forwards to the task running now (or to nobody). A
/// runtime is built once with this presenter and reused for many tasks.
#[derive(Debug, Default)]
pub struct SwitchPresenter {
    current: Mutex<Option<TaskEvents>>,
}

impl SwitchPresenter {
    pub fn set(&self, events: Option<TaskEvents>) {
        *self.lock() = events;
    }

    pub fn current_task(&self) -> Option<TaskId> {
        self.lock().as_ref().map(TaskEvents::id)
    }

    fn lock(&self) -> MutexGuard<'_, Option<TaskEvents>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with(&self, f: impl FnOnce(&TaskEvents)) {
        let current = self.lock().clone();
        if let Some(events) = current {
            f(&events);
        }
    }
}

impl Presenter for SwitchPresenter {
    fn state(&self, state: AgentState, detail: &str) {
        self.with(|e| e.state(state, detail));
    }

    fn say(&self, text: &str) {
        self.with(|e| e.say(text));
    }

    fn command(&self, cmd: &ParsedCommand, verdict: &Assessment, outcome: &vsa_types::ExecOutcome) {
        self.with(|e| e.command(cmd, verdict, outcome));
    }

    fn refused(&self, line: &str, reason: &str) {
        self.with(|e| e.refused(line, reason));
    }

    fn released(&self, events: &[OsEvent]) {
        self.with(|e| e.released(events));
    }

    fn pausing(&self, cmd: &ParsedCommand, reason: &str, seconds: f64) {
        self.with(|e| e.pausing(cmd, reason, seconds));
    }
}

/// Asks the user through the main thread (an alert). Defaults to no: on
/// timeout, when the main thread drops the question, and when no one asks.
pub struct AppConfirmer {
    hub: Hub,
    task: Arc<SwitchPresenter>,
    timeout: Duration,
}

impl AppConfirmer {
    /// `task` says which task a question belongs to (the one running now).
    pub fn new(hub: Hub, task: Arc<SwitchPresenter>) -> Self {
        Self {
            hub,
            task,
            timeout: CONFIRM_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[async_trait]
impl Confirmer for AppConfirmer {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool {
        let prompt = crate::text::one_line(
            &vsa_safety::confirmation_prompt(cmd, assessment),
            crate::text::MAX_STATUS_CHARS,
        );
        let (tx, rx) = oneshot::channel();
        self.hub.push(MainMsg::Confirm(ConfirmRequest {
            task: self.task.current_task(),
            prompt,
            reply: tx,
        }));
        matches!(tokio::time::timeout(self.timeout, rx).await, Ok(Ok(true)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use vsa_types::{Command, ExecError, ExecOutcome, Verdict};

    use super::*;

    fn counting_waker(rx: &MainReceiver) -> Arc<AtomicUsize> {
        let count = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&count);
        rx.set_waker(Some(Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        })));
        count
    }

    fn agent_events(msgs: Vec<MainMsg>) -> Vec<(TaskId, AgentEvent)> {
        msgs.into_iter()
            .filter_map(|m| match m {
                MainMsg::Agent { id, event } => Some((id, event)),
                MainMsg::Confirm(_) => None,
            })
            .collect()
    }

    fn cmd(line: &str) -> ParsedCommand {
        ParsedCommand {
            command: Command::Type { text: "x".into() },
            line: line.into(),
            source: None,
            index: 0,
        }
    }

    #[test]
    fn presenter_calls_become_tagged_events_in_order() {
        let (hub, rx) = hub();
        let t = hub.task(7);
        t.started();
        t.state(AgentState::Thinking, "planning");
        t.say("hello");
        let mut outcome = ExecOutcome::noop(None);
        outcome.error = Some(ExecError::StaleTarget("nope".into()));
        t.command(&cmd("click 1 2"), &Assessment::deny("bad"), &outcome);
        t.refused("zzz", "unknown");
        t.released(&[]);
        t.finished(TaskOutcome::stopped());
        let got = agent_events(rx.drain());
        assert_eq!(got.len(), 7);
        assert!(got.iter().all(|(id, _)| *id == 7));
        assert_eq!(got[0].1, AgentEvent::Started);
        match &got[3].1 {
            AgentEvent::Command {
                line,
                verdict,
                reason,
                error,
            } => {
                assert_eq!(line, "click 1 2");
                assert_eq!(*verdict, Verdict::Deny);
                assert_eq!(reason, "bad");
                assert!(error.as_deref().is_some_and(|e| e.contains("nope")));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(got[6].1, AgentEvent::Finished(TaskOutcome::stopped()));
    }

    #[test]
    fn pushes_wake_once_until_drained() {
        let (hub, rx) = hub();
        let wakes = counting_waker(&rx);
        let t = hub.task(1);
        t.say("a");
        t.say("b");
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(rx.drain().len(), 2);
        t.say("c");
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn messages_before_the_waker_are_kept() {
        let (hub, rx) = hub();
        hub.task(1).say("early");
        let wakes = counting_waker(&rx);
        assert_eq!(rx.drain().len(), 1);
        hub.task(1).say("later");
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_full_queue_drops_progress_but_keeps_the_end() {
        let (hub, rx) = hub();
        let t = hub.task(3);
        t.started();
        for i in 0..(QUEUE_CAP * 2) {
            t.say(&i.to_string());
        }
        t.finished(TaskOutcome::stopped());
        let got = agent_events(rx.drain());
        assert!(got.len() <= QUEUE_CAP + 1);
        assert_eq!(got.first().map(|e| &e.1), Some(&AgentEvent::Started));
        assert_eq!(
            got.last().map(|e| &e.1),
            Some(&AgentEvent::Finished(TaskOutcome::stopped()))
        );
    }

    #[test]
    fn many_threads_never_lose_a_message() {
        let (hub, rx) = hub();
        let _wakes = counting_waker(&rx);
        let threads: Vec<_> = (0..4)
            .map(|n| {
                let t = hub.task(n);
                std::thread::spawn(move || {
                    for i in 0..30 {
                        t.say(&i.to_string());
                    }
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().is_ok());
        }
        assert_eq!(rx.drain().len(), 120);
    }

    #[test]
    fn the_switch_presenter_forwards_to_the_current_task_only() {
        let (hub, rx) = hub();
        let switch = SwitchPresenter::default();
        switch.say("nobody");
        switch.set(Some(hub.task(4)));
        assert_eq!(switch.current_task(), Some(4));
        switch.say("four");
        switch.set(Some(hub.task(5)));
        switch.state(AgentState::Working, "");
        switch.set(None);
        switch.say("gone");
        let got = agent_events(rx.drain());
        assert_eq!(
            got,
            vec![
                (4, AgentEvent::Say("four".into())),
                (
                    5,
                    AgentEvent::State {
                        state: AgentState::Working,
                        detail: String::new()
                    }
                ),
            ]
        );
    }

    fn confirm_request(rx: &MainReceiver) -> Option<ConfirmRequest> {
        rx.drain().into_iter().find_map(|m| match m {
            MainMsg::Confirm(c) => Some(c),
            MainMsg::Agent { .. } => None,
        })
    }

    #[tokio::test]
    async fn the_confirmer_returns_the_answer_from_the_main_thread() {
        let (hub, rx) = hub();
        let switch = Arc::new(SwitchPresenter::default());
        switch.set(Some(hub.task(9)));
        let confirmer = AppConfirmer::new(hub.clone(), Arc::clone(&switch));
        let answer = tokio::spawn(async move {
            confirmer
                .confirm(&cmd("press cmd+q"), &Assessment::confirm("quits\nthe app"))
                .await
        });
        let req = loop {
            if let Some(r) = confirm_request(&rx) {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(req.task, Some(9));
        assert!(req.prompt.contains("press cmd+q"));
        assert!(!req.prompt.contains('\n'), "{}", req.prompt);
        assert!(req.reply.send(true).is_ok());
        assert!(matches!(answer.await, Ok(true)));
    }

    #[tokio::test]
    async fn a_dropped_question_is_no() {
        let (hub, rx) = hub();
        let confirmer = AppConfirmer::new(hub, Arc::default());
        let answer = tokio::spawn(async move {
            confirmer
                .confirm(&cmd("x"), &Assessment::confirm("r"))
                .await
        });
        let req = loop {
            if let Some(r) = confirm_request(&rx) {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        drop(req);
        assert!(matches!(answer.await, Ok(false)));
    }

    #[tokio::test(start_paused = true)]
    async fn no_answer_in_time_is_no() {
        let (hub, rx) = hub();
        let confirmer =
            AppConfirmer::new(hub, Arc::default()).with_timeout(Duration::from_secs(60));
        let answer = confirmer
            .confirm(&cmd("x"), &Assessment::confirm("r"))
            .await;
        assert!(!answer);
        // The question was asked (and is still held by the main side).
        assert!(confirm_request(&rx).is_some());
    }
}
