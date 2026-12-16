//! The dispatcher: runs queued commands strictly in order.
//!
//! It owns the sink and the run state for the length of a turn. For each
//! command: skip it when the run is stopping, refuse it when the mode does
//! not allow it, judge it (the assessment started while the model wrote,
//! or a new one on a frame after the reply's last action), let the gate
//! finalize it in order (asking the user when needed), check that the
//! screen it was judged on is still the screen, then run it: brain
//! commands (say, note, task, inspect, done) here, show commands on the
//! presenter, everything else through the sink; and record how it went.
//!
//! Every wait (the queue, the early-done hold, the settle, the assessment,
//! the user's confirmation, the screen check, the sink) is bounded or
//! raced against the stop and interrupt flags. The moment either is seen,
//! held keys and buttons are released; a command the sink is running is
//! cut short (its future is dropped: the executor releases what it
//! pressed) and nothing later runs.

use std::sync::Arc;

use serde_json::json;
use tokio::sync::{mpsc, watch};
use vsa_types::{
    AgentState, Assessment, Command, CommandSink, ExecError, ExecOutcome, Frame, Ink, Mode,
    ParsedCommand, Point, SharedFrame, Situation, TaskOp, Verdict, Via,
};

use crate::brain::Shared;
use crate::inspect;
use crate::log::kinds;
use crate::run::{Run, fresh_frame, settle, shows_screen_after};
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::turn::{Item, Queued, Turn, assess_context, refused_by_mode};
use crate::util::{Abort, AbortOnDrop, corner, halted, point_label, pointer_target, release};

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
    /// Set when nothing more of the reply runs (by the producer when the
    /// reply failed, here when the screen moved or `open` ran): pending
    /// commands are dropped and the producer stops reading.
    abort: &'a Abort,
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
        abort: &'a Abort,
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

    /// Run one queued command: refuse it when the mode does not allow it,
    /// get its verdict (judge, finalize, check the screen), then run it and
    /// record how it went.
    pub(crate) async fn dispatch(&mut self, q: Queued) {
        let Queued {
            cmd,
            mut timing,
            assess,
        } = q;
        let written = cmd.as_written().to_owned();
        if self.abort.is_set() {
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
        let verdict = match self.verdict(&cmd, assess, &mut timing).await {
            Ok(verdict) => verdict,
            Err(why) => {
                self.not_run(&cmd, &written, why, timing);
                return;
            }
        };
        if verdict.verdict == Verdict::Deny {
            if let Err(why) = self.can_act(&cmd.command) {
                self.blocked(&cmd, &written, &why, timing);
                return;
            }
            self.denied(&cmd, &written, &verdict, timing);
            return;
        }
        if self.auto_pause(&cmd, &verdict).await.is_err() {
            self.skip(&cmd, &written);
            return;
        }
        if let Err(why) = self.can_act(&cmd.command) {
            self.blocked(&cmd, &written, &why, timing);
            return;
        }
        self.run_and_record(&cmd, &written, &verdict, timing).await;
    }

    /// The verdict `cmd` runs under: judged on the right frame, finalized
    /// by the gate in order (asking the user when needed), and, for a
    /// command judged on the screen, only while that screen is still the
    /// screen ([`Self::screen_still_as_judged`]). When the screen changed
    /// without a prompt, the command is judged again on the new screen, at
    /// most [`MAX_REJUDGE`] times; then it is dropped with the rest of the
    /// reply. `Err` says why it does not run.
    async fn verdict(
        &mut self,
        cmd: &ParsedCommand,
        assess: Option<AbortOnDrop<Assessment>>,
        timing: &mut ActionTiming,
    ) -> Result<Assessment, NotRun> {
        // Once this reply has acted, a command judged on the screen is judged
        // on a frame that shows the result. The assessment started while the
        // model was writing (on the turn's frame) is dropped.
        let (mut pending, mut judged) = if self.judged_after_action(&cmd.command) {
            drop(assess);
            (None, self.frame_after_action().await?)
        } else {
            (assess, Arc::clone(&self.turn.frame))
        };
        let mut rejudged = 0;
        loop {
            let assessment = self.assess_on(cmd, pending.take(), &judged).await?;
            let (verdict, answered_t) = self.finalize(cmd, assessment).await?;
            timing.verdict = Some(verdict.verdict);
            timing.risk = verdict.risk;
            timing.risk_ms = verdict.decision_ms;
            if verdict.risk.is_some() {
                timing.risk_backend = Some(verdict.backend.clone());
            }
            if verdict.verdict != Verdict::Allow || !self.checks_screen(&cmd.command) {
                return Ok(verdict);
            }
            let screen = self
                .screen_still_as_judged(&cmd.command, &judged, verdict.asked, answered_t)
                .await?;
            match screen {
                Screen::AsJudged => return Ok(verdict),
                Screen::Unconfirmed if verdict.asked => {
                    return Err(NotRun::AfterPrompt(Recheck::Unconfirmed));
                }
                Screen::Unconfirmed => return Err(NotRun::DropRest(NO_SCREENSHOT.to_owned())),
                Screen::Changed(_) if verdict.asked => {
                    return Err(NotRun::AfterPrompt(Recheck::Changed));
                }
                Screen::Changed(_) if rejudged >= MAX_REJUDGE => {
                    return Err(NotRun::DropRest(
                        "the screen changed while this was checked: look at the new screenshot"
                            .to_owned(),
                    ));
                }
                Screen::Changed(now) => {
                    self.same_space(&now)?;
                    judged = now;
                    rejudged += 1;
                }
            }
        }
    }

    /// The frame a command is judged on once the reply has acted: the
    /// newest frame after the screen settled, which must show the screen
    /// after the last action (taken after it, or confirmed unchanged since)
    /// and have the turn's size and display.
    async fn frame_after_action(&mut self) -> Result<SharedFrame, NotRun> {
        let sh = self.sh;
        let last = self.run.last_dispatch_t;
        let newest = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => return Err(NotRun::Halted),
            () = settle(sh, last) => sh.feed.newest(),
        };
        let fresh = newest
            .filter(|f| last.is_none_or(|t| shows_screen_after(sh, f, t)))
            .ok_or_else(|| NotRun::DropRest(NO_SCREENSHOT.to_owned()))?;
        self.same_space(&fresh)?;
        Ok(fresh)
    }

    /// `Err` when `frame` is of another size or display than the turn's:
    /// the reply's coordinates mean nothing on it.
    fn same_space(&self, frame: &Frame) -> Result<(), NotRun> {
        let turn = &self.turn.frame;
        if frame.width == turn.width && frame.height == turn.height && frame.display == turn.display
        {
            Ok(())
        } else {
            Err(NotRun::DropRest(
                "the screen changed size or moved to another display".to_owned(),
            ))
        }
    }

    /// The gate's risk assessment of `cmd`: the one started while the model
    /// was writing, or a new one on `judged`.
    async fn assess_on(
        &mut self,
        cmd: &ParsedCommand,
        pending: Option<AbortOnDrop<Assessment>>,
        judged: &SharedFrame,
    ) -> Result<Assessment, NotRun> {
        let sh = self.sh;
        let assessing = async {
            match pending {
                Some(handle) => handle
                    .join()
                    .await
                    .unwrap_or_else(|e| Assessment::deny(format!("the safety check failed: {e}"))),
                None => {
                    let recent = Run::recent(&self.run.view.borrow(), 4);
                    let ctx =
                        assess_context(cmd, self.turn.table.as_deref(), &self.run.task, &recent);
                    sh.gate.assess(cmd, Some(Arc::clone(judged)), &ctx).await
                }
            }
        };
        tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => Err(NotRun::Halted),
            a = assessing => Ok(a),
        }
    }

    /// Let the gate finalize `assessment` in order (it may ask the user).
    /// Returns the final verdict and the session time it was known. A
    /// pending question is abandoned (as "no") when the run stops or the
    /// user takes over; a live run never runs a `Confirm` nobody answered.
    async fn finalize(
        &mut self,
        cmd: &ParsedCommand,
        assessment: Assessment,
    ) -> Result<(Assessment, f64), NotRun> {
        let sh = self.sh;
        let acts = sh.cfg.acts();
        // Only a run that acts can ask; a dry run reports "would ask". A
        // rule in `finalize` may ask too: `Assessment::asked` says so after.
        let prompting = acts && assessment.verdict == Verdict::Confirm;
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
        // Time at a prompt does not count against the run. Any `finalize`
        // of a run that acts may ask; one that does not returns at once.
        let pause = acts.then(|| sh.pauses.begin());
        let finalized = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => None,
            v = sh.gate.finalize(cmd, assessment, &now) => Some(v),
        };
        drop(pause);
        let answered_t = sh.clock.now();
        let mut verdict = finalized.ok_or(NotRun::Halted)?;
        if verdict.verdict == Verdict::Confirm && acts {
            // The gate could not ask: a live run never runs an unconfirmed
            // command.
            verdict.verdict = Verdict::Deny;
            verdict.reason.push_str(" (not confirmed: could not ask)");
        }
        if prompting || verdict.asked {
            sh.presenter
                .state(AgentState::Working, &format!("turn {}", self.turn.n));
        }
        // The flags may have been set while the command was judged or
        // confirmed: it must not start now.
        if sh.halted() {
            return Err(NotRun::Halted);
        }
        Ok((verdict, answered_t))
    }

    /// `Autonomy::Auto`: before a command a fixed rule would have asked
    /// about (`Assessment::pause`), show it and wait `auto_pause`, so the
    /// user can stop it or take over. `Err`: the run halted meanwhile and
    /// the command must not run. Only in a run that acts.
    async fn auto_pause(&mut self, cmd: &ParsedCommand, verdict: &Assessment) -> Result<(), ()> {
        let sh = self.sh;
        let wait = sh.cfg.auto_pause;
        if !verdict.pause || verdict.verdict != Verdict::Allow || !sh.cfg.acts() || wait.is_zero() {
            return Ok(());
        }
        let reason = verdict
            .reason
            .split(" (autonomy auto")
            .next()
            .unwrap_or(&verdict.reason)
            .to_owned();
        sh.presenter.pausing(cmd, &reason, wait.as_secs_f64());
        sh.log(
            kinds::AUTO_PAUSE,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": reason, "seconds": wait.as_secs_f64() }),
        );
        tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => Err(()),
            () = tokio::time::sleep(wait) => if sh.halted() { Err(()) } else { Ok(()) },
        }
    }

    /// Whether the screen a command was judged on is still the screen now.
    ///
    /// Invariant: a command whose risk depends on the screen
    /// ([`Command::judged_on_screen`]) runs only on a screen that was judged
    /// for it. It is called after the verdict and before the run, in a run
    /// that acts (a dry run never changes the screen):
    ///
    /// - "now" is the first frame known to show the screen after the user
    ///   answered when the gate asked (`answered_t`), else the newest frame.
    ///   No such frame: [`Screen::Unconfirmed`].
    /// - The same frame as `judged`: [`Screen::AsJudged`].
    /// - Otherwise the screen around the command's target points (both ends
    ///   of a drag) is compared; a command without a point (a key press)
    ///   compares the whole frame against `replan_min_area`.
    ///
    /// It never waits longer than the app-response timeout, and only after
    /// a prompt.
    async fn screen_still_as_judged(
        &mut self,
        cmd: &Command,
        judged: &SharedFrame,
        asked: bool,
        answered_t: f64,
    ) -> Result<Screen, NotRun> {
        let sh = self.sh;
        let now = if asked {
            tokio::select! {
                biased;
                () = halted(&sh.stop, &sh.interrupt) => return Err(NotRun::Halted),
                f = fresh_frame(sh, answered_t) => f,
            }
        } else {
            sh.feed.newest()
        };
        let Some(now) = now else {
            return Ok(Screen::Unconfirmed);
        };
        if now.seq == judged.seq {
            return Ok(Screen::AsJudged);
        }
        let points = screen_points(cmd);
        let min_area = sh.cfg.replan_min_area;
        let (before, after) = (Arc::clone(judged), Arc::clone(&now));
        let compare = tokio::task::spawn_blocking(move || {
            if points.is_empty() {
                inspect::changed_area(&before, &after) >= min_area
            } else {
                inspect::region_changed(&before, &after, &points)
            }
        });
        let changed = tokio::select! {
            biased;
            () = halted(&sh.stop, &sh.interrupt) => return Err(NotRun::Halted),
            r = compare => r.unwrap_or(true),
        };
        Ok(if changed {
            Screen::Changed(now)
        } else {
            Screen::AsJudged
        })
    }

    /// Run an allowed command (or show what it would do) and record it: the
    /// timing, the model's context, the log and the presenter.
    async fn run_and_record(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        verdict: &Assessment,
        mut timing: ActionTiming,
    ) {
        let sh = self.sh;
        let performed = self.perform(cmd).await;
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
        let status = status_text(verdict, &outcome);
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
            sh.presenter.command(cmd, verdict, &outcome);
        }
        if outcome.error.is_none() {
            match &cmd.command {
                Command::Open { name } => {
                    // A URL opens in the browser: there is no app named
                    // after it to find in front at `done`.
                    self.run.opened = (!vsa_types::url::is_web_url(name)).then(|| name.clone());
                    if sh.cfg.mode == Mode::Drive && sh.cfg.acts() {
                        // The opened app comes to the front some time after
                        // `open` returns: input written after it in the same
                        // reply could reach whatever was in front before.
                        self.abort.set();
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

    /// The gate refused the command.
    fn denied(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        verdict: &Assessment,
        mut timing: ActionTiming,
    ) {
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        self.run
            .confirm(format!("{written} (denied: {})", verdict.reason));
        self.sh.log(
            kinds::DENIED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": verdict.reason }),
        );
        self.sh.presenter.command(cmd, verdict, &noop());
        self.finish(timing);
    }

    /// Whether `cmd` must be judged on a frame taken after this reply's
    /// previous action took effect (see [`Command::judged_on_screen`]).
    /// Only in a run that acts: otherwise the screen never changes.
    fn judged_after_action(&self, cmd: &Command) -> bool {
        self.checks_screen(cmd) && self.turn.mutated
    }

    /// Whether `cmd` may only run on the screen it was judged on
    /// ([`Self::screen_still_as_judged`]): a command judged on the screen,
    /// in a run that acts with `Autonomy::Ask` (`Auto` dispatches at once).
    fn checks_screen(&self, cmd: &Command) -> bool {
        self.sh.cfg.acts() && self.sh.cfg.asks() && cmd.judged_on_screen()
    }

    /// Record a command that does not run, and why.
    fn not_run(&mut self, cmd: &ParsedCommand, written: &str, why: NotRun, timing: ActionTiming) {
        match why {
            NotRun::Halted => self.skip(cmd, written),
            NotRun::DropRest(why) => self.drop_rest(cmd, written, &why, timing),
            NotRun::AfterPrompt(why) => self.not_run_after_prompt(cmd, written, why, timing),
        }
    }

    /// An approved command that was not run: the screen changed while the
    /// user was asked, or no fresh frame showed it. The rest of the reply
    /// does not run either. No approval is kept: written again, it is
    /// judged and asked again.
    fn not_run_after_prompt(
        &mut self,
        cmd: &ParsedCommand,
        written: &str,
        why: Recheck,
        mut timing: ActionTiming,
    ) {
        let around = if screen_points(&cmd.command).is_empty() {
            ""
        } else {
            " around it"
        };
        let (short, long) = match why {
            Recheck::Unconfirmed => (
                "skipped: no new screenshot confirmed the screen after you were asked".to_owned(),
                "no new screenshot confirmed the screen after the user was asked".to_owned(),
            ),
            Recheck::Changed => (
                format!("skipped: the screen{around} changed while you were asked"),
                format!("the screen{around} changed while the user was asked"),
            ),
        };
        self.abort.set();
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        self.run.confirm(format!("{written} ({short})"));
        self.run.feedback(format!(
            "{written} was approved but not run: {long}. The rest of that reply was not run \
             either. Check the new screenshot; if the line is still right, write it again (the \
             user will be asked again)."
        ));
        self.sh.log(
            kinds::SKIPPED,
            json!({ "turn": self.turn.n, "line": cmd.line, "reason": short }),
        );
        self.sh.presenter.refused(written, &short);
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
        self.abort.set();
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

/// How many times a command whose screen changed between its verdict and
/// its run (without a prompt) is judged again on the new screen before it
/// is dropped with the rest of the reply: the check cannot hold a run up
/// for longer than a few decider calls.
const MAX_REJUDGE: u32 = 2;

/// Why a command judged on the screen after an action did not run.
const NO_SCREENSHOT: &str = "no screenshot showed the screen after the last action";

/// What [`Dispatcher::screen_still_as_judged`] found.
enum Screen {
    /// The screen the command was judged on is still the screen: run it.
    AsJudged,
    /// It changed: this is the newest frame.
    Changed(SharedFrame),
    /// No frame showed the screen (after the prompt, when there was one).
    Unconfirmed,
}

/// Why an approved command did not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recheck {
    /// The screen changed while the user was asked.
    Changed,
    /// No frame confirmed the screen after the answer.
    Unconfirmed,
}

/// Why a command does not run.
enum NotRun {
    /// The run is stopping or the user took over.
    Halted,
    /// This command and the rest of the reply are dropped, for this reason.
    DropRest(String),
    /// The user approved it, but the screen did not hold.
    AfterPrompt(Recheck),
}

/// Points whose surroundings must be unchanged for a pointer command to
/// run: its target, and both ends of a drag. Empty for key presses.
fn screen_points(cmd: &Command) -> Vec<Point> {
    let mut points: Vec<Point> = pointer_target(cmd).into_iter().collect();
    if let Command::Drag { to, .. } = cmd {
        points.push(*to);
    }
    points
}
