//! One planner turn: build the context, stream the model, and feed each
//! complete line to the dispatcher while the model keeps writing.
//!
//! Two futures run side by side inside the turn (no spawn, so they may
//! borrow): the producer owns the model stream and the line parser, starts
//! a safety assessment for each command the moment its line completes (up
//! to the first command that acts; after it, commands judged on the screen
//! are assessed by the dispatcher on a fresh frame), and queues it; the dispatcher (see `dispatch.rs`) owns the sink and the run
//! state and runs queued commands strictly in order. Dropping the turn drops
//! the stream (cancelling the request) and aborts pending assessments.
//!
//! The producer waits for the request and for every chunk against the stop
//! and interrupt flags; the dispatcher does the same for its own waits, so
//! a stop or takeover ends the turn (and releases held input) at once.

use std::future::pending;
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use vsa_grammar::{LineParser, ParserConfig};
use vsa_types::{
    AgentState, Assessment, ChatRequest, Command, CommandSink, ElementTable, Mapping, Mode,
    ModelError, Parsed, ParsedCommand, Rejected, SharedFrame, TextStream, quote,
};

use crate::brain::Shared;
use crate::decide::{early_done, replan_watch};
use crate::dispatch::Dispatcher;
use crate::log::kinds;
use crate::prompt::{ContextInput, build_context, system_prompt};
use crate::run::{Run, View, fill_app_responses};
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::util::{Abort, AbortOnDrop, cut, describe_element, global_shortcut, halted, snap_point};

pub(crate) const NO_COMMANDS: &str =
    "Your last reply had no valid command lines. Reply with commands only.";
pub(crate) const REPLAN: &str = "The screen changed unexpectedly; re-plan from the new screenshot.";
/// A line longer than this (no newline yet) ends the reply: the parser's
/// buffer must not grow with a stream that never sends a newline.
pub(crate) const MAX_PENDING_LINE: usize = 16 * 1024;
/// The reply text kept for the log.
const MAX_LOGGED_TEXT: usize = 64 * 1024;
/// Notes shown in the context.
const CONTEXT_NOTES: usize = 5;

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
    /// A line that is never run (after `done`, over the per-turn limit).
    Ignored {
        line: String,
        reason: String,
    },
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
    /// The replan watch interrupted the turn (not the user).
    pub replanned: bool,
}

pub(crate) enum Step {
    Played(Result<TurnEnd, String>),
    /// The overlapped `step_done` said the task is complete; the turn was
    /// cancelled before any of its commands ran.
    EarlyDone(f64),
}

/// The element table for `frame`, waiting at most `element_wait` (and
/// not at all once the run is stopping: the turn then plans nothing).
pub(crate) async fn read_table(sh: &Shared, frame: &SharedFrame) -> Option<Arc<ElementTable>> {
    let src = sh.elements.as_ref()?;
    let read = timeout(sh.cfg.element_wait, src.table_for(frame));
    let table = tokio::select! {
        biased;
        () = halted(&sh.stop, &sh.interrupt) => None,
        t = read => t.ok().flatten(),
    }?;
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

/// What the producer saw of the reply.
struct Produced {
    commands: u32,
    stopped: bool,
    error: Option<String>,
    text: String,
    prose: Vec<String>,
    first_token_t: Option<f64>,
    /// The reply hit the token limit: the unfinished last line, dropped.
    truncated: Option<String>,
    /// Lines past the per-turn limit were ignored.
    over_limit: bool,
    /// A line grew past [`MAX_PENDING_LINE`]; the rest was not read.
    overflow: bool,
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
    abort: &'a Abort,
    commands: u32,
    done_queued: bool,
    over_limit: bool,
    first_token_t: Option<f64>,
    /// A command that acts was queued this turn.
    acted: bool,
}

/// How a provider error ends the producer.
enum StreamEnd {
    /// The stream ended normally: flush the last line.
    Finished,
    /// The reply was cut off at the token limit: drop the unfinished tail.
    Truncated,
}

impl Producer<'_> {
    fn failed(&mut self, e: &ModelError) -> String {
        self.sh.log(
            kinds::PROVIDER_ERROR,
            json!({ "turn": self.n, "error": cut(&e.to_string(), 500) }),
        );
        self.abort.set();
        format!("provider error: {e}")
    }

    async fn run(mut self, request: ChatRequest) -> Produced {
        let mut text = String::new();
        let mut line_start: Option<f64> = None;
        let mut stopped = false;
        let mut error = None;
        let mut truncated = None;
        let mut overflow = false;
        let sh = self.sh;
        // The request itself (response headers can take long) is raced
        // against the flags too.
        let started = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => None,
            r = sh.provider.stream(request) => Some(r),
        };
        let mut stream: TextStream = match started {
            None => {
                stopped = true;
                Box::pin(futures_util::stream::empty())
            }
            Some(Ok(stream)) => stream,
            Some(Err(e)) => {
                error = Some(self.failed(&e));
                Box::pin(futures_util::stream::empty())
            }
        };
        while !stopped && error.is_none() {
            let next = tokio::select! {
                biased;
                () = halted(&sh.stop, &sh.interrupt) => {
                    stopped = true;
                    break;
                }
                // Nothing more of this reply runs: stop reading it.
                () = self.abort.wait() => break,
                item = stream.next() => item,
            };
            let end = match next {
                None => StreamEnd::Finished,
                Some(Err(ModelError::Truncated)) => StreamEnd::Truncated,
                Some(Err(e)) => {
                    error = Some(self.failed(&e));
                    break;
                }
                Some(Ok(chunk)) => {
                    let now = sh.clock.now();
                    if sh.halted() {
                        stopped = true;
                        break;
                    }
                    if self.first_token_t.is_none() && !chunk.is_empty() {
                        self.first_token_t = Some(now);
                    }
                    if text.len() < MAX_LOGGED_TEXT {
                        text.push_str(&cut(&chunk, MAX_LOGGED_TEXT));
                    }
                    if line_start.is_none() && !chunk.trim().is_empty() {
                        line_start = Some(now);
                    }
                    let parsed = self.parser.feed(&chunk);
                    if chunk.contains('\n') {
                        self.handle(parsed, now, line_start);
                        line_start = (!self.parser.pending().trim().is_empty()).then_some(now);
                    }
                    if self.over_limit {
                        // Nothing more of this reply runs: stop reading it.
                        break;
                    }
                    if self.parser.pending().len() > MAX_PENDING_LINE {
                        overflow = true;
                        break;
                    }
                    continue;
                }
            };
            match end {
                StreamEnd::Finished => {
                    let parsed = self.parser.flush();
                    let now = sh.clock.now();
                    self.handle(parsed, now, line_start);
                }
                StreamEnd::Truncated => {
                    // A cut `click 640 80` reads as `click 640 8`: the
                    // unterminated tail never runs.
                    let tail = self.parser.pending().trim().to_owned();
                    sh.log(
                        kinds::TRUNCATED,
                        json!({ "turn": self.n, "tail": cut(&tail, 200) }),
                    );
                    truncated = Some(tail);
                }
            }
            break;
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
            truncated,
            over_limit: self.over_limit,
            overflow,
        }
    }

    /// A line that will never run.
    fn ignore(&mut self, kind: &str, raw: String, reason: &str) {
        self.sh.log(kind, json!({ "turn": self.n, "raw": raw }));
        let _ = self.tx.send(Item::Ignored {
            line: raw,
            reason: reason.to_owned(),
        });
    }

    fn handle(&mut self, parsed: Vec<Parsed>, now: f64, line_start: Option<f64>) {
        for p in parsed {
            let raw = || match &p {
                Parsed::Command(c) => c.as_written().to_owned(),
                Parsed::Rejected(r) => r.raw.clone(),
            };
            if self.done_queued {
                // `done` ends the turn: lines written after it never run.
                let raw = raw();
                self.ignore(kinds::AFTER_DONE, raw, "after done");
                continue;
            }
            if self.over_limit {
                let raw = raw();
                self.ignore(kinds::OVER_LIMIT, raw, "over the per-turn command limit");
                continue;
            }
            match p {
                Parsed::Rejected(r) => {
                    self.sh.log(
                        kinds::REJECTED,
                        json!({ "turn": self.n, "raw": r.raw, "reason": r.reason }),
                    );
                    let _ = self.tx.send(Item::Rejected(r));
                }
                Parsed::Command(cmd) if self.commands >= self.sh.cfg.max_commands_per_turn => {
                    self.over_limit = true;
                    let raw = cmd.as_written().to_owned();
                    self.ignore(kinds::OVER_LIMIT, raw, "over the per-turn command limit");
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
        let refused = refused_by_mode(self.sh.cfg.mode, &cmd.command);
        // Once a command that acts is queued, a command judged on the screen
        // is assessed by the dispatcher on a frame taken after that action
        // ran: starting it now, on the turn's frame, would be wasted.
        let after_action = self.acted
            && self.sh.cfg.acts()
            && self.sh.cfg.asks()
            && cmd.command.judged_on_screen();
        if !refused && cmd.command.is_mutating() {
            self.acted = true;
        }
        let assess = if refused || after_action {
            None
        } else {
            let recent = crate::run::Run::recent(&self.view.borrow(), 4);
            let ctx = assess_context(&cmd, self.table.as_deref(), &self.task, &recent);
            Some(spawn_assess(self.sh, &cmd, &self.frame, ctx))
        };
        let is_done = matches!(cmd.command, Command::Done { .. });
        self.sh.log(
            kinds::LINE,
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

/// The frame a turn plans on and its element table, read once per turn:
/// the planner, the early `step_done` and every `#N` use the same pair.
pub(crate) struct Observed {
    pub frame: SharedFrame,
    pub table: Option<Arc<ElementTable>>,
}

/// Run one planner turn on `seen`. `hold` must become true before the first
/// command is dispatched (an overlapped `step_done` may still end the task).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn play_turn(
    sh: &Shared,
    sink: &mut dyn CommandSink,
    tasks: &mut TaskStore,
    run: &mut Run,
    transcript: &[String],
    n: u32,
    seen: Observed,
    hold: watch::Receiver<bool>,
) -> Result<TurnEnd, String> {
    let Observed { frame, table } = seen;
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
    let notes = tasks.notes(active, CONTEXT_NOTES);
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
        kinds::TURN,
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

    let mut turn = Turn::new(n, Arc::clone(&frame), table.clone());
    let abort = Abort::default();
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
        over_limit: false,
        first_token_t: None,
        acted: false,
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
        let dispatcher = Dispatcher::new(sh, sink, tasks, &mut *run, &mut turn, &abort);
        let main = async move {
            let (produced, ()) = tokio::join!(producer.run(request), dispatcher.drain(rx, hold));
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
        run.feedback(REPLAN);
    }
    if let Some(tail) = &produced.truncated {
        run.feedback(if tail.is_empty() {
            "Your last reply was cut off at the token limit. Write fewer lines per reply."
                .to_owned()
        } else {
            format!(
                "Your last reply was cut off at the token limit; its unfinished last line {} \
                 was not run. Write fewer lines per reply.",
                quote(&cut(tail, 80))
            )
        });
    }
    if produced.over_limit {
        run.feedback(format!(
            "Only the first {} commands of a reply run; the rest of your last reply was \
             ignored. Write fewer commands per turn.",
            sh.cfg.max_commands_per_turn
        ));
    }
    if produced.overflow {
        run.feedback(format!(
            "A line of your last reply was longer than {} bytes; it and the rest of the reply \
             were dropped.",
            MAX_PENDING_LINE
        ));
    }
    sh.log(
        kinds::TURN_DONE,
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
    if produced.commands == 0 && !produced.stopped && produced.truncated.is_none() {
        run.feedback(NO_COMMANDS);
    }
    Ok(TurnEnd {
        commands: produced.commands,
        stopped: produced.stopped,
        mutated: turn.mutated,
        showed: turn.showed,
        inspected: turn.inspected,
        asked: turn.asked(),
        done_summary: turn.done_summary,
        replanned,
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
    sh.presenter
        .state(AgentState::Thinking, &format!("turn {n}"));
    let Some(frame) = sh.feed.newest() else {
        return Step::Played(Err("no frame to plan on".to_owned()));
    };
    sh.presenter.turn(n, frame.seq);
    let table = read_table(sh, &frame).await;
    // A decider that cannot see the screen cannot say the task is done. In
    // `Autonomy::Auto` there is no overlapped call: `done` is verified once.
    let threshold = sh
        .cfg
        .early_done_threshold
        .filter(|_| run.turn_mutated && sh.decider_sees_screen() && sh.cfg.acts() && sh.cfg.asks());
    run.turn_mutated = false;
    let seen = Observed {
        frame: Arc::clone(&frame),
        table: table.clone(),
    };
    let Some(threshold) = threshold else {
        let (_hold_tx, hold_rx) = watch::channel(true);
        return Step::Played(play_turn(sh, sink, tasks, run, transcript, n, seen, hold_rx).await);
    };
    let early = early_done(
        Arc::clone(sh),
        run.task.clone(),
        run.opened.clone(),
        frame,
        table,
    );
    let (hold_tx, hold_rx) = watch::channel(false);
    let played = play_turn(sh, sink, tasks, run, transcript, n, seen, hold_rx);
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
        Err(end) => {
            // The turn ended without waiting (no commands, or a stop or
            // takeover): a stop or takeover must not wait for the decider.
            let p = tokio::select! {
                biased;
                () = halted(&sh.stop, &sh.interrupt) => None,
                p = &mut early => p,
            };
            (p, Some(end))
        }
    };
    sh.log(kinds::EARLY_DONE_CHECK, json!({ "turn": n, "p": p }));
    if let Some(p) = p
        && p >= threshold
    {
        sh.log(kinds::EARLY_DONE, json!({ "turn": n, "p": p }));
        return Step::EarlyDone(p);
    }
    let _ = hold_tx.send(true);
    Step::Played(match finished {
        Some(end) => end,
        None => played.await,
    })
}
