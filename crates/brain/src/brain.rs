//! The run loop: turns until done, asked, out of turns or time, or stopped.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout_at};
use vsa_grammar::{ParserConfig, parse_line};
use vsa_types::{
    Activity, AgentState, CommandSink, CoordinateSpace, Decider, ElementSource, EventLog,
    FrameFeed, InterruptFlag, Mode, Parsed, Presenter, Provider, SafetyGate, SessionClock,
    StopFlag, Verdict,
};

use crate::config::{BrainConfig, BrainDeps, CursorFn, FrontmostAppFn};
use crate::decide::{app_check, step_done};
use crate::dispatch::Dispatcher;
use crate::inbox::Inbox;
use crate::result::{RunResult, RunStatus};
use crate::run::{Run, fill_app_responses, settle};
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::turn::{Queued, Step, Turn, read_table, step_turn};
use crate::util::{SinkGuard, deadline_after, secs};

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
    pub cfg: BrainConfig,
    /// The space the planner writes coordinates in.
    pub space: CoordinateSpace,
}

impl Shared {
    pub(crate) fn log(&self, kind: &str, fields: Value) {
        self.log.event(kind, fields);
    }

    /// The kill switch fired or the user took over.
    pub(crate) fn halted(&self) -> bool {
        self.stop.is_stopped() || self.interrupt.is_set()
    }
}

/// The planner loop. One brain serves one session: the task store and the
/// transcript live across runs; everything else is rebuilt per run.
pub struct Brain {
    sh: Arc<Shared>,
    sink: Box<dyn CommandSink>,
    tasks: TaskStore,
    transcript: Vec<String>,
    inbox_tx: mpsc::UnboundedSender<String>,
    inbox_rx: mpsc::UnboundedReceiver<String>,
}

const NO_FRAMES: &str = "no frames captured (Screen Recording permission?)";
const INTERRUPTED: &str = "The user interrupted; re-check the screen before acting.";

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
        } = deps;
        let space = cfg
            .coordinate_space
            .unwrap_or_else(|| provider.coordinate_space());
        let (inbox_tx, inbox_rx) = mpsc::unbounded_channel();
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
                cfg,
                space,
            }),
            sink,
            tasks: TaskStore::new(),
            transcript: Vec::new(),
            inbox_tx,
            inbox_rx,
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

    pub fn tasks_mut(&mut self) -> &mut TaskStore {
        &mut self.tasks
    }

    /// Final transcripts heard so far, oldest first.
    pub fn transcript(&self) -> &[String] {
        &self.transcript
    }

    /// Run a task. Held keys and buttons are released however it ends,
    /// including when this future is dropped.
    pub async fn run(&mut self, task: &str) -> RunResult {
        self.run_task(task, false).await
    }

    /// Run a task that started from a partial transcript: the first final
    /// transcript pushed to the [`Inbox`] that differs replaces it.
    pub async fn run_from_partial(&mut self, task: &str) -> RunResult {
        self.run_task(task, true).await
    }

    async fn run_task(&mut self, task: &str, from_partial: bool) -> RunResult {
        let sh = Arc::clone(&self.sh);
        let Self {
            sink,
            tasks,
            transcript,
            inbox_rx,
            ..
        } = self;
        let mut sink = SinkGuard::new(sink.as_mut(), Arc::clone(&sh.log));
        sh.interrupt.clear();
        if tasks.active().is_none_or(|t| t.title != task) {
            tasks.add(task, true);
        }
        let mut run = Run::new(task, from_partial);
        let mut result = RunResult::new(RunStatus::MaxTurns);
        let deadline = deadline_after(secs(sh.cfg.max_seconds));
        sh.log(
            "run_start",
            json!({
                "task": task,
                "mode": sh.cfg.mode.name(),
                "provider": sh.provider.name(),
                "space": format!("{:?}", sh.space),
            }),
        );
        let first = timeout_at(deadline, sh.feed.wait_first(sh.cfg.first_frame_timeout))
            .await
            .ok()
            .flatten();
        let mut turn = 0;
        if first.is_none() {
            result.fail(RunStatus::Error, NO_FRAMES);
        }
        while first.is_some() {
            if sh.stop.is_stopped() {
                result.set(RunStatus::Stopped, stop_reason(&sh));
                break;
            }
            if turn >= sh.cfg.max_turns {
                break;
            }
            if Instant::now() >= deadline {
                result.status = RunStatus::Timeout;
                break;
            }
            if sh.interrupt.is_set() {
                sink.release();
                wait_for_idle(&sh, deadline).await;
                sh.interrupt.clear();
                run.feedback.push(INTERRUPTED.to_owned());
                continue;
            }
            turn += 1;
            while let Ok(text) = inbox_rx.try_recv() {
                run.heard(&text);
                transcript.push(text);
            }
            let step = timeout_at(
                deadline,
                step_turn(&sh, sink.sink(), tasks, &mut run, transcript, turn),
            )
            .await;
            let end = match step {
                Err(_) => {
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
            if end.stopped && sh.stop.is_stopped() {
                result.set(RunStatus::Stopped, stop_reason(&sh));
                break;
            }
            if sh.cfg.mode == Mode::Guide
                && end.showed
                && (end.done_summary.is_some() || !end.inspected)
            {
                // Answered: the user acts next. Nothing changed on screen,
                // so there is nothing to verify.
                let start = run.said.len().saturating_sub(2);
                let said = run.said.get(start..).unwrap_or(&[]).join(" ");
                let summary = end
                    .done_summary
                    .clone()
                    .or_else(|| (!said.is_empty()).then_some(said))
                    .unwrap_or_else(|| "answered".to_owned());
                result.set(RunStatus::Done, summary);
                break;
            }
            if end.done_summary.is_none() && end.asked {
                let said = run.said.last().cloned().unwrap_or_default();
                sh.log("asked", json!({ "turn": turn, "said": said }));
                result.set(RunStatus::Asked, said);
                break;
            }
            if let Some(summary) = end.done_summary {
                let p = if sh.cfg.verify_done {
                    match timeout_at(deadline, verify_done(&sh, &mut run, &summary)).await {
                        Ok(p) => p,
                        Err(_) => {
                            result.set(RunStatus::Timeout, summary);
                            break;
                        }
                    }
                } else {
                    None
                };
                result.verified_p = p;
                if sh.cfg.verify_done && sh.cfg.mode.acts() && p.is_none() {
                    // The action may have worked: a missing verdict is no
                    // reason to repeat it.
                    result.set(RunStatus::Unverified, summary);
                    result.error =
                        Some("model said done but step_done returned no verdict".to_owned());
                    break;
                }
                if let Some(p) = p
                    && p < sh.cfg.done_threshold
                {
                    let dry = sh.cfg.mode == Mode::DryRun;
                    if !dry && turn < sh.cfg.max_turns {
                        sh.log("not_done", json!({ "turn": turn, "p": p }));
                        run.feedback.push(format!(
                            "Verifier thinks the task is not done yet (p={p:.2}). Check the \
                             screen and continue."
                        ));
                        continue;
                    }
                    let why = if dry {
                        "dry-run: the screen never changes"
                    } else {
                        "no turns left"
                    };
                    result.set(RunStatus::Unverified, summary);
                    result.error = Some(format!(
                        "model said done but step_done p={p:.2} < {:.2} (the latest screenshot \
                         does not show the claimed effect; {why})",
                        sh.cfg.done_threshold
                    ));
                    break;
                }
                result.set(RunStatus::Done, summary);
                break;
            }
            // Let the screen react before the next observation.
            if timeout_at(deadline, settle(&sh, run.last_dispatch_t))
                .await
                .is_err()
            {
                result.status = RunStatus::Timeout;
                break;
            }
        }
        sink.release();
        finish(&sh, run, result, turn)
    }

    /// Instant commands: parse `lines` (pixels) against the newest frame,
    /// gate and run them in order. No model call, no verification.
    pub async fn run_lines(&mut self, lines: &[String]) -> RunResult {
        let sh = Arc::clone(&self.sh);
        let Self { sink, tasks, .. } = self;
        let mut sink = SinkGuard::new(sink.as_mut(), Arc::clone(&sh.log));
        sh.interrupt.clear();
        let task = lines.join("; ");
        let mut run = Run::new(&task, false);
        let mut result = RunResult::new(RunStatus::Done);
        sh.log("instant", json!({ "lines": lines }));
        let frame = match sh.feed.newest() {
            Some(f) => Some(f),
            None => sh.feed.wait_first(sh.cfg.first_frame_timeout).await,
        };
        let Some(frame) = frame else {
            result.fail(RunStatus::Error, NO_FRAMES);
            sink.release();
            return finish(&sh, run, result, 0);
        };
        let table = read_table(&sh, &frame).await;
        let cfg = ParserConfig {
            elements: table.clone(),
            ..ParserConfig::pixels(frame.width, frame.height)
        };
        let mut commands = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            match parse_line(line, i, &cfg) {
                Some(Parsed::Command(cmd)) if !line.contains(['\n', '\r']) => commands.push(cmd),
                Some(Parsed::Rejected(r)) => {
                    result.fail(RunStatus::Error, format!("{:?}: {}", r.raw, r.reason));
                    break;
                }
                _ => {
                    result.fail(RunStatus::Error, format!("{line:?} is not a command"));
                    break;
                }
            }
        }
        if commands.is_empty() && result.error.is_none() {
            result.fail(RunStatus::Error, "no command lines");
        }
        if result.error.is_some() {
            sink.release();
            return finish(&sh, run, result, 0);
        }
        result.commands = u32::try_from(commands.len()).unwrap_or(u32::MAX);
        let now = sh.clock.now();
        let frame_t = frame.t.min(now);
        let mut turn = Turn::new(0, Arc::clone(&frame), table);
        {
            let abort = AtomicBool::new(false);
            let mut dispatcher = Dispatcher {
                sh: &sh,
                sink: sink.sink(),
                tasks,
                run: &mut run,
                turn: &mut turn,
                abort: &abort,
            };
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
        if sh.stop.is_stopped() {
            result.set(RunStatus::Stopped, stop_reason(&sh));
        } else if let Some(problem) = problem {
            result.fail(RunStatus::Error, problem);
        } else if sh.interrupt.is_set() {
            result.fail(RunStatus::Error, "interrupted");
        } else {
            result.set(RunStatus::Done, task);
        }
        sink.release();
        finish(&sh, run, result, 0)
    }
}

fn stop_reason(sh: &Shared) -> String {
    sh.stop.reason().unwrap_or_else(|| "stopped".to_owned())
}

/// After an interrupt: wait until the user has left input alone for
/// `idle_before_resume` (bounded by the run's deadline and the stop flag).
async fn wait_for_idle(sh: &Shared, deadline: Instant) {
    sh.presenter
        .state(AgentState::Paused, "interrupted: waiting for you to finish");
    sh.log("interrupt", json!({}));
    let Some(activity) = sh.activity.as_ref() else {
        return;
    };
    while activity.idle_for() < sh.cfg.idle_before_resume
        && !sh.stop.is_stopped()
        && Instant::now() < deadline
    {
        sleep(Duration::from_millis(100)).await;
    }
}

/// Settle, then ask `step_done` whether `summary` is what the screen shows.
async fn verify_done(sh: &Shared, run: &mut Run, summary: &str) -> Option<f64> {
    // The done turn may have acted: judge the frame that shows it.
    settle(sh, run.last_dispatch_t).await;
    if let Some(why) = app_check(sh, run.opened.as_deref()) {
        sh.log("done_check", json!({ "ok": false, "reason": why }));
        run.feedback.push(format!(
            "You wrote done, but {why}. Check the screen and continue, or say what went wrong."
        ));
        return Some(0.0);
    }
    step_done(sh, &run.task, summary).await
}

fn finish(sh: &Shared, mut run: Run, mut result: RunResult, turns: u32) -> RunResult {
    fill_app_responses(&mut run.timings, sh);
    for t in &run.timings {
        sh.log("timing", t.to_json());
    }
    result.turns = turns;
    sh.log(
        "run_done",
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
