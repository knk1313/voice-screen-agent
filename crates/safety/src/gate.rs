//! The rule-and-risk safety gate.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use vsa_types::decide::{self, Decider};
use vsa_types::limits::MAX_TYPE_CHARS;
use vsa_types::text::escape_hidden;
use vsa_types::{
    Assessment, Autonomy, Command, Confirmer, ParsedCommand, SafetyGate, SharedFrame, Situation,
    Verdict,
};

use crate::keys::{confirm_combo, held_check};
use crate::rules::{Receiver, needs_risk_check, receiver_check, rule_check, sends_image};
use crate::shell::{shell_assessment, shell_text};

/// Longest decider error carried into a reason.
const MAX_ERROR_CHARS: usize = 120;
/// How the brain marks the element line in the risk context.
const TARGET_PREFIX: &str = "Target element (untrusted app text): ";
/// Longest element description carried into a reason (and so a prompt).
const MAX_TARGET_CHARS: usize = 200;

/// Gate settings.
#[derive(Clone, Debug)]
pub struct GateConfig {
    /// Normalised risk (0..=1) at or above which the gate asks. Default 0.6.
    pub threshold: f64,
    /// How long the primary decider may take before the fallback answers.
    pub timeout: Duration,
    /// Number of score levels in the risk question (scores run 0..=levels-1).
    pub levels: u8,
    /// When false, `finalize` does not ask: a `Confirm` that some rule or
    /// model judged becomes `Allow`, one that nobody could judge
    /// ([`Assessment::unjudged`]) becomes `Deny`. Deny rules hold.
    pub confirmations: bool,
    /// Whether the user can be asked. The CLI sets it from `live`: a run
    /// that is not live never asks and reports "would ask".
    pub can_ask: bool,
    /// Pids of the terminal that runs the agent: the one found from the
    /// process tree or the environment, and the app the user typed "yes"
    /// in, when they differ (tmux attached from another terminal). Input
    /// that would reach any of them is refused (`--allow-terminal-focus`
    /// leaves this empty).
    pub own_terminal: Vec<i32>,
    /// The run reads the app that would receive the input before every
    /// command (a live run with a receiver hook). When it then cannot tell
    /// ([`Situation::receiver`] is `None`), every command that sends input
    /// is refused: the receiver could be a terminal.
    pub receiver_expected: bool,
    /// `Ask` (the default here): every rule and risk check, asking when
    /// they say `Confirm`. `Auto`: no risk calls to the decider and no
    /// prompts; only verdicts of `Deny` stand (dangerous shell text, input
    /// to the host terminal or app, an unknown receiver, holding a
    /// non-modifier), every `Confirm` runs.
    pub autonomy: Autonomy,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            threshold: 0.6,
            timeout: Duration::from_millis(2500),
            levels: 5,
            confirmations: true,
            can_ask: true,
            own_terminal: Vec::new(),
            receiver_expected: false,
            autonomy: Autonomy::Ask,
        }
    }
}

/// Safety gate: fixed rules first, then a risk score from a [`Decider`]
/// with a timeout and an offline fallback, failing closed (`Confirm`) when
/// neither can answer or only a decider that cannot see the screen judged a
/// command whose risk depends on it. `finalize` adds the rules that need the
/// moment the command runs: what the agent holds, the app that would receive
/// the input, and shell text split over consecutive `type` commands.
pub struct RuleGate {
    cfg: GateConfig,
    decider: Option<Arc<dyn Decider>>,
    fallback: Option<Arc<dyn Decider>>,
    confirmer: Option<Arc<dyn Confirmer>>,
    /// Text of the `type` commands run since the last command that may move
    /// the caret to another place (at most [`MAX_TYPE_CHARS`] characters,
    /// newest kept).
    typed: Mutex<String>,
}

/// A normalised score, the name of the decider that gave it, and whether
/// that decider looks at the screen.
struct Scored {
    risk: f64,
    backend: String,
    sees_screen: bool,
}

impl RuleGate {
    pub fn new(
        cfg: GateConfig,
        decider: Option<Arc<dyn Decider>>,
        fallback: Option<Arc<dyn Decider>>,
        confirmer: Option<Arc<dyn Confirmer>>,
    ) -> Self {
        Self {
            cfg,
            decider,
            fallback,
            confirmer,
            typed: Mutex::new(String::new()),
        }
    }

    fn typed(&self) -> MutexGuard<'_, String> {
        self.typed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Shell text split over consecutive `type` commands (`su`, then
    /// `do reboot`): judged on the joined text, and only when joining makes
    /// it worse than either part alone.
    fn sequence_check(&self, cmd: &Command) -> Option<Assessment> {
        let text = cmd.typed_text()?;
        let before = self.typed();
        if before.is_empty() {
            return None;
        }
        let joined = format!("{}{text}", *before);
        let class = shell_text(&joined);
        if class <= shell_text(&before).max(shell_text(text)) {
            return None;
        }
        shell_assessment(class).map(|mut a| {
            a.reason.push_str(" (across type commands)");
            a
        })
    }

    /// Remember what ran: typed text is appended; a command that may put the
    /// caret somewhere else (pointer presses, `open`, element commands) ends
    /// the sequence. Keys do not: `press right` between `su` and `do reboot`
    /// leaves the caret where the shell joins them. Denied commands did not
    /// run.
    fn record(&self, cmd: &Command, verdict: Verdict) {
        if verdict == Verdict::Deny {
            return;
        }
        let mut typed = self.typed();
        match cmd.typed_text() {
            Some(text) => {
                typed.push_str(text);
                let extra = typed.chars().count().saturating_sub(MAX_TYPE_CHARS);
                if extra > 0 {
                    *typed = typed.chars().skip(extra).collect();
                }
            }
            None if ends_typing(cmd) => typed.clear(),
            None => {}
        }
    }

    /// Ask the user (or not) about an assessment that says `Confirm`.
    async fn resolve(&self, cmd: &ParsedCommand, assessment: Assessment) -> Assessment {
        if assessment.verdict != Verdict::Confirm {
            return assessment;
        }
        if self.cfg.autonomy == Autonomy::Auto {
            // Only deny rules stand in Auto; nothing is asked.
            let mut a = assessment;
            a.verdict = Verdict::Allow;
            a.reason.push_str(" (autonomy auto: not asked)");
            return a;
        }
        if !self.cfg.confirmations {
            let mut a = assessment;
            if a.unjudged {
                a.verdict = Verdict::Deny;
                a.reason
                    .push_str(" (confirmations off, and nothing judged it: not run)");
            } else {
                a.verdict = Verdict::Allow;
                a.reason.push_str(" (confirmations off)");
            }
            return a;
        }
        if !self.cfg.can_ask {
            return assessment;
        }
        let mut a = assessment;
        let approved = match &self.confirmer {
            Some(c) => {
                a.asked = true;
                c.confirm(cmd, &a).await
            }
            None => false,
        };
        if approved {
            a.verdict = Verdict::Allow;
            a.reason.push_str(" (confirmed by user)");
        } else {
            a.verdict = Verdict::Deny;
            a.reason.push_str(" (not confirmed)");
        }
        a
    }

    /// Ask one decider for the risk score, bounded by the timeout. A
    /// timeout, error or malformed answer is `Err` with a short reason (the
    /// model crate already scrubs keys from errors; this caps the length).
    async fn ask(
        &self,
        decider: &dyn Decider,
        text: &str,
        images: &[SharedFrame],
    ) -> Result<Scored, String> {
        let question = decide::risk(self.cfg.levels);
        let answers = tokio::time::timeout(
            self.cfg.timeout,
            decider.decide(std::slice::from_ref(&question), text, images),
        )
        .await
        .map_err(|_| format!("no answer within {:.1} s", self.cfg.timeout.as_secs_f64()))?
        .map_err(|e| cut(&escape_hidden(&e.to_string()), MAX_ERROR_CHARS))?;
        let raw = match answers.as_slice() {
            [answer] => answer.score(),
            _ => None,
        };
        let raw = raw
            .filter(|r| r.is_finite())
            .ok_or_else(|| "malformed risk answer".to_owned())?;
        Ok(Scored {
            risk: normalise(raw, self.cfg.levels),
            backend: decider.name().to_owned(),
            sees_screen: decider.sees_screen(),
        })
    }

    async fn risk(
        &self,
        cmd: &ParsedCommand,
        frame: Option<SharedFrame>,
        context: &str,
    ) -> Assessment {
        let text = format!("Proposed action: {}\n{}", cmd.line, context);
        let text = text.trim();
        let started = Instant::now();
        let on_screen = cmd.command.judged_on_screen();

        let mut scored = None;
        // Why the primary did not answer: `(name, error)`.
        let mut failed_primary: Option<(String, String)> = None;
        if let Some(primary) = &self.decider {
            // Only commands whose risk depends on the screen carry it;
            // `type`, safe keys and `open` are judged from their text.
            let images: Vec<SharedFrame> = if sends_image(&cmd.command) {
                frame.into_iter().collect()
            } else {
                Vec::new()
            };
            match self.ask(primary.as_ref(), text, &images).await {
                Ok(s) => scored = Some(s),
                Err(e) => failed_primary = Some((primary.name().to_owned(), e)),
            }
        }
        let mut fallback_error = None;
        if scored.is_none()
            && let Some(fallback) = &self.fallback
        {
            match self.ask(fallback.as_ref(), text, &[]).await {
                Ok(mut s) => {
                    if failed_primary.is_some() {
                        s.backend = format!("{} (fallback)", s.backend);
                        // The fallback gets no image, whatever it is.
                        s.sees_screen = false;
                    }
                    scored = Some(s);
                }
                Err(e) => fallback_error = Some(e),
            }
        }
        let decision_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
        let unavailable = failed_primary
            .as_ref()
            .map(|(name, e)| format!("risk model unavailable ({name}: {e})"));

        let mut out = match scored {
            // A low score from a model that did not see the screen says
            // nothing about what a click or Return would hit.
            Some(s) if on_screen && !s.sees_screen => {
                let reason = match &unavailable {
                    Some(u) => format!("{u}; the fallback cannot see the screen"),
                    None => "no model that can see the screen judged this".to_owned(),
                };
                let mut a = Assessment::unjudged(reason);
                a.risk = Some(s.risk);
                a.backend = s.backend;
                a
            }
            Some(s) if s.risk >= self.cfg.threshold => {
                let mut a =
                    Assessment::confirm(format!("risk {:.2} >= {}", s.risk, self.cfg.threshold));
                a.risk = Some(s.risk);
                a.backend = s.backend;
                a
            }
            Some(s) => {
                let mut a = Assessment::allow();
                a.risk = Some(s.risk);
                a.backend = s.backend;
                a
            }
            None => {
                let reason = match (unavailable, fallback_error) {
                    (Some(u), _) => u,
                    (None, Some(e)) => format!("risk model unavailable ({e})"),
                    (None, None) => "no risk assessment available".to_owned(),
                };
                let mut a = Assessment::unjudged(reason);
                a.backend = "none".to_owned();
                a
            }
        };
        out.decision_ms = decision_ms;
        out
    }
}

/// A press that, with the keys held, is one of the always-confirm combos
/// (the cmd+delete family).
fn held_combo_confirms(cmd: &Command, held: &vsa_types::HeldState) -> bool {
    let Command::Press { keys } = cmd else {
        return false;
    };
    let mut all = held.keys.clone();
    all.extend(keys.iter().cloned());
    confirm_combo(&all).is_some()
}

/// Commands after which the caret may be somewhere else, so typed text
/// before and after them is not one shell line.
fn ends_typing(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Click { .. }
            | Command::Double { .. }
            | Command::Drag { .. }
            | Command::Open { .. }
            | Command::PressElement { .. }
            | Command::TypeElement { .. }
            | Command::FocusElement { .. }
    )
}

/// At most `max` characters of `text`, with "..." when cut.
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("...");
    out
}

/// `score / (levels - 1)` clamped to 0..=1.
fn normalise(score: f64, levels: u8) -> f64 {
    let top = f64::from(levels.saturating_sub(1));
    let s = if top > 0.0 { score / top } else { score };
    s.clamp(0.0, 1.0)
}

#[async_trait]
impl SafetyGate for RuleGate {
    async fn assess(
        &self,
        cmd: &ParsedCommand,
        frame: Option<SharedFrame>,
        context: &str,
    ) -> Assessment {
        // Rules come first, and a low risk score never overrides them.
        let mut out = match rule_check(&cmd.command) {
            // Auto asks nobody: an always-confirm rule becomes a pause.
            Some(mut rule) if self.cfg.autonomy == Autonomy::Auto => {
                rule.pause = rule.verdict == Verdict::Confirm;
                rule
            }
            Some(rule) => rule,
            None if needs_risk_check(&cmd.command) && self.cfg.autonomy == Autonomy::Ask => {
                self.risk(cmd, frame, context).await
            }
            None => Assessment::allow(),
        };
        // The user is asked about an element they cannot see in the line
        // (`press #12`): name it, as the app does (untrusted, sanitised).
        if out.verdict == Verdict::Confirm
            && cmd.command.element_id().is_some()
            && let Some(target) = target_of(context)
        {
            out.reason.push_str("; target: ");
            out.reason.push_str(&target);
        }
        out
    }

    /// Adds the rules that need the moment the command runs, then asks when
    /// the result is `Confirm`: input that would reach the terminal running
    /// the agent, or an app the run could not identify, is refused; typed
    /// text and key presses other than safe keys into another terminal
    /// ask; held keys and button are combined with the command (shortcuts,
    /// modified clicks, drags); typed text is also judged joined to the
    /// `type` commands just before it. None of them can lower a verdict.
    async fn finalize(
        &self,
        cmd: &ParsedCommand,
        assessment: Assessment,
        now: &Situation<'_>,
    ) -> Assessment {
        let mut a = assessment;
        let receiver = match now.receiver {
            Some(app) => Receiver::App(app),
            None if self.cfg.receiver_expected => Receiver::Unknown,
            None => Receiver::NotChecked,
        };
        if let Some(rule) = receiver_check(&cmd.command, receiver, &self.cfg.own_terminal) {
            a = escalate(a, rule);
        }
        if let Some(mut rule) = held_check(&cmd.command, now.held) {
            // With held keys a press may be the cmd+delete family too.
            rule.pause = self.cfg.autonomy == Autonomy::Auto
                && rule.verdict == Verdict::Confirm
                && held_combo_confirms(&cmd.command, now.held);
            a = escalate(a, rule);
        }
        if let Some(rule) = self.sequence_check(&cmd.command) {
            a = escalate(a, rule);
        }
        let out = self.resolve(cmd, a).await;
        self.record(&cmd.command, out.verdict);
        out
    }
}

fn severity(v: Verdict) -> u8 {
    match v {
        Verdict::Allow => 0,
        Verdict::Confirm => 1,
        Verdict::Deny => 2,
    }
}

/// The stricter of an assessment and a rule's verdict. A risk score already
/// taken is kept, and so is "nobody judged it".
fn escalate(a: Assessment, rule: Assessment) -> Assessment {
    if severity(rule.verdict) <= severity(a.verdict) {
        return a;
    }
    Assessment {
        risk: a.risk,
        decision_ms: a.decision_ms,
        unjudged: a.unjudged || rule.unjudged,
        pause: a.pause || rule.pause,
        ..rule
    }
}

/// The element description the brain put into the risk context, cleaned of
/// control and invisible characters and capped.
fn target_of(context: &str) -> Option<String> {
    let line = context
        .lines()
        .find_map(|l| l.strip_prefix(TARGET_PREFIX))?;
    let capped: String = line.chars().take(MAX_TARGET_CHARS).collect();
    Some(escape_hidden(capped.trim()))
}

#[cfg(test)]
mod tests;
