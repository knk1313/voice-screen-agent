//! The dispatcher: runs queued commands strictly in order.
//!
//! It owns the sink and the run state for the length of a turn. For each
//! command: skip it when the run is stopping, refuse it when the mode does
//! not allow it, await its (already running) assessment, let the gate
//! finalize it in order (asking the user when needed), check the flags
//! again, then run it: brain commands (say, note, task, inspect, done)
//! here, show commands on the presenter, everything else through the sink.
//!
//! Every wait (the queue, the early-done hold, the assessment, the user's
//! confirmation, the sink) is raced against the stop and interrupt flags.
//! The moment either is seen, held keys and buttons are released; a command
//! the sink is running is cut short (its future is dropped: the executor
//! releases what it pressed) and nothing later runs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use tokio::sync::{mpsc, watch};
use vsa_types::{
    AgentState, Assessment, Command, CommandSink, ExecError, ExecOutcome, Ink, Mode, ParsedCommand,
    Point, SharedFrame, Situation, TaskOp, Verdict, Via,
};

use crate::brain::Shared;
use crate::inspect;
use crate::log::kinds;
use crate::run::{Run, fresh_frame, settle};
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::turn::{Item, Queued, Turn, assess_context, refused_by_mode};
use crate::util::{corner, halted, point_label, pointer_target, release};

/// How a command that was handed to the executor (or would have been, in
/// a dry run) went, in the words the log, the model's context and the
/// terminal use: `ok`, `ok, simulated`, `error: ...`, `cut short: stopped`
/// or `cut short: interrupted`, plus `, would ask user` when a run that is
/// not live could not ask about it.
pub fn status_text(verdict: &Assessment, outcome: &ExecOutcome) -> String {
    let mut status = match (&outcome.error, outcome.via) {
        (Some(e @ (ExecError::Stopped | ExecError::Interrupted)), _) => format!("cut short: {e}"),
        (Some(e), _) => format!("error: {e}"),
        (None, Via::DryRun) => "ok, simulated".to_owned(),
        (None, _) => "ok".to_owned(),
    };
    if verdict.verdict == Verdict::Confirm {
        status.push_str(", would ask user");
    }
    status
}

pub(crate) struct Dispatcher<'a> {
    sh: &'a Shared,
    sink: &'a mut dyn CommandSink,
    tasks: &'a mut TaskStore,
    run: &'a mut Run,
    turn: &'a mut Turn,
    /// Set by the producer when the reply failed: pending commands are
    /// dropped.
    abort: &'a AtomicBool,
    /// A stop or interrupt was seen and held input was released.
    halt_seen: bool,
}

fn noop() -> ExecOutcome {
    ExecOutcome::noop(None)
}

fn overlay() -> ExecOutcome {
    ExecOutcome {
        via: Via::Overlay,
        ..noop()
    }
}

enum Refusal {
    Guide,
    Background,
}

impl<'a> Dispatcher<'a> {
    pub(crate) fn new(
        sh: &'a Shared,
        sink: &'a mut dyn CommandSink,
        tasks: &'a mut TaskStore,
        run: &'a mut Run,
        turn: &'a mut Turn,
        abort: &'a AtomicBool,
    ) -> Self {
        Self {
            sh,
            sink,
            tasks,
            run,
            turn,
            abort,
            halt_seen: false,
        }
    }

    /// Dispatch everything the producer queues, in order. Commands wait for
    /// `hold` to become true first. Held input is released as soon as a
    /// stop or interrupt is seen, even while waiting for the next line.
    pub(crate) async fn drain(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Item>,
        mut hold: watch::Receiver<bool>,
    ) {
        loop {
            let watching = !self.halt_seen;
            let item = tokio::select! {
                biased;
                () = halted(&self.sh.stop, &self.sh.interrupt), if watching => {
                    self.on_halt();
                    continue;
                }
                item = rx.recv() => item,
            };
            let Some(item) = item else { break };
            match item {
                Item::Rejected(r) => {
                    self.sh.presenter.refused(&r.raw, &r.reason);
                    self.run
                        .feedback(format!("rejected {:?}: {}", r.raw, r.reason));
                }
                Item::Ignored { line, reason } => self.sh.presenter.refused(&line, &reason),
                Item::Command(q) => {
                    let released = *hold.borrow();
                    if !released && !self.sh.halted() {
                        tokio::select! {
                            biased;
                            () = halted(&self.sh.stop, &self.sh.interrupt) => self.on_halt(),
                            // A closed channel means nobody holds us back.
                            _ = hold.wait_for(|released| *released) => {}
                        }
                    }
                    self.dispatch(*q).await;
                }
            }
        }
    }

    /// A stop or interrupt was seen: release held input now, not when the
    /// turn unwinds.
    fn on_halt(&mut self) {
        self.halt_seen = true;
        release(&mut *self.sink, &self.sh.release_report());
    }

    fn halt_reason(&self) -> &'static str {
        if self.sh.stop.is_stopped() {
            "stopped"
        } else {
            "interrupted"
        }
    }

    /// The run is stopping: this command does not run.
    fn skip(&mut self, cmd: &ParsedCommand, written: &str) {
        self.on_halt();
        let reason = format!("skipped: {}", self.halt_reason());
        self.run.confirm(format!("{written} ({reason})"));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason }),
        );
        self.sh.presenter.refused(written, &reason);
    }

    fn refusal(&self, cmd: &Command) -> Option<Refusal> {
        match self.sh.cfg.mode {
            Mode::Guide if refused_by_mode(Mode::Guide, cmd) => Some(Refusal::Guide),
            Mode::Background if self.turn.refused || refused_by_mode(Mode::Background, cmd) => {
                Some(Refusal::Background)
            }
            _ => None,
        }
    }

    fn finish(&mut self, timing: ActionTiming) {
        self.run.timings.push(timing);
    }

    pub(crate) async fn dispatch(&mut self, q: Queued) {
        let Queued {
            cmd,
            mut timing,
            assess,
        } = q;
        let written = cmd.as_written().to_owned();
        if self.abort.load(Ordering::SeqCst) {
            return;
        }
        if self.sh.halted() {
            self.skip(&cmd, &written);
            return;
        }
        self.turn.verbs.push(cmd.command.verb());
        if let Some(refusal) = self.refusal(&cmd.command) {
            drop(assess);
            self.refuse(refusal, &written, timing);
            return;
        }
        self.turn.showed = true;
        if matches!(cmd.command, Command::Inspect { .. }) {
            self.turn.inspected = true;
        }
        if !self.turn.working {
            self.turn.working = true;
            self.sh
                .presenter
                .state(AgentState::Working, &format!("turn {}", self.turn.n));
        }

        let sh = self.sh;
        // Once this reply has acted, a command judged on the screen is judged
        // on a frame that shows the result: wait for the screen to settle and
        // take the newest frame. The assessment started while the model was
        // writing (on the turn's frame) is dropped.
        let (assess, judged) = if self.judged_after_action(&cmd.command) {
            drop(assess);
            let settled = tokio::select! {
                biased;
                () = halted(&sh.stop, &sh.interrupt) => None,
                () = settle(sh, self.run.last_dispatch_t) => Some(sh.feed.newest()),
            };
            let Some(newest) = settled else {
                self.skip(&cmd, &written);
                return;
            };
            let newest = newest.unwrap_or_else(|| Arc::clone(&self.turn.frame));
            let same_space = newest.width == self.turn.frame.width
                && newest.height == self.turn.frame.height
                && newest.display == self.turn.frame.display;
            if !same_space {
                self.drop_rest(
                    &cmd,
                    &written,
                    "the screen changed size or moved to another display",
                    timing,
                );
                return;
            }
            (None, newest)
        } else {
            (assess, Arc::clone(&self.turn.frame))
        };
        let assessing = async {
            match assess {
                Some(handle) => handle
                    .join()
                    .await
                    .unwrap_or_else(|e| Assessment::deny(format!("the safety check failed: {e}"))),
                None => {
                    let recent = Run::recent(&self.run.view.borrow(), 4);
                    let ctx =
                        assess_context(&cmd, self.turn.table.as_deref(), &self.run.task, &recent);
                    sh.gate.assess(&cmd, Some(Arc::clone(&judged)), &ctx).await
                }
            }
        };
        let assessment = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => None,
            a = assessing => Some(a),
        };
        let Some(assessment) = assessment else {
            self.skip(&cmd, &written);
            return;
        };
        let asking = assessment.verdict == Verdict::Confirm;
        // Only a run that acts can ask; a dry run reports "would ask".
        let prompting = asking && sh.cfg.acts();
        if prompting {
            sh.presenter
                .state(AgentState::Paused, &format!("confirm: {}", cmd.line));
        }
        let held = self.sink.held();
        // Who would receive this input right now: the gate refuses the
        // terminal that runs the agent.
        let receiver = sh.receiver.as_ref().and_then(|f| f());
        let now = Situation {
            held: &held,
            receiver: receiver.as_ref(),
        };
        // Time at a prompt does not count against the run.
        let pause = asking.then(|| sh.pauses.begin());
        // A pending confirmation is abandoned (as "no") when the run stops
        // or the user takes over.
        let finalized = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => None,
            v = sh.gate.finalize(&cmd, assessment, &now) => Some(v),
        };
        drop(pause);
        let answered_t = sh.clock.now();
        let Some(mut verdict) = finalized else {
            self.skip(&cmd, &written);
            return;
        };
        if verdict.verdict == Verdict::Confirm && sh.cfg.acts() {
            // The gate could not ask: a live run never runs an unconfirmed
            // command.
            verdict.verdict = Verdict::Deny;
            verdict.reason.push_str(" (not confirmed: could not ask)");
        }
        if prompting {
            sh.presenter
                .state(AgentState::Working, &format!("turn {}", self.turn.n));
        }
        // The flags may have been set while the command was judged or
        // confirmed: it must not start now.
        if sh.halted() {
            self.skip(&cmd, &written);
            return;
        }
        timing.verdict = Some(verdict.verdict);
        timing.risk = verdict.risk;
        timing.risk_ms = verdict.decision_ms;
        if verdict.risk.is_some() {
            timing.risk_backend = Some(verdict.backend.clone());
        }
        if prompting && verdict.verdict == Verdict::Allow {
            // The user approved what the screen showed when the command was
            // judged; its coordinates are only right if the screen around
            // them still shows that.
            let points = screen_points(&cmd.command);
            if !points.is_empty() {
                let recheck = tokio::select! {
                    biased;
                    () = halted(&sh.stop, &sh.interrupt) => None,
                    r = recheck(sh, judged, points, answered_t) => Some(r),
                };
                match recheck {
                    None => {
                        self.skip(&cmd, &written);
                        return;
                    }
                    Some(Recheck::Same) => {}
                    Some(other) => {
                        self.not_run_after_prompt(&cmd, &written, other, timing);
                        return;
                    }
                }
            }
        }
        if let Err(why) = self.can_act(&cmd.command) {
            self.blocked(&cmd, &written, &why, timing);
            return;
        }

        if verdict.verdict == Verdict::Deny {
            timing.dispatched_t = Some(sh.clock.now().max(timing.line_done_t));
            self.run
                .confirm(format!("{written} (denied: {})", verdict.reason));
            sh.log(
                kinds::DENIED,
                json!({ "turn": self.turn.n, "line": cmd.line, "reason": verdict.reason }),
            );
            sh.presenter.command(&cmd, &verdict, &noop());
            self.finish(timing);
            return;
        }

        let performed = self.perform(&cmd).await;
        let cut_short = performed.is_none();
        let outcome = performed.unwrap_or_else(|| {
            ExecOutcome::failed(if sh.stop.is_stopped() {
                ExecError::Stopped
            } else {
                ExecError::Interrupted
            })
        });
        if cut_short {
            self.on_halt();
        }
        let dispatched = outcome
            .posted_t
            .unwrap_or_else(|| sh.clock.now())
            .max(timing.line_done_t);
        timing.dispatched_t = Some(dispatched);
        timing.via = Some(outcome.via);
        if cmd.command.is_mutating() {
            self.run.last_dispatch_t = Some(dispatched);
            self.turn.mutated = true;
        }
        let status = status_text(&verdict, &outcome);
        if verdict.verdict == Verdict::Confirm {
            // The gate could not ask (not live): the status says what a live
            // run would do.
            sh.log(
                kinds::WOULD_ASK,
                json!({ "turn": self.turn.n, "line": cmd.line, "reason": verdict.reason }),
            );
        }
        self.run.confirm(format!("{written} ({status})"));
        let events: Vec<String> = outcome
            .events
            .iter()
            .filter(|e| !e.is_sleep())
            .map(ToString::to_string)
            .collect();
        sh.log(
            kinds::COMMAND,
            json!({
                "turn": self.turn.n,
                "index": timing.index,
                "line": cmd.line,
                "written": written,
                "verdict": verdict.verdict.name(),
                "risk": verdict.risk,
                "status": status,
                "via": outcome.via.name(),
                "injected": outcome.injected,
                "events": events,
                "clocks": timing.format(),
            }),
        );
        if cut_short {
            sh.log(
                kinds::SKIPPED,
                json!({ "turn": self.turn.n, "line": cmd.line, "reason": status }),
            );
        }
        // A `say` line was already shown through `Presenter::say`.
        if !matches!(cmd.command, Command::Say { .. }) {
            sh.presenter.command(&cmd, &verdict, &outcome);
        }
        if outcome.error.is_none() {
            match &cmd.command {
                Command::Open { name } => {
                    self.run.opened = Some(name.clone());
                    if sh.cfg.mode == Mode::Drive && sh.cfg.acts() {
                        // The opened app comes to the front some time after
                        // `open` returns: input written after it in the same
                        // reply could reach whatever was in front before.
                        self.abort.store(true, Ordering::SeqCst);
                        self.run.feedback(format!(
                            "{written} ran; the rest of that reply was not run. Look at the new \
                             screenshot before typing or clicking."
                        ));
                    }
                }
                Command::Scroll { dx, dy, .. } => self.run.scrolled = Some((dispatched, *dx, *dy)),
                _ => {}
            }
        }
        if let Some(e) = &outcome.error {
            timing.error = Some(e.to_string());
            if !cut_short {
                self.run.feedback(format!("{written} failed: {e}"));
            }
        }
        self.finish(timing);
    }

    /// Whether `cmd` must be judged on a frame taken after this reply's
    /// previous action took effect (see [`Command::judged_on_screen`]).
    /// Only in a run that acts: otherwise the screen never changes.
    fn judged_after_action(&self, cmd: &Command) -> bool {
        self.sh.cfg.acts() && self.turn.mutated && cmd.judged_on_screen()
    }

    /// An approved command that was not run: the screen around its target
    /// changed while the user was asked, or no fresh frame showed it. No
    /// approval is kept: written again, it is judged and asked again.
    fn not_run_after_prompt(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        why: Recheck,
        mut timing: ActionTiming,
    ) {
        let (short, long) = match why {
            Recheck::Unconfirmed => (
                "skipped: no new screenshot confirmed the screen after you were asked",
                "no new screenshot confirmed the screen after the user was asked",
            ),
            _ => (
                "skipped: the screen around it changed while you were asked",
                "the screen around it changed while the user was asked",
            ),
        };
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        self.run.confirm(format!("{written} ({short})"));
        self.run.feedback(format!(
            "{written} was approved but not run: {long}. Check the new screenshot; if the \
             line is still right, write it again (the user will be asked again)."
        ));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": short }),
        );
        self.sh.presenter.refused(written, short);
        self.finish(timing);
    }

    /// This command and the rest of the reply are not run (the screen
    /// moved under the reply's coordinates).
    fn drop_rest(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        why: &str,
        mut timing: ActionTiming,
    ) {
        self.abort.store(true, Ordering::SeqCst);
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        let reason = format!("skipped: {why}");
        self.run.confirm(format!("{written} ({reason})"));
        self.run.feedback(format!(
            "{written} and the rest of that reply were not run: {why}."
        ));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason }),
        );
        self.sh.presenter.refused(written, &reason);
        self.finish(timing);
    }

    /// `Err` when the command would post input and the front end says the
    /// agent may not act right now (Secure Input hides keys from the kill
    /// switch). Only checked when the run acts. `wait` posts nothing and
    /// `release` only lets go of what the agent holds.
    fn can_act(&self, cmd: &Command) -> Result<(), String> {
        let posts = !matches!(
            cmd,
            Command::Say { .. }
                | Command::Note { .. }
                | Command::Task(_)
                | Command::Done { .. }
                | Command::Inspect { .. }
                | Command::Wait { .. }
                | Command::Release(_)
        ) && !cmd.is_show();
        match &self.sh.can_act {
            Some(check) if posts && self.sh.cfg.acts() => check(),
            _ => Ok(()),
        }
    }

    /// The agent may not act right now: release held input, skip this
    /// command and end the turn.
    fn blocked(&mut self, cmd: &ParsedCommand, written: &str, why: &str, timing: ActionTiming) {
        release(&mut *self.sink, &self.sh.release_report());
        self.drop_rest(cmd, written, why, timing);
    }

    fn refuse(&mut self, refusal: Refusal, written: &str, mut timing: ActionTiming) {
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        timing.verdict = Some(Verdict::Deny);
        match refusal {
            Refusal::Guide => {
                self.run
                    .confirm(format!("{written} (refused: guide mode never acts)"));
                self.run.feedback(format!(
                    "{written} refused: Guide mode never acts. Show it with point, circle or \
                     arrow and let the user do it."
                ));
                self.sh.log(
                    kinds::GUIDE_REFUSED,
                    json!({ "turn": self.turn.n, "line": written }),
                );
                self.sh.presenter.refused(written, "guide mode never acts");
            }
            Refusal::Background if self.turn.refused => {
                self.run
                    .confirm(format!("{written} (skipped: an earlier line was refused)"));
                self.sh
                    .presenter
                    .refused(written, "skipped: an earlier line was refused");
            }
            Refusal::Background => {
                self.turn.refused = true;
                self.run
                    .confirm(format!("{written} (refused: background mode)"));
                self.run.feedback(format!(
                    "{written} refused: in Background mode keys reach only the app in front, \
                     so system shortcuts like Spotlight (cmd+space) and the app switcher \
                     (cmd+tab) do nothing. To launch or switch to an app write open \"App \
                     Name\". The rest of that turn was skipped."
                ));
                self.sh.log(
                    kinds::BACKGROUND_REFUSED,
                    json!({ "turn": self.turn.n, "line": written }),
                );
                self.sh
                    .presenter
                    .refused(written, "background mode: system shortcuts do nothing");
            }
        }
        self.finish(timing);
    }

    /// Run an allowed command. `None`: a stop or interrupt cut the sink's
    /// command short (its future was dropped).
    async fn perform(&mut self, cmd: &ParsedCommand) -> Option<ExecOutcome> {
        let outcome = match &cmd.command {
            Command::Say { text } => {
                self.sh.presenter.say(text);
                self.run.said(text);
                noop()
            }
            Command::Note { text } => {
                self.tasks.note(text);
                noop()
            }
            Command::Task(op) => {
                self.task_op(op);
                noop()
            }
            Command::Done { summary } => {
                let summary = summary.trim();
                self.turn.done_summary = Some(if summary.is_empty() {
                    "done".to_owned()
                } else {
                    summary.to_owned()
                });
                noop()
            }
            Command::Inspect { rect } => {
                self.inspect(*rect).await;
                noop()
            }
            c if c.is_show() => self.show(c),
            c => {
                if let Some(p) = pointer_target(c) {
                    self.sh
                        .presenter
                        .target(self.turn.mapping.to_global(p), c.verb());
                }
                let sh = self.sh;
                let frame = Arc::clone(&self.turn.frame);
                return tokio::select! {
                    biased;
                    () = halted(&sh.stop, &sh.interrupt) => None,
                    o = self.sink.execute(cmd, Some(&frame)) => Some(o),
                };
            }
        };
        Some(outcome)
    }

    fn task_op(&mut self, op: &TaskOp) {
        let note = match op {
            TaskOp::Add { text } => {
                let t = self.tasks.add(text, false);
                format!("task #{} added ({})", t.id, t.status)
            }
            TaskOp::Activate { id } => match self.tasks.activate(*id) {
                Some(_) => format!("task #{id} activated"),
                None => format!("task #{id} not found"),
            },
            TaskOp::Done { id } => match self.tasks.done(*id) {
                Some(_) => format!("task #{id} done"),
                None => format!("task #{id} not found"),
            },
        };
        self.run.feedback(note);
    }

    /// Crop the newest frame (the turn's frame when the size changed) and
    /// attach it to the next turn.
    async fn inspect(&mut self, rect: vsa_types::Rect) {
        let frame = self
            .sh
            .feed
            .newest()
            .filter(|f| f.width == self.turn.frame.width && f.height == self.turn.frame.height)
            .unwrap_or_else(|| Arc::clone(&self.turn.frame));
        let crop = tokio::task::spawn_blocking(move || inspect::crop(&frame, rect)).await;
        let where_ = format!("{} {} {} {}", rect.x, rect.y, rect.w, rect.h);
        match crop {
            Ok(Ok(img)) => {
                self.run.attach(Arc::new(img));
                self.run.feedback(format!(
                    "inspect {where_}: zoomed image attached (second image)"
                ));
            }
            Ok(Err(e)) => self.run.feedback(format!("inspect {where_} failed: {e}")),
            Err(e) => self.run.feedback(format!("inspect {where_} failed: {e}")),
        }
    }

    /// Show commands draw on the presenter, in global points.
    fn show(&mut self, cmd: &Command) -> ExecOutcome {
        let m = self.turn.mapping;
        let p = &self.sh.presenter;
        match cmd {
            Command::PointAt { at, label } => {
                p.target(m.to_global(*at), label.as_deref().unwrap_or(""));
            }
            Command::PointElement { id, label } => {
                let Some(el) = self.turn.table.as_deref().and_then(|t| t.get(*id)) else {
                    return ExecOutcome::failed(ExecError::UnknownElement(*id));
                };
                let label = point_label(label.as_deref(), el);
                p.target(m.to_global(el.rect.center()), &label);
            }
            Command::Circle { center, radius } => {
                let r = f64::from(*radius);
                let (rx, ry) = m.scale_delta(r, r);
                p.ink(Ink::Circle {
                    center: m.to_global(*center),
                    radius: (rx + ry) / 2.0,
                });
            }
            Command::Arrow { from, to } => p.ink(Ink::Arrow {
                from: m.to_global(*from),
                to: m.to_global(*to),
            }),
            Command::Highlight { rect } => {
                let (width, height) = m.scale_delta(f64::from(rect.w), f64::from(rect.h));
                p.ink(Ink::Highlight {
                    origin: corner(&m, vsa_types::Point::new(rect.x, rect.y)),
                    width,
                    height,
                });
            }
            Command::Clear => p.clear(),
            _ => return noop(),
        }
        overlay()
    }
}

/// What the screen shows after a prompt, compared with the frame the
/// command was judged on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recheck {
    /// The area around every target point looks the same: run it now.
    Same,
    /// It changed: the approval does not hold.
    Changed,
    /// No frame confirmed the screen after the answer.
    Unconfirmed,
}

/// Points whose surroundings must be unchanged for an approved pointer
/// command to run: its target, and both ends of a drag.
fn screen_points(cmd: &Command) -> Vec<Point> {
    let mut points: Vec<Point> = pointer_target(cmd).into_iter().collect();
    if let Command::Drag { to, .. } = cmd {
        points.push(*to);
    }
    points
}

/// Compare the screen after the user's answer (at session time
/// `answered_t`) with `judged` around `points`.
async fn recheck(sh: &Shared, judged: SharedFrame, points: Vec<Point>, answered_t: f64) -> Recheck {
    let Some(now) = fresh_frame(sh, answered_t).await else {
        return Recheck::Unconfirmed;
    };
    let changed =
        tokio::task::spawn_blocking(move || inspect::region_changed(&judged, &now, &points))
            .await
            .unwrap_or(true);
    if changed {
        Recheck::Changed
    } else {
        Recheck::Same
    }
}
