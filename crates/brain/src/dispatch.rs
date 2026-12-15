//! The dispatcher: runs queued commands strictly in order.
//!
//! It owns the sink and the run state for the length of a turn. For each
//! command: skip it when the run is stopping, refuse it when the mode does
//! not allow it, await its (already running) assessment, let the gate
//! finalize it in order (asking the user when needed), then run it: brain
//! commands (say, note, task, inspect, done) here, show commands on the
//! presenter, everything else through the sink.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use tokio::sync::{mpsc, watch};
use vsa_types::{
    AgentState, Assessment, Command, CommandSink, ExecError, ExecOutcome, Ink, Mode, ParsedCommand,
    TaskOp, Verdict, Via,
};

use crate::brain::Shared;
use crate::inspect;
use crate::run::Run;
use crate::tasks::TaskStore;
use crate::timing::ActionTiming;
use crate::turn::{Item, Queued, Turn, assess_context, refused_by_mode};
use crate::util::{corner, point_label, pointer_target};

pub(crate) struct Dispatcher<'a> {
    pub sh: &'a Shared,
    pub sink: &'a mut dyn CommandSink,
    pub tasks: &'a mut TaskStore,
    pub run: &'a mut Run,
    pub turn: &'a mut Turn,
    /// Set by the producer when the reply failed: pending commands are
    /// dropped.
    pub abort: &'a AtomicBool,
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

impl Dispatcher<'_> {
    /// Dispatch everything the producer queues, in order. Commands wait for
    /// `hold` to become true first.
    pub(crate) async fn drain(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Item>,
        mut hold: watch::Receiver<bool>,
    ) {
        while let Some(item) = rx.recv().await {
            match item {
                Item::Rejected(r) => self
                    .run
                    .feedback
                    .push(format!("rejected {:?}: {}", r.raw, r.reason)),
                Item::Command(q) => {
                    let released = *hold.borrow();
                    if !released {
                        // A closed channel means nobody holds us back.
                        let _ = hold.wait_for(|released| *released).await;
                    }
                    self.dispatch(*q).await;
                }
            }
        }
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
            self.run
                .confirm(format!("{written} (skipped: interrupted)"));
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

        let assessment = match assess {
            Some(handle) => handle
                .join()
                .await
                .unwrap_or_else(|e| Assessment::deny(format!("the safety check failed: {e}"))),
            None => {
                let recent = Run::recent(&self.run.view.borrow(), 4);
                let ctx = assess_context(&cmd, self.turn.table.as_deref(), &self.run.task, &recent);
                self.sh
                    .gate
                    .assess(&cmd, Some(Arc::clone(&self.turn.frame)), &ctx)
                    .await
            }
        };
        let asking = assessment.verdict == Verdict::Confirm;
        if asking {
            self.sh
                .presenter
                .state(AgentState::Paused, &format!("confirm: {}", cmd.line));
        }
        let held = self.sink.held();
        let mut verdict = self.sh.gate.finalize(&cmd, assessment, &held).await;
        if verdict.verdict == Verdict::Confirm && self.sh.cfg.acts() {
            // The gate could not ask: a live run never runs an unconfirmed
            // command.
            verdict.verdict = Verdict::Deny;
            verdict.reason.push_str(" (not confirmed: could not ask)");
        }
        if asking {
            self.sh
                .presenter
                .state(AgentState::Working, &format!("turn {}", self.turn.n));
        }
        timing.verdict = Some(verdict.verdict);
        timing.risk = verdict.risk;
        timing.risk_ms = verdict.decision_ms;
        if verdict.risk.is_some() {
            timing.risk_backend = Some(verdict.backend.clone());
        }

        if verdict.verdict == Verdict::Deny {
            timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
            self.run
                .confirm(format!("{written} (denied: {})", verdict.reason));
            self.sh.log(
                "denied",
                json!({ "turn": self.turn.n, "line": cmd.line, "reason": verdict.reason }),
            );
            self.finish(timing);
            return;
        }

        let outcome = self.perform(&cmd).await;
        let dispatched = outcome
            .posted_t
            .unwrap_or_else(|| self.sh.clock.now())
            .max(timing.line_done_t);
        timing.dispatched_t = Some(dispatched);
        timing.via = Some(outcome.via);
        if cmd.command.is_mutating() {
            self.run.last_dispatch_t = Some(dispatched);
            self.turn.mutated = true;
        }
        let mut status = match (&outcome.error, outcome.via) {
            (Some(e), _) => format!("error: {e}"),
            (None, Via::DryRun) => "ok, simulated".to_owned(),
            (None, _) => "ok".to_owned(),
        };
        if verdict.verdict == Verdict::Confirm {
            // The gate could not ask (dry-run): say what a live run would do.
            status.push_str(", would ask user");
            self.sh.log(
                "would_ask",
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
        self.sh.log(
            "command",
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
        if let (Command::Open { name }, None) = (&cmd.command, &outcome.error) {
            self.run.opened = Some(name.clone());
        }
        if let Some(e) = &outcome.error {
            timing.error = Some(e.to_string());
            self.run.feedback.push(format!("{written} failed: {e}"));
        }
        self.finish(timing);
    }

    fn refuse(&mut self, refusal: Refusal, written: &str, mut timing: ActionTiming) {
        timing.dispatched_t = Some(self.sh.clock.now().max(timing.line_done_t));
        timing.verdict = Some(Verdict::Deny);
        match refusal {
            Refusal::Guide => {
                self.run
                    .confirm(format!("{written} (refused: guide mode never acts)"));
                self.run.feedback.push(format!(
                    "{written} refused: Guide mode never acts. Show it with point, circle or \
                     arrow and let the user do it."
                ));
                self.sh.log(
                    "guide_refused",
                    json!({ "turn": self.turn.n, "line": written }),
                );
            }
            Refusal::Background if self.turn.refused => {
                self.run
                    .confirm(format!("{written} (skipped: an earlier line was refused)"));
            }
            Refusal::Background => {
                self.turn.refused = true;
                self.run
                    .confirm(format!("{written} (refused: background mode)"));
                self.run.feedback.push(format!(
                    "{written} refused: in Background mode keys reach only the app in front, \
                     so system shortcuts like Spotlight (cmd+space) and the app switcher \
                     (cmd+tab) do nothing. To launch or switch to an app write open \"App \
                     Name\". The rest of that turn was skipped."
                ));
                self.sh.log(
                    "background_refused",
                    json!({ "turn": self.turn.n, "line": written }),
                );
            }
        }
        self.finish(timing);
    }

    /// Run an allowed command.
    async fn perform(&mut self, cmd: &ParsedCommand) -> ExecOutcome {
        match &cmd.command {
            Command::Say { text } => {
                self.sh.presenter.say(text);
                self.run.said.push(text.clone());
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
                self.sink.execute(cmd, Some(&self.turn.frame)).await
            }
        }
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
        self.run.feedback.push(note);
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
                self.run.extra_images.push(Arc::new(img));
                self.run.feedback.push(format!(
                    "inspect {where_}: zoomed image attached (second image)"
                ));
            }
            Ok(Err(e)) => self
                .run
                .feedback
                .push(format!("inspect {where_} failed: {e}")),
            Err(e) => self
                .run
                .feedback
                .push(format!("inspect {where_} failed: {e}")),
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
