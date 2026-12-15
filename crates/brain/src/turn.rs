//! One planner turn: build the context, stream the model, and feed each
//! complete line to the dispatcher while the model keeps writing.
//!
//! Two futures run side by side inside the turn (no spawn, so they may
//! borrow): the producer owns the model stream and the line parser, starts
//! a safety assessment for each command the moment its line completes, and
//! queues it; the dispatcher (see `dispatch.rs`) owns the sink and the run
//! state and runs queued commands strictly in order. Dropping the turn drops
//! the stream (cancelling the request) and aborts pending assessments.

use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};
use vsa_grammar::{LineParser, ParserConfig};
use vsa_types::{
    AgentState, Assessment, ChatRequest, Command, CommandSink, ElementTable, Mapping, Mode, Parsed,
    ParsedCommand, Rejected, SharedFrame, TextStream,
};

use crate::brain::Shared;
use crate::decide::{early_done, replan_watch};
use crate::dispatch::Dispatcher;
use crate::prompt::{ContextInput, build_context, system_prompt};
use crate::run::{Run, View, fill_app_responses};
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::util::{AbortOnDrop, cut, describe_element, global_shortcut, snap_point};

pub(crate) const NO_COMMANDS: &str =
    "Your last reply had no valid command lines. Reply with commands only.";
pub(crate) const REPLAN: &str = "The screen changed unexpectedly; re-plan from the new screenshot.";

/// One command on its way to the dispatcher.
pub(crate) struct Queued {
    pub cmd: ParsedCommand,
    pub timing: ActionTiming,
    /// `None` for lines refused before the gate (guide, background).
    pub assess: Option<AbortOnDrop<Assessment>>,
}

pub(crate) enum Item {
    Command(Box<Queued>),
    Rejected(Rejected),
}

/// Per-turn state the dispatcher fills in.
pub(crate) struct Turn {
    pub n: u32,
    pub frame: SharedFrame,
    pub table: Option<Arc<ElementTable>>,
    pub mapping: Mapping,
    /// Verbs this turn dispatched (refused and denied lines included).
    pub verbs: Vec<&'static str>,
    pub mutated: bool,
    pub inspected: bool,
    /// A line that was not refused ran.
    pub showed: bool,
    /// Background: a global shortcut was refused; skip the rest.
    pub refused: bool,
    /// `Working` was reported this turn.
    pub working: bool,
    pub done_summary: Option<String>,
}

impl Turn {
    pub(crate) fn new(n: u32, frame: SharedFrame, table: Option<Arc<ElementTable>>) -> Self {
        Self {
            n,
            mapping: Mapping::for_frame(&frame),
            frame,
            table,
            verbs: Vec::new(),
            mutated: false,
            inspected: false,
            showed: false,
            refused: false,
            working: false,
            done_summary: None,
        }
    }

    /// Only `say` (plus note/task) lines: a question for the user.
    pub(crate) fn asked(&self) -> bool {
        self.verbs.contains(&"say")
            && self
                .verbs
                .iter()
                .all(|v| matches!(*v, "say" | "note" | "task"))
    }
}

/// How a turn ended.
#[derive(Debug)]
pub(crate) struct TurnEnd {
    pub commands: u32,
    /// Stopped early by the stop flag or an interrupt.
    pub stopped: bool,
    pub mutated: bool,
    pub showed: bool,
    pub inspected: bool,
    pub asked: bool,
    pub done_summary: Option<String>,
}

pub(crate) enum Step {
    Played(Result<TurnEnd, String>),
    /// The overlapped `step_done` said the task is complete; the turn was
    /// cancelled before any of its commands ran.
    EarlyDone(f64),
}

/// The element table for `frame`, waiting at most `element_wait`.
pub(crate) async fn read_table(sh: &Shared, frame: &SharedFrame) -> Option<Arc<ElementTable>> {
    let src = sh.elements.as_ref()?;
    let table = timeout(sh.cfg.element_wait, src.table_for(frame))
        .await
        .ok()
        .flatten()?;
    table.fits(frame).then_some(table)
}

/// The gate's context: the target element (as untrusted app text) for
/// element commands, the task, and the last 4 confirmed commands.
pub(crate) fn assess_context(
    cmd: &ParsedCommand,
    table: Option<&ElementTable>,
    task: &str,
    recent: &str,
) -> String {
    let mut ctx = String::new();
    if let Some(el) = cmd
        .command
        .element_id()
        .and_then(|id| table.and_then(|t| t.get(id)))
    {
        ctx.push_str(&format!(
            "Target element (untrusted app text): {}\n",
            describe_element(el, 80)
        ));
    }
    ctx.push_str(&format!("Task: {task}\nRecent: {recent}"));
    ctx
}

/// Start the gate's assessment now; it runs while the model keeps writing.
pub(crate) fn spawn_assess(
    sh: &Shared,
    cmd: &ParsedCommand,
    frame: &SharedFrame,
    context: String,
) -> AbortOnDrop<Assessment> {
    let gate = Arc::clone(&sh.gate);
    let cmd = cmd.clone();
    let frame = Arc::clone(frame);
    AbortOnDrop::spawn(async move { gate.assess(&cmd, Some(frame), &context).await })
}

/// Lines a mode refuses before the gate ever sees them.
pub(crate) fn refused_by_mode(mode: Mode, cmd: &Command) -> bool {
    match mode {
        Mode::Guide => !cmd.allowed_in_guide(),
        Mode::Background => global_shortcut(cmd),
        Mode::Drive => false,
    }
}

/// Resolves once the stop flag or the interrupt flag is set.
async fn halted(sh: &Shared) {
    while !sh.halted() {
        sleep(Duration::from_millis(50)).await;
    }
}

/// What the producer saw of the reply.
struct Produced {
    commands: u32,
    stopped: bool,
    error: Option<String>,
    text: String,
    prose: Vec<String>,
    first_token_t: Option<f64>,
}

/// The stream side of a turn.
struct Producer<'a> {
    sh: &'a Shared,
    frame: SharedFrame,
    table: Option<Arc<ElementTable>>,
    task: String,
    view: watch::Receiver<View>,
    n: u32,
    request_t: f64,
    obs_t: f64,
    tx: mpsc::UnboundedSender<Item>,
    parser: LineParser,
    abort: &'a AtomicBool,
    commands: u32,
    done_queued: bool,
    first_token_t: Option<f64>,
}

impl Producer<'_> {
    async fn run(mut self, mut stream: TextStream) -> Produced {
        let mut text = String::new();
        let mut line_start: Option<f64> = None;
        let mut stopped = false;
        let mut error = None;
        loop {
            let next = tokio::select! {
                biased;
                () = halted(self.sh) => {
                    stopped = true;
                    break;
                }
                item = stream.next() => item,
            };
            match next {
                None => {
                    let parsed = self.parser.flush();
                    let now = self.sh.clock.now();
                    self.handle(parsed, now, line_start);
                    break;
                }
                Some(Err(e)) => {
                    let msg = format!("provider error: {e}");
                    self.sh.log(
                        "provider_error",
                        json!({ "turn": self.n, "error": cut(&e.to_string(), 500) }),
                    );
                    self.abort.store(true, Ordering::SeqCst);
                    error = Some(msg);
                    break;
                }
                Some(Ok(chunk)) => {
                    let now = self.sh.clock.now();
                    if self.sh.halted() {
                        stopped = true;
                        break;
                    }
                    if self.first_token_t.is_none() && !chunk.is_empty() {
                        self.first_token_t = Some(now);
                    }
                    text.push_str(&chunk);
                    if line_start.is_none() && !chunk.trim().is_empty() {
                        line_start = Some(now);
                    }
                    let parsed = self.parser.feed(&chunk);
                    if chunk.contains('\n') {
                        self.handle(parsed, now, line_start);
                        line_start = (!self.parser.pending().trim().is_empty()).then_some(now);
                    }
                }
            }
        }
        // Dropping the stream cancels the request.
        drop(stream);
        let prose = self.parser.prose();
        Produced {
            commands: self.commands,
            stopped,
            error,
            text,
            prose: prose
                .get(prose.len().saturating_sub(5)..)
                .unwrap_or(&[])
                .to_vec(),
            first_token_t: self.first_token_t,
        }
    }

    fn handle(&mut self, parsed: Vec<Parsed>, now: f64, line_start: Option<f64>) {
        for p in parsed {
            if self.done_queued {
                // `done` ends the turn: lines written after it never run.
                let raw = match &p {
                    Parsed::Command(c) => c.as_written().to_owned(),
                    Parsed::Rejected(r) => r.raw.clone(),
                };
                self.sh
                    .log("after_done", json!({ "turn": self.n, "raw": raw }));
                continue;
            }
            match p {
                Parsed::Rejected(r) => {
                    self.sh.log(
                        "rejected",
                        json!({ "turn": self.n, "raw": r.raw, "reason": r.reason }),
                    );
                    let _ = self.tx.send(Item::Rejected(r));
                }
                Parsed::Command(cmd) => self.queue(cmd, now, line_start),
            }
        }
    }

    fn queue(&mut self, cmd: ParsedCommand, now: f64, line_start: Option<f64>) {
        self.commands += 1;
        let cmd = snap_point(cmd, self.table.as_deref());
        let line_start = line_start.unwrap_or(now).min(now);
        let first_token_t = self.first_token_t.map(|t| t.min(line_start));
        let timing = ActionTiming {
            first_token_t,
            line_start_t: line_start,
            line_done_t: now,
            mutating: cmd.command.is_mutating(),
            frame_t: self.obs_t,
            request_t: self.request_t,
            ..ActionTiming::at(self.n, self.commands, cmd.as_written(), self.request_t)
        };
        let assess = if refused_by_mode(self.sh.cfg.mode, &cmd.command) {
            None
        } else {
            let recent = crate::run::Run::recent(&self.view.borrow(), 4);
            let ctx = assess_context(&cmd, self.table.as_deref(), &self.task, &recent);
            Some(spawn_assess(self.sh, &cmd, &self.frame, ctx))
        };
        let is_done = matches!(cmd.command, Command::Done { .. });
        self.sh.log(
            "line",
            json!({ "turn": self.n, "index": self.commands, "line": cmd.line, "written": cmd.as_written() }),
        );
        let _ = self.tx.send(Item::Command(Box::new(Queued {
            cmd,
            timing,
            assess,
        })));
        if is_done {
            self.done_queued = true;
        }
    }
}

/// Run one planner turn. `hold` must become true before the first command
/// is dispatched (an overlapped `step_done` may still end the task).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn play_turn(
    sh: &Shared,
    sink: &mut dyn CommandSink,
    tasks: &mut TaskStore,
    run: &mut Run,
    transcript: &[String],
    n: u32,
    hold: watch::Receiver<bool>,
) -> Result<TurnEnd, String> {
    sh.presenter
        .state(AgentState::Thinking, &format!("turn {n}"));
    let frame = sh
        .feed
        .newest()
        .ok_or_else(|| "no frame to plan on".to_owned())?;
    let table = read_table(sh, &frame).await;
    let request_t = sh.clock.now();
    let obs_t = frame
        .t
        .max(sh.feed.verified_t().unwrap_or(frame.t))
        .min(request_t);
    fill_app_responses(&mut run.timings, sh);

    let cursor = sh
        .cursor
        .as_ref()
        .filter(|_| frame.display.is_some())
        .and_then(|f| f())
        .and_then(|g| Mapping::for_frame(&frame).to_shot(g));
    let active = tasks.active().map(|t| t.id);
    let notes = tasks.notes(active, 10);
    let tasks_summary = tasks.summary();
    let held = sink.held().describe();
    let context = build_context(&ContextInput {
        task: &run.task,
        mode: sh.cfg.mode,
        live: sh.cfg.live,
        space: sh.space,
        frame: &frame,
        turn: n,
        max_turns: sh.cfg.max_turns,
        held: &held,
        confirmed: &run.confirmed,
        feedback: &run.feedback,
        tasks_summary: &tasks_summary,
        notes: &notes,
        transcript,
        cursor,
        elements: table.as_deref(),
    });
    run.feedback.clear();
    let mut images = vec![Arc::clone(&frame)];
    images.append(&mut run.extra_images);
    let system = system_prompt(sh.space, table.is_some(), sh.cfg.mode == Mode::Guide);
    sh.log(
        "turn",
        json!({
            "turn": n,
            "frame_seq": frame.seq,
            "frame_t": frame.t,
            "request_t": request_t,
            "context": context,
            "images": images.len(),
            "elements": table.as_ref().map_or(0, |t| t.elements.len()),
        }),
    );
    let parser = LineParser::new(ParserConfig {
        width: Some(frame.width),
        height: Some(frame.height),
        space: sh.space,
        elements: table.clone(),
    })
    .map_err(|e| e.to_string())?;
    let request = ChatRequest {
        system,
        user: context,
        images,
        max_tokens: sh.cfg.max_tokens,
    };
    let stream = match sh.provider.stream(request).await {
        Ok(s) => s,
        Err(e) => {
            sh.log(
                "provider_error",
                json!({ "turn": n, "error": cut(&e.to_string(), 500) }),
            );
            return Err(format!("provider error: {e}"));
        }
    };

    let mut turn = Turn::new(n, Arc::clone(&frame), table.clone());
    let abort = AtomicBool::new(false);
    let (tx, rx) = mpsc::unbounded_channel();
    let producer = Producer {
        sh,
        frame: Arc::clone(&frame),
        table,
        task: run.task.clone(),
        view: run.view.subscribe(),
        n,
        request_t,
        obs_t,
        tx,
        parser,
        abort: &abort,
        commands: 0,
        done_queued: false,
        first_token_t: None,
    };
    let task = run.task.clone();
    let view = run.view.subscribe();
    let replan = async move {
        if sh.cfg.replan_enabled() {
            replan_watch(sh, frame, request_t, task, view).await;
        } else {
            pending::<()>().await;
        }
    };
    let (produced, replanned) = {
        let dispatcher = Dispatcher {
            sh,
            sink,
            tasks,
            run: &mut *run,
            turn: &mut turn,
            abort: &abort,
        };
        let main = async move {
            let (produced, ()) = tokio::join!(producer.run(stream), dispatcher.drain(rx, hold));
            produced
        };
        tokio::pin!(main);
        let first = tokio::select! {
            biased;
            produced = &mut main => Some(produced),
            () = replan => None,
        };
        match first {
            Some(produced) => (produced, false),
            None => (main.await, true),
        }
    };
    if replanned {
        run.feedback.push(REPLAN.to_owned());
    }
    sh.log(
        "turn_done",
        json!({
            "turn": n,
            "commands": produced.commands,
            "text": produced.text,
            "prose": produced.prose,
            "ttft_ms": produced.first_token_t.map(|t| ((t - request_t) * 10_000.0).round() / 10.0),
            "stopped": produced.stopped,
        }),
    );
    if let Some(e) = produced.error {
        return Err(e);
    }
    if produced.commands == 0 && !produced.stopped {
        run.feedback.push(NO_COMMANDS.to_owned());
    }
    Ok(TurnEnd {
        commands: produced.commands,
        stopped: produced.stopped,
        mutated: turn.mutated,
        showed: turn.showed,
        inspected: turn.inspected,
        asked: turn.asked(),
        done_summary: turn.done_summary,
    })
}

/// One turn, raced against an early `step_done` when the previous turn
/// acted: the planner starts on the same frame while the decider judges
/// it, and the turn's commands wait for the answer.
pub(crate) async fn step_turn(
    sh: &Arc<Shared>,
    sink: &mut dyn CommandSink,
    tasks: &mut TaskStore,
    run: &mut Run,
    transcript: &[String],
    n: u32,
) -> Step {
    let threshold = sh
        .cfg
        .early_done_threshold
        .filter(|_| run.turn_mutated && sh.decider.is_some() && sh.cfg.acts());
    run.turn_mutated = false;
    let Some(threshold) = threshold else {
        let (_hold_tx, hold_rx) = watch::channel(true);
        return Step::Played(play_turn(sh, sink, tasks, run, transcript, n, hold_rx).await);
    };
    let early = early_done(Arc::clone(sh), run.task.clone(), run.opened.clone());
    let (hold_tx, hold_rx) = watch::channel(false);
    let played = play_turn(sh, sink, tasks, run, transcript, n, hold_rx);
    tokio::pin!(early, played);
    // Biased toward the turn: its request goes out at once, overlapping
    // the decider, whatever order the two finish in.
    let first = tokio::select! {
        biased;
        end = &mut played => Err(end),
        p = &mut early => Ok(p),
    };
    let (p, finished) = match first {
        Ok(p) => (p, None),
        Err(end) => (early.await, Some(end)),
    };
    sh.log("early_done_check", json!({ "turn": n, "p": p }));
    if let Some(p) = p
        && p >= threshold
    {
        sh.log("early_done", json!({ "turn": n, "p": p }));
        return Step::EarlyDone(p);
    }
    let _ = hold_tx.send(true);
    Step::Played(match finished {
        Some(end) => end,
        None => played.await,
    })
}
