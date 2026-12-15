//! The run loop: turns until done, asked, out of turns or time, or stopped.

use std::future::Future;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};
use vsa_grammar::instant::{self, InstantError, Intent, LastScroll};
use vsa_grammar::{ParserConfig, parse_line};
use vsa_types::{
    Activity, AgentState, CommandSink, CoordinateSpace, Decider, ElementSource, EventLog,
    FrameFeed, InterruptFlag, Mapping, Mode, Parsed, ParsedCommand, Presenter, Provider,
    SafetyGate, SessionClock, SharedFrame, StopFlag, Verdict,
};

use crate::config::{BrainConfig, BrainDeps, CanActFn, CursorFn, FrontmostAppFn, ReceiverFn};
use crate::decide::{app_check, step_done};
use crate::dispatch::Dispatcher;
use crate::inbox::{INBOX_CAP, Inbox};
use crate::log::kinds;
use crate::result::{RunResult, RunStatus};
use crate::run::{Run, fill_app_responses, settle};
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::turn::{Queued, Step, Turn, TurnEnd, read_table, step_turn};
use crate::util::{
    Pauses, ReleaseReport, SinkGuard, cut, deadline_after, halted, push_capped, secs,
    until_deadline,
};

/// What every part of a run reads and nobody mutates.
pub(crate) struct Shared {
    pub provider: Arc<dyn Provider>,
    pub decider: Option<Arc<dyn Decider>>,
    pub feed: Arc<dyn FrameFeed>,
    pub gate: Arc<dyn SafetyGate>,
    pub clock: SessionClock,
    pub stop: StopFlag,
    pub interrupt: InterruptFlag,
    pub presenter: Arc<dyn Presenter>,
    pub log: Arc<dyn EventLog>,
    pub elements: Option<Arc<dyn ElementSource>>,
    pub activity: Option<Arc<dyn Activity>>,
    pub cursor: Option<CursorFn>,
    pub frontmost_app: Option<FrontmostAppFn>,
    pub receiver: Option<ReceiverFn>,
    pub can_act: Option<CanActFn>,
    pub cfg: BrainConfig,
    /// The space the planner writes coordinates in.
    pub space: CoordinateSpace,
    /// Time at confirmation prompts this run (not counted against it).
    pub pauses: Pauses,
    /// The newest decider error this run, for the result when a `done`
    /// could not be verified.
    pub decision_error: Mutex<Option<String>>,
}

impl Shared {
    pub(crate) fn log(&self, kind: &str, fields: Value) {
        self.log.event(kind, fields);
    }

    /// Where released input is reported.
    pub(crate) fn release_report(&self) -> ReleaseReport {
        ReleaseReport {
            log: Arc::clone(&self.log),
            presenter: Arc::clone(&self.presenter),
            live: self.cfg.live,
        }
    }

    /// True when a decider is wired and it looks at the screen.
    pub(crate) fn decider_sees_screen(&self) -> bool {
        self.decider.as_ref().is_some_and(|d| d.sees_screen())
    }

    pub(crate) fn set_decision_error(&self, error: Option<String>) {
        *self
            .decision_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = error;
    }

    fn decision_error(&self) -> Option<String> {
        self.decision_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The kill switch fired or the user took over.
    pub(crate) fn halted(&self) -> bool {
        self.stop.is_stopped() || self.interrupt.is_set()
    }
}

/// `fut`, or `None` when the run is stopped or the user takes over first
/// (the flags are awaited, not polled).
async fn unless_halted<F: Future>(sh: &Shared, fut: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        () = halted(&sh.stop, &sh.interrupt) => None,
        v = fut => Some(v),
    }
}

/// `fut`, or `None` when the run is stopped first.
async fn unless_stopped<F: Future>(sh: &Shared, fut: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        () = sh.stop.stopped() => None,
        v = fut => Some(v),
    }
}

/// The planner loop. One brain serves one session: the task store, the
/// transcript and the last instant scroll live across runs; everything else
/// is rebuilt per run.
pub struct Brain {
    sh: Arc<Shared>,
    sink: Box<dyn CommandSink>,
    tasks: TaskStore,
    transcript: Vec<String>,
    inbox_tx: mpsc::Sender<String>,
    inbox_rx: mpsc::Receiver<String>,
    last_scroll: Option<LastScroll>,
}

const NO_FRAMES: &str = "no frames captured (Screen Recording permission?)";
const INTERRUPTED: &str = "The user interrupted; re-check the screen before acting.";
/// Final transcripts kept for the context (it shows the last 5).
const MAX_TRANSCRIPT: usize = 50;

/// What a run without the model executes.
enum Batch {
    /// Commands the caller built (already parsed). Only tests build
    /// batches by hand; no front end needs it yet.
    #[cfg(test)]
    Commands(Vec<ParsedCommand>),
    /// An instant command, planned against the run's frame.
    Intent(Intent),
}

impl Brain {
    pub fn new(deps: BrainDeps, cfg: BrainConfig) -> Self {
        let BrainDeps {
            provider,
            decider,
            feed,
            sink,
            gate,
            clock,
            stop,
            interrupt,
            presenter,
            log,
            elements,
            activity,
            cursor,
            frontmost_app,
            receiver,
            can_act,
        } = deps;
        let space = cfg
            .coordinate_space
            .unwrap_or_else(|| provider.coordinate_space());
        let (inbox_tx, inbox_rx) = mpsc::channel(INBOX_CAP);
        Self {
            sh: Arc::new(Shared {
                provider,
                decider,
                feed,
                gate,
                clock,
                stop,
                interrupt,
                presenter,
                log,
                elements,
                activity,
                cursor,
                frontmost_app,
                receiver,
                can_act,
                cfg,
                space,
                pauses: Pauses::default(),
                decision_error: Mutex::new(None),
            }),
            sink,
            tasks: TaskStore::new(),
            transcript: Vec::new(),
            inbox_tx,
            inbox_rx,
            last_scroll: None,
        }
    }

    /// Push final transcripts while `run()` is in progress.
    pub fn inbox(&self) -> Inbox {
        Inbox::new(self.inbox_tx.clone())
    }

    pub fn config(&self) -> &BrainConfig {
        &self.sh.cfg
    }

    /// The coordinate space the planner writes.
    pub fn coordinate_space(&self) -> CoordinateSpace {
        self.sh.space
    }

    pub fn tasks(&self) -> &TaskStore {
        &self.tasks
    }

    /// Final transcripts heard so far, oldest first (the newest 50).
    pub fn transcript(&self) -> &[String] {
        &self.transcript
    }

    /// The last scroll that ran in this session ("again" repeats it).
    #[cfg(test)]
    pub(crate) fn last_scroll(&self) -> Option<LastScroll> {
        self.last_scroll
    }

    /// True when `text` is an instant command right now (no model call).
    pub fn is_instant(&self, text: &str) -> bool {
        instant::match_intent(text, self.last_scroll, self.sh.clock.now()).is_some()
    }

    pub(crate) fn stop_flag(&self) -> &StopFlag {
        &self.sh.stop
    }

    pub(crate) fn presenter(&self) -> &dyn Presenter {
        self.sh.presenter.as_ref()
    }

    /// Transcripts pushed to the inbox that no run has read, oldest first.
    pub(crate) fn take_unread(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(text) = self.inbox_rx.try_recv() {
            out.push(text);
        }
        out
    }

    /// Run a task. Held keys and buttons are released however it ends,
    /// including when this future is dropped, and the moment a stop or
    /// interrupt is seen.
    pub async fn run(&mut self, task: &str) -> RunResult {
        self.run_task(task, false).await
    }

    /// Run a task that started from a partial transcript: the first final
    /// transcript pushed to the [`Inbox`] that differs replaces it.
    pub(crate) async fn run_from_partial(&mut self, task: &str) -> RunResult {
        self.run_task(task, true).await
    }

    /// What a typed or spoken request does: an instant command when `text`
    /// is one ([`Brain::run_instant`]), else a planner task ([`Brain::run`]).
    pub async fn run_request(&mut self, text: &str) -> RunResult {
        if let Some(result) = self.run_instant(text).await {
            return result;
        }
        self.run(text).await
    }

    /// Run `text` as an instant command, without the model: `None` when it
    /// is not one (send it to [`Brain::run`]). The brain waits for the first
    /// frame, maps the user's pointer into it (the `cursor` dependency),
    /// plans the command, gates and runs it, and remembers the scroll that
    /// actually ran for "again" and "a little more".
    pub async fn run_instant(&mut self, text: &str) -> Option<RunResult> {
        let now = self.sh.clock.now();
        let intent = instant::match_intent(text, self.last_scroll, now)?;
        Some(self.run_batch(text, Batch::Intent(intent)).await)
    }

    /// Gate and run `commands` in order against the newest frame, without
    /// the model and without verification. Each command is checked again
    /// against that frame (coordinates in it, element ids in its table).
    /// Any denial, failure or interrupt makes the result `Error`. A list
    /// longer than the per-turn limit is refused whole.
    #[cfg(test)]
    pub(crate) async fn run_commands(&mut self, commands: Vec<ParsedCommand>) -> RunResult {
        let label = commands
            .iter()
            .map(|c| c.line.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        self.run_batch(&label, Batch::Commands(commands)).await
    }

    async fn run_task(&mut self, task: &str, from_partial: bool) -> RunResult {
        let sh = Arc::clone(&self.sh);
        let Self {
            sink,
            tasks,
            transcript,
            inbox_rx,
            last_scroll,
            ..
        } = self;
        let mut sink = SinkGuard::new(sink.as_mut(), sh.release_report());
        sh.interrupt.clear();
        sh.pauses.reset();
        sh.set_decision_error(None);
        if tasks.active().is_none_or(|t| t.title != task) {
            tasks.add(task, true);
        }
        let mut run = Run::new(task, from_partial);
        let mut result = RunResult::new(RunStatus::MaxTurns);
        // Time at confirmation prompts moves this deadline (see `Pauses`).
        let deadline = deadline_after(secs(sh.cfg.max_seconds));
        log_start(&sh, task, None);
        let first = unless_stopped(
            &sh,
            until_deadline(
                &sh.pauses,
                deadline,
                sh.feed.wait_first(sh.cfg.first_frame_timeout),
            ),
        )
        .await
        .and_then(Result::ok)
        .flatten();
        let mut turn = 0;
        if first.is_none() {
            result.fail(RunStatus::Error, NO_FRAMES);
        }
        // The last interrupt came from the replan watch, not the user.
        let mut replanned = false;
        while first.is_some() {
            if sh.stop.is_stopped() {
                break;
            }
            if turn >= sh.cfg.max_turns {
                break;
            }
            if sh.pauses.passed(deadline) {
                result.status = RunStatus::Timeout;
                break;
            }
            if sh.interrupt.is_set() {
                sink.release();
                if replanned && sh.cfg.mode == Mode::Background {
                    // A stale plan, not a takeover: in Background mode the
                    // user keeps working, so there is no pause to wait for.
                    sh.log(kinds::INTERRUPT, json!({ "source": "replan" }));
                } else {
                    wait_for_idle(&sh, sh.pauses.moved(deadline)).await;
                    run.feedback(INTERRUPTED);
                }
                replanned = false;
                sh.interrupt.clear();
                continue;
            }
            if let Some(why) = stale_screen(&sh) {
                result.fail(RunStatus::Error, why);
                break;
            }
            turn += 1;
            while let Ok(text) = inbox_rx.try_recv() {
                run.heard(&text);
                push_capped(transcript, text, MAX_TRANSCRIPT);
            }
            let step = until_deadline(
                &sh.pauses,
                deadline,
                step_turn(&sh, sink.sink(), tasks, &mut run, transcript, turn),
            )
            .await;
            let end = match step {
                Err(()) => {
                    result.status = RunStatus::Timeout;
                    break;
                }
                Ok(Step::EarlyDone(p)) => {
                    result.set(
                        RunStatus::Done,
                        format!(
                            "verified complete by step_done (p={p:.2}) without another planner turn"
                        ),
                    );
                    result.verified_p = Some(p);
                    // That planner turn was abandoned before it acted.
                    turn -= 1;
                    break;
                }
                Ok(Step::Played(Err(e))) => {
                    result.fail(RunStatus::Error, e);
                    break;
                }
                Ok(Step::Played(Ok(end))) => end,
            };
            result.commands += end.commands;
            run.turn_mutated = end.mutated;
            replanned = end.replanned;
            if end.stopped && sh.halted() {
                // Stop ends the run below; an interrupt re-plans above.
                sink.release();
                continue;
            }
            match conclude(&sh, &mut run, &mut result, end, turn, deadline).await {
                Next::Finish => break,
                Next::Continue => continue,
                Next::Halted => {
                    sink.release();
                    continue;
                }
                Next::Settle => {}
            }
            // Let the screen react before the next observation.
            match unless_halted(
                &sh,
                until_deadline(&sh.pauses, deadline, settle(&sh, run.last_dispatch_t)),
            )
            .await
            {
                None => sink.release(),
                Some(Err(())) => {
                    result.status = RunStatus::Timeout;
                    break;
                }
                Some(Ok(())) => {}
            }
        }
        sink.release();
        stopped_wins(&sh, &mut result);
        remember_scroll(last_scroll, &run);
        finish(&sh, run, result, turn)
    }

    /// Instant commands and explicit command lists: gate and run in order
    /// on one frame. No model call, no verification.
    async fn run_batch(&mut self, label: &str, batch: Batch) -> RunResult {
        let sh = Arc::clone(&self.sh);
        let Self {
            sink,
            tasks,
            last_scroll,
            ..
        } = self;
        let mut sink = SinkGuard::new(sink.as_mut(), sh.release_report());
        sh.interrupt.clear();
        let mut run = Run::new(label, false);
        let mut result = RunResult::new(RunStatus::Done);
        let lines: Option<Vec<&str>> = match &batch {
            #[cfg(test)]
            Batch::Commands(c) => Some(c.iter().map(|c| c.line.as_str()).collect()),
            Batch::Intent(_) => None,
        };
        log_start(&sh, label, Some(lines.unwrap_or_default()));
        let frame = match sh.feed.newest() {
            Some(f) => Some(f),
            None => unless_stopped(&sh, sh.feed.wait_first(sh.cfg.first_frame_timeout))
                .await
                .flatten(),
        };
        let prepared = match frame {
            None => Err(match batch {
                Batch::Intent(_) => InstantError::NoFrame.to_string(),
                #[cfg(test)]
                Batch::Commands(_) => NO_FRAMES.to_owned(),
            }),
            Some(frame) => match stale_screen(&sh) {
                Some(why) => Err(why),
                None => prepare(&sh, frame, batch).await,
            },
        };
        let (frame, table, commands) = match prepared {
            Ok(p) => p,
            Err(e) => {
                result.fail(RunStatus::Error, e);
                sink.release();
                stopped_wins(&sh, &mut result);
                return finish(&sh, run, result, 0);
            }
        };
        result.commands = u32::try_from(commands.len()).unwrap_or(u32::MAX);
        let now = sh.clock.now();
        let frame_t = frame.t.min(now);
        let mut turn = Turn::new(0, Arc::clone(&frame), table);
        {
            let abort = AtomicBool::new(false);
            let mut dispatcher =
                Dispatcher::new(&sh, sink.sink(), tasks, &mut run, &mut turn, &abort);
            for (i, cmd) in commands.into_iter().enumerate() {
                let index = u32::try_from(i + 1).unwrap_or(u32::MAX);
                let timing = ActionTiming {
                    frame_t,
                    mutating: cmd.command.is_mutating(),
                    ..ActionTiming::at(0, index, cmd.as_written(), now)
                };
                // Assessed in order by the dispatcher, with the lines
                // before it as context.
                dispatcher
                    .dispatch(Queued {
                        cmd,
                        timing,
                        assess: None,
                    })
                    .await;
            }
        }
        let problem = run.timings.iter().find_map(|t| {
            if t.verdict == Some(Verdict::Deny) {
                Some(format!("{}: denied", t.command))
            } else {
                t.error.as_ref().map(|e| format!("{}: {e}", t.command))
            }
        });
        if let Some(problem) = problem {
            result.fail(RunStatus::Error, problem);
        } else if sh.interrupt.is_set() {
            result.fail(RunStatus::Error, "interrupted");
        } else {
            result.set(RunStatus::Done, label);
        }
        sink.release();
        stopped_wins(&sh, &mut result);
        remember_scroll(last_scroll, &run);
        finish(&sh, run, result, 0)
    }
}

/// The frame, its element table and the commands to run on it: an intent
/// is planned at the user's pointer; every command is checked again against
/// this frame. `Err` is a message for the user.
async fn prepare(
    sh: &Shared,
    frame: SharedFrame,
    batch: Batch,
) -> Result<
    (
        SharedFrame,
        Option<Arc<vsa_types::ElementTable>>,
        Vec<ParsedCommand>,
    ),
    String,
> {
    let commands = match batch {
        #[cfg(test)]
        Batch::Commands(c) => c,
        Batch::Intent(intent) => {
            let pointer = sh
                .cursor
                .as_ref()
                .filter(|_| frame.display.is_some())
                .and_then(|f| f())
                .and_then(|g| Mapping::for_frame(&frame).to_shot(g));
            instant::plan(&intent, frame.width, frame.height, pointer).map_err(|e| e.to_string())?
        }
    };
    if commands.is_empty() {
        return Err("no command lines".to_owned());
    }
    let limit = usize::try_from(sh.cfg.max_commands_per_turn).unwrap_or(usize::MAX);
    if commands.len() > limit {
        return Err(format!(
            "{} commands: at most {limit} run at once",
            commands.len()
        ));
    }
    let table = read_table(sh, &frame).await;
    let cfg = ParserConfig {
        elements: table.clone(),
        ..ParserConfig::pixels(frame.width, frame.height)
    };
    let mut checked = Vec::with_capacity(commands.len());
    for (i, cmd) in commands.into_iter().enumerate() {
        match parse_line(&cmd.line, i, &cfg) {
            Some(Parsed::Command(c)) if c.command == cmd.command => checked.push(cmd),
            Some(Parsed::Rejected(r)) => return Err(format!("{:?}: {}", r.raw, r.reason)),
            _ => return Err(format!("{:?} is not a command", cmd.line)),
        }
    }
    Ok((frame, table, checked))
}

fn log_start(sh: &Shared, task: &str, instant_lines: Option<Vec<&str>>) {
    let mut fields = json!({
        "task": task,
        "mode": sh.cfg.mode.name(),
        "live": sh.cfg.live,
        "provider": sh.provider.name(),
        "space": format!("{:?}", sh.space),
    });
    if let (Some(lines), Value::Object(map)) = (instant_lines, &mut fields) {
        map.insert("instant".to_owned(), Value::Bool(true));
        map.insert("lines".to_owned(), json!(lines));
    }
    sh.log(kinds::RUN_START, fields);
}

/// A run that was stopped reports `Stopped`, whatever else happened in the
/// same instant (a verdict, a provider error, a timeout).
fn stopped_wins(sh: &Shared, result: &mut RunResult) {
    if sh.stop.is_stopped() {
        result.set(RunStatus::Stopped, stop_reason(sh));
        result.error = None;
        result.verified_p = None;
    }
}

/// "again" repeats the scroll that actually ran.
fn remember_scroll(last: &mut Option<LastScroll>, run: &Run) {
    if let Some((t, dx, dy)) = run.scrolled {
        *last = Some(LastScroll { t, dx, dy });
    }
}

/// A live run does not plan on a stale screen: when the newest frame (or
/// its last verification) is older than `stale_frame_limit`, the reason to
/// end the run. Age alone decides: a grabber that hangs reports no error.
/// The capture error, when there is one, only explains it.
fn stale_screen(sh: &Shared) -> Option<String> {
    if !sh.cfg.live {
        return None;
    }
    let seen = sh
        .feed
        .newest()
        .map(|f| f.t.max(sh.feed.verified_t().unwrap_or(f.t)));
    let age = seen.map(|t| sh.clock.now() - t);
    if age.is_some_and(|a| a <= sh.cfg.stale_frame_limit.as_secs_f64()) {
        return None;
    }
    let error = sh.feed.last_error();
    sh.log(
        kinds::STALE_SCREEN,
        json!({ "error": error.as_deref().map(|e| cut(e, 300)), "age_s": age }),
    );
    let screen = match age {
        Some(a) => format!("the newest screenshot is {a:.1} s old"),
        None => "there is no screenshot".to_owned(),
    };
    Some(match error {
        Some(e) => format!(
            "screen capture is failing ({}); {screen}, so the agent will not act on it",
            cut(&e, 300)
        ),
        None => format!(
            "screen capture has stopped delivering frames; {screen}, so the agent will not act on it"
        ),
    })
}

fn stop_reason(sh: &Shared) -> String {
    sh.stop.reason().unwrap_or_else(|| "stopped".to_owned())
}

/// After an interrupt: wait until the user has left input alone for
/// `idle_before_resume` (bounded by the run's deadline and the stop flag).
/// Sleeps exactly until the user could have been idle long enough, then
/// checks again: no fixed polling interval.
async fn wait_for_idle(sh: &Shared, deadline: Instant) {
    sh.presenter
        .state(AgentState::Paused, "interrupted: waiting for you to finish");
    sh.log(kinds::INTERRUPT, json!({ "source": "user" }));
    let Some(activity) = sh.activity.as_ref() else {
        return;
    };
    loop {
        let idle = activity.idle_for();
        let Some(left) = sh.cfg.idle_before_resume.checked_sub(idle) else {
            return;
        };
        if left.is_zero() || Instant::now() >= deadline {
            return;
        }
        let wake = Instant::now()
            .checked_add(left)
            .map_or(deadline, |t| t.min(deadline));
        tokio::select! {
            biased;
            () = sh.stop.stopped() => return,
            () = sleep_until(wake) => {}
        }
    }
}

/// What the run loop does after a turn.
enum Next {
    /// The run ends with `result` as it is.
    Finish,
    /// Plan again at once (feedback was added).
    Continue,
    /// Stopped or interrupted while verifying: release, then the loop ends
    /// the run or re-plans.
    Halted,
    /// Nothing ended the run: let the screen settle, then plan again.
    Settle,
}

/// After a turn: a guide answer, a question for the user or `done` ends the
/// run (a `done` is verified first when the run can verify it).
async fn conclude(
    sh: &Shared,
    run: &mut Run,
    result: &mut RunResult,
    end: TurnEnd,
    turn: u32,
    deadline: Instant,
) -> Next {
    if sh.cfg.mode == Mode::Guide && end.showed && (end.done_summary.is_some() || !end.inspected) {
        // Answered: the user acts next. Nothing changed on screen, so there
        // is nothing to verify.
        let start = run.said.len().saturating_sub(2);
        let said = run.said.get(start..).unwrap_or(&[]).join(" ");
        let summary = end
            .done_summary
            .or_else(|| (!said.is_empty()).then_some(said))
            .unwrap_or_else(|| "answered".to_owned());
        result.set(RunStatus::Done, summary);
        return Next::Finish;
    }
    let Some(summary) = end.done_summary else {
        if end.asked {
            let said = run.said.last().cloned().unwrap_or_default();
            sh.log(kinds::ASKED, json!({ "turn": turn, "said": said }));
            result.set(RunStatus::Asked, said);
            return Next::Finish;
        }
        return Next::Settle;
    };
    if !sh.cfg.verify_done {
        result.set(RunStatus::Done, summary);
        return Next::Finish;
    }
    if sh.cfg.acts() && sh.decider.is_some() && !sh.decider_sees_screen() {
        // A decider that cannot see the screen answers `step_done` with a
        // constant: that is no verdict, and a run that acted must not
        // report success on it.
        sh.log(
            kinds::DONE_CHECK,
            json!({ "ok": false, "reason": NO_SEEING_DECIDER }),
        );
        result.set(RunStatus::Unverified, summary);
        result.error = Some(format!("model said done, but {NO_SEEING_DECIDER}"));
        return Next::Finish;
    }
    let verified = unless_halted(
        sh,
        until_deadline(&sh.pauses, deadline, verify_done(sh, run, &summary)),
    )
    .await;
    let p = match verified {
        None => return Next::Halted,
        Some(Err(())) => {
            result.set(RunStatus::Timeout, summary);
            return Next::Finish;
        }
        Some(Ok(p)) => p,
    };
    result.verified_p = p;
    let Some(p) = p else {
        if !sh.cfg.acts() {
            result.set(RunStatus::Done, summary);
            return Next::Finish;
        }
        // The action may have worked: a missing verdict is no reason to
        // repeat it, and no reason to report success either.
        result.set(RunStatus::Unverified, summary);
        result.error = Some(match sh.decision_error() {
            Some(e) => format!("model said done but step_done returned no verdict ({e})"),
            None => "model said done but step_done returned no verdict".to_owned(),
        });
        return Next::Finish;
    };
    if p < sh.cfg.done_threshold {
        let dry = !sh.cfg.live;
        if !dry && turn < sh.cfg.max_turns {
            sh.log(kinds::NOT_DONE, json!({ "turn": turn, "p": p }));
            run.feedback(format!(
                "Verifier thinks the task is not done yet (p={p:.2}). Check the screen and \
                 continue."
            ));
            return Next::Continue;
        }
        let why = if dry {
            "dry-run: the screen never changes"
        } else {
            "no turns left"
        };
        result.set(RunStatus::Unverified, summary);
        result.error = Some(format!(
            "model said done but step_done p={p:.2} < {:.2} (the latest screenshot does not \
             show the claimed effect; {why})",
            sh.cfg.done_threshold
        ));
        return Next::Finish;
    }
    result.set(RunStatus::Done, summary);
    Next::Finish
}

/// Why a `done` is not verified when the decider cannot see.
const NO_SEEING_DECIDER: &str = "no model that can see the screen checked it";

/// Settle, then ask `step_done` whether `summary` is what the screen shows.
/// The turn is over, so a fresh element table may be read (no `#N` of it is
/// pending).
async fn verify_done(sh: &Shared, run: &mut Run, summary: &str) -> Option<f64> {
    // The done turn may have acted: judge the frame that shows it.
    settle(sh, run.last_dispatch_t).await;
    if let Some(why) = app_check(sh, run.opened.as_deref()) {
        sh.log(kinds::DONE_CHECK, json!({ "ok": false, "reason": why }));
        run.feedback(format!(
            "You wrote done, but {why}. Check the screen and continue, or say what went wrong."
        ));
        return Some(0.0);
    }
    let frame = sh.feed.newest()?;
    let table = read_table(sh, &frame).await;
    step_done(sh, &run.task, summary, &frame, table.as_deref()).await
}

fn finish(sh: &Shared, mut run: Run, mut result: RunResult, turns: u32) -> RunResult {
    fill_app_responses(&mut run.timings, sh);
    for t in &run.timings {
        sh.log(kinds::TIMING, t.to_json());
    }
    result.turns = turns;
    sh.log(
        kinds::RUN_DONE,
        json!({
            "status": result.status.name(),
            "summary": result.summary,
            "turns": turns,
            "commands": result.commands,
            "error": result.error,
            "verified_p": result.verified_p,
        }),
    );
    let state = match result.status {
        RunStatus::Done | RunStatus::Asked | RunStatus::Unverified => AgentState::Done,
        RunStatus::MaxTurns | RunStatus::Timeout | RunStatus::Stopped | RunStatus::Error => {
            AgentState::Error
        }
    };
    let detail = match (&result.error, result.summary.is_empty()) {
        (Some(e), _) => format!("{}: {e}", result.status),
        (None, true) => result.status.name().to_owned(),
        (None, false) => format!("{}: {}", result.status, result.summary),
    };
    sh.presenter.state(state, &detail);
    result.timings = run.timings;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fakes::Harness;

    #[test]
    fn stopped_wins_over_any_other_status() {
        let h = Harness::dry(vec![]);
        let brain = h.brain();
        for status in [
            RunStatus::Done,
            RunStatus::Error,
            RunStatus::Timeout,
            RunStatus::Unverified,
        ] {
            let mut r = RunResult::new(status);
            r.error = Some("provider error: connection reset".to_owned());
            r.verified_p = Some(0.9);
            stopped_wins(&brain.sh, &mut r);
            assert_eq!(r.status, status, "not stopped: unchanged");
        }
        h.stop.trigger("Esc pressed twice");
        for status in [RunStatus::Done, RunStatus::Error, RunStatus::Timeout] {
            let mut r = RunResult::new(status);
            r.error = Some("provider error: connection reset".to_owned());
            r.verified_p = Some(0.9);
            stopped_wins(&brain.sh, &mut r);
            assert_eq!(r.status, RunStatus::Stopped);
            assert_eq!(r.summary, "Esc pressed twice");
            assert_eq!((r.error, r.verified_p), (None, None));
        }
    }
}
