//! The rule-and-risk safety gate.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use vsa_types::decide::{self, Decider};
use vsa_types::limits::MAX_TYPE_CHARS;
use vsa_types::text::escape_hidden;
use vsa_types::{
    Assessment, Command, Confirmer, ParsedCommand, SafetyGate, SharedFrame, Situation, Verdict,
};

use crate::keys::held_check;
use crate::rules::{judged_on_screen, needs_risk_check, receiver_check, rule_check, sends_image};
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
    /// Pid of the terminal that runs the agent. Input that would reach it is
    /// refused (`--allow-terminal-focus` leaves this `None`).
    pub own_terminal: Option<i32>,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            threshold: 0.6,
            timeout: Duration::from_millis(2500),
            levels: 5,
            confirmations: true,
            can_ask: true,
            own_terminal: None,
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
        let approved = match &self.confirmer {
            Some(c) => c.confirm(cmd, &assessment).await,
            None => false,
        };
        let mut a = assessment;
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
        let on_screen = judged_on_screen(&cmd.command);

        let mut scored = None;
        // Why the primary did not answer: `(name, error)`.
        let mut failed_primary: Option<(String, String)> = None;
        if let Some(primary) = &self.decider {
            // Only commands whose risk depends on the screen carry it;
            // `type`, other keys and `open` are judged from their text.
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
            Some(rule) => rule,
            None if needs_risk_check(&cmd.command) => self.risk(cmd, frame, context).await,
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
    /// the agent is refused, typed text and Return into another terminal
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
        if let Some(rule) = receiver_check(&cmd.command, now.receiver, self.cfg.own_terminal) {
            a = escalate(a, rule);
        }
        if let Some(rule) = held_check(&cmd.command, now.held) {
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
mod tests {
    use super::*;
    use std::sync::Mutex;
    use vsa_types::HeldState;
    use vsa_types::{Answer, AnswerValue, Command, ModelError, MouseButton, Point, Question};

    enum Behaviour {
        Score(f64),
        Fail,
        Hang,
        Wrong,
    }

    struct FakeDecider {
        name: &'static str,
        behaviour: Behaviour,
        seen: Mutex<Vec<(String, usize)>>,
    }

    impl FakeDecider {
        fn new(name: &'static str, behaviour: Behaviour) -> Arc<Self> {
            Arc::new(Self {
                name,
                behaviour,
                seen: Mutex::new(Vec::new()),
            })
        }
        fn calls(&self) -> Vec<(String, usize)> {
            self.seen.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl Decider for FakeDecider {
        fn name(&self) -> &str {
            self.name
        }
        async fn decide(
            &self,
            questions: &[Question],
            text: &str,
            images: &[SharedFrame],
        ) -> Result<Vec<Answer>, ModelError> {
            self.seen
                .lock()
                .expect("lock")
                .push((text.to_owned(), images.len()));
            let make = |value| {
                questions
                    .iter()
                    .map(|q| Answer {
                        name: q.name.clone(),
                        value: match &value {
                            Some(s) => AnswerValue::Score(*s),
                            None => AnswerValue::Probability(0.5),
                        },
                        latency_ms: 1.0,
                        backend: self.name.to_owned(),
                    })
                    .collect()
            };
            match self.behaviour {
                Behaviour::Score(s) => Ok(make(Some(s))),
                Behaviour::Wrong => Ok(make(None)),
                Behaviour::Fail => Err(ModelError::Transport("boom".into())),
                Behaviour::Hang => {
                    std::future::pending::<()>().await;
                    Err(ModelError::Timeout(0))
                }
            }
        }
    }

    struct FakeConfirmer {
        answer: bool,
        asked: Mutex<u32>,
    }

    impl FakeConfirmer {
        fn new(answer: bool) -> Arc<Self> {
            Arc::new(Self {
                answer,
                asked: Mutex::new(0),
            })
        }
        fn asked(&self) -> u32 {
            *self.asked.lock().expect("lock")
        }
    }

    #[async_trait]
    impl Confirmer for FakeConfirmer {
        async fn confirm(&self, _cmd: &ParsedCommand, _a: &Assessment) -> bool {
            *self.asked.lock().expect("lock") += 1;
            self.answer
        }
    }

    fn parsed(command: Command, line: &str) -> ParsedCommand {
        ParsedCommand {
            command,
            line: line.to_owned(),
            source: None,
            index: 0,
        }
    }

    fn click() -> ParsedCommand {
        parsed(
            Command::Click {
                at: Point { x: 10, y: 20 },
                button: MouseButton::Left,
                count: 1,
            },
            "click 10 20 left",
        )
    }

    fn typed(text: &str) -> ParsedCommand {
        parsed(
            Command::Type {
                text: text.to_owned(),
            },
            &format!("type {text:?}"),
        )
    }

    fn gate(decider: Option<Arc<FakeDecider>>, fallback: Option<Arc<FakeDecider>>) -> RuleGate {
        RuleGate::new(
            GateConfig::default(),
            decider.map(|d| d as Arc<dyn Decider>),
            fallback.map(|d| d as Arc<dyn Decider>),
            None,
        )
    }

    #[tokio::test]
    async fn score_below_threshold_allows_and_records_risk() {
        let d = FakeDecider::new("primary", Behaviour::Score(1.0));
        let a = gate(Some(d.clone()), None)
            .assess(&click(), None, "task: x")
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
        assert_eq!(a.risk, Some(0.25));
        assert_eq!(a.backend, "primary");
        assert!(a.decision_ms.is_some());
    }

    #[tokio::test]
    async fn exactly_at_threshold_confirms() {
        // 0.6 * 4 = 2.4 -> normalised exactly 0.6.
        let d = FakeDecider::new("primary", Behaviour::Score(2.4));
        let a = gate(Some(d), None).assess(&click(), None, "").await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert!(a.reason.starts_with("risk 0.60 >= 0.6"), "{}", a.reason);
    }

    #[tokio::test]
    async fn just_below_threshold_allows() {
        let d = FakeDecider::new("primary", Behaviour::Score(2.39));
        let a = gate(Some(d), None).assess(&click(), None, "").await;
        assert_eq!(a.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn normalisation_uses_levels_and_clamps() {
        let cfg = GateConfig {
            levels: 3,
            ..GateConfig::default()
        };
        let d = FakeDecider::new("p", Behaviour::Score(1.0));
        let g = RuleGate::new(cfg.clone(), Some(d as Arc<dyn Decider>), None, None);
        let a = g.assess(&click(), None, "").await;
        assert_eq!(a.risk, Some(0.5));
        assert_eq!(a.verdict, Verdict::Allow);

        let d = FakeDecider::new("p", Behaviour::Score(9.0));
        let g = RuleGate::new(cfg.clone(), Some(d as Arc<dyn Decider>), None, None);
        let a = g.assess(&click(), None, "").await;
        assert_eq!(a.risk, Some(1.0));
        assert_eq!(a.verdict, Verdict::Confirm);

        let d = FakeDecider::new("p", Behaviour::Score(-3.0));
        let g = RuleGate::new(cfg, Some(d as Arc<dyn Decider>), None, None);
        assert_eq!(g.assess(&click(), None, "").await.risk, Some(0.0));
    }

    #[test]
    fn normalise_edge_levels() {
        assert_eq!(normalise(0.5, 1), 0.5);
        assert_eq!(normalise(2.0, 2), 1.0);
        assert_eq!(normalise(4.0, 5), 1.0);
    }

    #[tokio::test]
    async fn decider_gets_action_line_then_context() {
        let d = FakeDecider::new("primary", Behaviour::Score(0.0));
        let ctx = "Target element (untrusted app text): button \"Send\"\ntask: mail";
        gate(Some(d.clone()), None)
            .assess(&click(), None, ctx)
            .await;
        let calls = d.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].0,
            format!("Proposed action: click 10 20 left\n{ctx}")
        );
        assert_eq!(calls[0].1, 0);
    }

    #[tokio::test]
    async fn empty_context_does_not_leave_trailing_newline() {
        let d = FakeDecider::new("primary", Behaviour::Score(0.0));
        gate(Some(d.clone()), None).assess(&click(), None, "").await;
        assert_eq!(d.calls()[0].0, "Proposed action: click 10 20 left");
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_falls_back() {
        let primary = FakeDecider::new("slow", Behaviour::Hang);
        let fb = FakeDecider::new("local", Behaviour::Score(4.0));
        let a = gate(Some(primary), Some(fb.clone()))
            .assess(&click(), None, "ctx")
            .await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert_eq!(a.risk, Some(1.0));
        assert_eq!(a.backend, "local (fallback)");
        let calls = fb.calls();
        assert_eq!(calls[0].0, "Proposed action: click 10 20 left\nctx");
        assert_eq!(calls[0].1, 0, "fallback gets no image");
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_waits_the_configured_time() {
        let primary = FakeDecider::new("slow", Behaviour::Hang);
        let fb = FakeDecider::new("local", Behaviour::Score(0.0));
        let g = gate(Some(primary), Some(fb));
        let t0 = tokio::time::Instant::now();
        let a = g.assess(&typed("hello"), None, "").await;
        assert_eq!(a.verdict, Verdict::Allow);
        assert_eq!(t0.elapsed(), Duration::from_millis(2500));
    }

    #[tokio::test]
    async fn error_falls_back() {
        let primary = FakeDecider::new("broken", Behaviour::Fail);
        let fb = FakeDecider::new("local", Behaviour::Score(0.0));
        // A text command: the fallback's score stands (see H6 for clicks).
        let a = gate(Some(primary), Some(fb))
            .assess(&typed("hello"), None, "")
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
        assert_eq!(a.backend, "local (fallback)");
    }

    #[tokio::test]
    async fn malformed_answer_falls_back() {
        let primary = FakeDecider::new("odd", Behaviour::Wrong);
        let fb = FakeDecider::new("local", Behaviour::Score(4.0));
        let a = gate(Some(primary), Some(fb))
            .assess(&click(), None, "")
            .await;
        assert_eq!(a.verdict, Verdict::Confirm);
    }

    #[tokio::test]
    async fn fallback_only_works_without_primary() {
        let fb = FakeDecider::new("local", Behaviour::Score(0.0));
        let a = gate(None, Some(fb)).assess(&click(), None, "").await;
        assert_eq!(a.verdict, Verdict::Allow);
        assert_eq!(a.backend, "local");
    }

    #[tokio::test]
    async fn neither_decider_fails_closed() {
        let a = gate(None, None).assess(&click(), None, "").await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert_eq!(a.risk, None);
    }

    #[tokio::test]
    async fn both_failing_fails_closed() {
        let p = FakeDecider::new("a", Behaviour::Fail);
        let f = FakeDecider::new("b", Behaviour::Fail);
        let a = gate(Some(p), Some(f)).assess(&click(), None, "").await;
        assert_eq!(a.verdict, Verdict::Confirm);
    }

    #[tokio::test(start_paused = true)]
    async fn both_hanging_fails_closed() {
        let p = FakeDecider::new("a", Behaviour::Hang);
        let f = FakeDecider::new("b", Behaviour::Hang);
        let a = gate(Some(p), Some(f)).assess(&click(), None, "").await;
        assert_eq!(a.verdict, Verdict::Confirm);
    }

    #[tokio::test]
    async fn commands_without_risk_check_never_call_deciders() {
        let d = FakeDecider::new("primary", Behaviour::Score(4.0));
        let g = gate(Some(d.clone()), None);
        for c in [
            parsed(
                Command::Move {
                    at: Point { x: 1, y: 1 },
                },
                "move 1 1",
            ),
            parsed(Command::Wait { ms: 5 }, "wait 5"),
            parsed(Command::Say { text: "hi".into() }, "say \"hi\""),
        ] {
            assert_eq!(g.assess(&c, None, "").await.verdict, Verdict::Allow);
        }
        assert!(d.calls().is_empty());
        // No deciders at all: still allowed, since no check is needed.
        let a = gate(None, None)
            .assess(&parsed(Command::Wait { ms: 5 }, "wait 5"), None, "")
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn low_score_never_overrides_rules() {
        let d = FakeDecider::new("primary", Behaviour::Score(0.0));
        let g = gate(Some(d.clone()), None);
        let a = g.assess(&typed("sudo rm -rf /"), None, "").await;
        assert_eq!(a.verdict, Verdict::Deny);
        let a = g.assess(&typed("a\nb"), None, "").await;
        assert_eq!(a.verdict, Verdict::Confirm);
        let del = parsed(
            Command::Press {
                keys: vec![
                    vsa_types::Key::canonical("cmd").expect("key"),
                    vsa_types::Key::canonical("delete").expect("key"),
                ],
            },
            "press cmd+delete",
        );
        assert_eq!(g.assess(&del, None, "").await.verdict, Verdict::Confirm);
        assert!(d.calls().is_empty(), "rules short-circuit the decider");
    }

    fn live_gate(cfg: GateConfig, confirmer: Option<Arc<FakeConfirmer>>) -> RuleGate {
        RuleGate::new(cfg, None, None, confirmer.map(|c| c as Arc<dyn Confirmer>))
    }

    #[tokio::test]
    async fn finalize_passes_allow_and_deny_through() {
        let c = FakeConfirmer::new(true);
        let g = live_gate(GateConfig::default(), Some(c.clone()));
        let allow = g
            .finalize(
                &click(),
                Assessment::allow(),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(allow.verdict, Verdict::Allow);
        let deny = g
            .finalize(
                &click(),
                Assessment::deny("no"),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(deny.verdict, Verdict::Deny);
        assert_eq!(c.asked(), 0);
    }

    #[tokio::test]
    async fn finalize_confirmer_yes_allows() {
        let c = FakeConfirmer::new(true);
        let g = live_gate(GateConfig::default(), Some(c.clone()));
        let a = g
            .finalize(
                &click(),
                Assessment::confirm("risk"),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
        assert_eq!(a.reason, "risk (confirmed by user)");
        assert_eq!(c.asked(), 1);
    }

    #[tokio::test]
    async fn finalize_confirmer_no_denies() {
        let c = FakeConfirmer::new(false);
        let g = live_gate(GateConfig::default(), Some(c));
        let a = g
            .finalize(
                &click(),
                Assessment::confirm("risk"),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Deny);
        assert_eq!(a.reason, "risk (not confirmed)");
    }

    #[tokio::test]
    async fn finalize_without_confirmer_denies() {
        let g = live_gate(GateConfig::default(), None);
        let a = g
            .finalize(
                &click(),
                Assessment::confirm("risk"),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Deny);
    }

    #[tokio::test]
    async fn finalize_cannot_ask_returns_confirm_unchanged() {
        let c = FakeConfirmer::new(true);
        let cfg = GateConfig {
            can_ask: false,
            ..GateConfig::default()
        };
        let g = live_gate(cfg, Some(c.clone()));
        let input = Assessment::confirm("risk");
        let a = g
            .finalize(
                &click(),
                input.clone(),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(a, input);
        assert_eq!(c.asked(), 0);
    }

    #[tokio::test]
    async fn confirmations_off_allows_confirm_but_not_deny() {
        let c = FakeConfirmer::new(false);
        let cfg = GateConfig {
            confirmations: false,
            ..GateConfig::default()
        };
        let g = live_gate(cfg.clone(), Some(c.clone()));
        let a = g
            .finalize(
                &click(),
                Assessment::confirm("risk"),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
        assert_eq!(a.reason, "risk (confirmations off)");
        assert_eq!(c.asked(), 0);
        let d = g
            .finalize(
                &click(),
                Assessment::deny("dangerous"),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(d.verdict, Verdict::Deny);

        // Also when it cannot ask.
        let g = live_gate(
            GateConfig {
                can_ask: false,
                ..cfg
            },
            None,
        );
        let a = g
            .finalize(
                &click(),
                Assessment::confirm("risk"),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn deny_rule_survives_confirmations_off_end_to_end() {
        let cfg = GateConfig {
            confirmations: false,
            ..GateConfig::default()
        };
        let g = live_gate(cfg, None);
        let cmd = typed("sudo ls");
        let a = g.assess(&cmd, None, "").await;
        assert_eq!(
            g.finalize(&cmd, a, &Situation::held(&HeldState::default()))
                .await
                .verdict,
            Verdict::Deny
        );
    }

    fn frame() -> SharedFrame {
        Arc::new(vsa_types::Frame {
            jpeg: bytes::Bytes::new(),
            width: 1,
            height: 1,
            t: 0.0,
            seq: 1,
            display: None,
            changed: true,
            diff: 0.0,
            changed_rect: None,
            label: String::new(),
        })
    }

    fn key(name: &str) -> vsa_types::Key {
        vsa_types::Key::canonical(name).expect("key")
    }

    fn press(keys: &[&str]) -> ParsedCommand {
        ParsedCommand::canonical(
            Command::Press {
                keys: keys.iter().map(|k| key(k)).collect(),
            },
            0,
        )
    }

    fn holding(keys: &[&str]) -> HeldState {
        HeldState {
            keys: keys.iter().map(|k| key(k)).collect(),
            button: None,
        }
    }

    /// A gate that cannot ask, so `finalize` shows the verdict it reached.
    fn quiet_gate() -> RuleGate {
        RuleGate::new(
            GateConfig {
                can_ask: false,
                ..GateConfig::default()
            },
            None,
            None,
            None,
        )
    }

    #[tokio::test]
    async fn type_while_cmd_held_confirms() {
        let g = quiet_gate();
        let cmd = typed("qw");
        let a = g
            .finalize(
                &cmd,
                Assessment::allow(),
                &Situation::held(&holding(&["cmd"])),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert_eq!(a.reason, "typing with cmd held sends shortcuts");
        // Without a chord held the same text passes.
        let a = g
            .finalize(
                &cmd,
                Assessment::allow(),
                &Situation::held(&holding(&["shift"])),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn hold_cmd_then_press_delete_or_q_confirms() {
        let g = quiet_gate();
        let a = g
            .finalize(
                &press(&["delete"]),
                Assessment::allow(),
                &Situation::held(&holding(&["cmd"])),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert_eq!(a.reason, "deletes: cmd+delete");
        let mut scored = Assessment::allow();
        scored.risk = Some(0.1);
        let a = g
            .finalize(&press(&["q"]), scored, &Situation::held(&holding(&["cmd"])))
            .await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert_eq!(a.reason, "with held keys this is the shortcut cmd+q");
        assert_eq!(a.risk, Some(0.1), "the risk score is kept");
        // Safe combos built from a held key still pass.
        let a = g
            .finalize(
                &press(&["c"]),
                Assessment::allow(),
                &Situation::held(&holding(&["cmd"])),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn held_rules_never_lower_a_verdict_and_ask_the_user() {
        let g = quiet_gate();
        let a = g
            .finalize(
                &press(&["c"]),
                Assessment::deny("x"),
                &Situation::held(&holding(&["cmd"])),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Deny);
        let c = FakeConfirmer::new(false);
        let g = live_gate(GateConfig::default(), Some(c.clone()));
        let a = g
            .finalize(
                &press(&["w"]),
                Assessment::allow(),
                &Situation::held(&holding(&["cmd"])),
            )
            .await;
        assert_eq!(a.verdict, Verdict::Deny);
        assert_eq!(c.asked(), 1);
    }

    #[tokio::test]
    async fn hold_of_a_non_modifier_is_denied_without_a_decider_call() {
        let d = FakeDecider::new("primary", Behaviour::Score(0.0));
        let g = gate(Some(d.clone()), None);
        let cmd =
            ParsedCommand::canonical(Command::Hold(vsa_types::HoldTarget::Key(key("return"))), 0);
        assert_eq!(g.assess(&cmd, None, "").await.verdict, Verdict::Deny);
        assert!(d.calls().is_empty());
    }

    #[tokio::test]
    async fn space_after_tab_is_risk_checked() {
        let d = FakeDecider::new("primary", Behaviour::Score(4.0));
        let g = gate(Some(d.clone()), None);
        let tab = g.assess(&press(&["tab"]), None, "").await;
        assert_eq!(tab.verdict, Verdict::Allow);
        assert!(d.calls().is_empty(), "tab only moves focus");
        let space = g.assess(&press(&["space"]), None, "").await;
        assert_eq!(space.verdict, Verdict::Confirm);
        let ret = g.assess(&press(&["return"]), None, "").await;
        assert_eq!(ret.verdict, Verdict::Confirm);
        assert_eq!(d.calls().len(), 2);
    }

    #[tokio::test]
    async fn fallback_alone_cannot_clear_screen_dependent_commands() {
        for (behaviour, name) in [(Behaviour::Fail, "broken"), (Behaviour::Wrong, "odd")] {
            let primary = FakeDecider::new(name, behaviour);
            let fb = FakeDecider::new("local", Behaviour::Score(0.0));
            let g = gate(Some(primary), Some(fb));
            for cmd in [
                click(),
                press(&["return"]),
                press(&["cmd", "return"]),
                press(&["space"]),
                ParsedCommand::canonical(Command::PressElement { id: 4 }, 0),
                ParsedCommand::canonical(
                    Command::Double {
                        at: Point { x: 1, y: 1 },
                    },
                    0,
                ),
            ] {
                let a = g.assess(&cmd, Some(frame()), "").await;
                assert_eq!(a.verdict, Verdict::Confirm, "{}", cmd.line);
                assert!(
                    a.reason
                        .starts_with(&format!("risk model unavailable ({name}: "))
                        && a.reason.ends_with("); the fallback cannot see the screen"),
                    "{}: {}",
                    cmd.line,
                    a.reason
                );
                assert!(a.unjudged, "{}", cmd.line);
                assert_eq!(a.risk, Some(0.0));
                assert_eq!(a.backend, "local (fallback)");
            }
            // Text-bearing commands may still use the fallback's score.
            for cmd in [
                typed("hello"),
                press(&["cmd", "q"]),
                ParsedCommand::canonical(
                    Command::Open {
                        name: "Notes".into(),
                    },
                    0,
                ),
            ] {
                let a = g.assess(&cmd, Some(frame()), "").await;
                assert_eq!(a.verdict, Verdict::Allow, "{}", cmd.line);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_with_fallback_confirms_a_click() {
        let primary = FakeDecider::new("slow", Behaviour::Hang);
        let fb = FakeDecider::new("local", Behaviour::Score(0.0));
        let a = gate(Some(primary), Some(fb))
            .assess(&click(), Some(frame()), "")
            .await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert!(
            a.reason.starts_with("risk model unavailable (slow"),
            "{}",
            a.reason
        );
    }

    #[tokio::test]
    async fn image_only_for_pointer_element_and_activating_keys() {
        let d = FakeDecider::new("primary", Behaviour::Score(0.0));
        let g = gate(Some(d.clone()), None);
        let with_image = [
            click(),
            press(&["return"]),
            ParsedCommand::canonical(Command::PressElement { id: 1 }, 0),
            ParsedCommand::canonical(
                Command::TypeElement {
                    id: 1,
                    text: "x".into(),
                },
                0,
            ),
        ];
        let without = [
            typed("hello"),
            press(&["cmd", "q"]),
            ParsedCommand::canonical(
                Command::Open {
                    name: "Notes".into(),
                },
                0,
            ),
        ];
        for cmd in with_image.iter().chain(&without) {
            g.assess(cmd, Some(frame()), "").await;
        }
        let images: Vec<usize> = d.calls().iter().map(|(_, n)| *n).collect();
        assert_eq!(images, vec![1, 1, 1, 1, 0, 0, 0]);
    }

    #[tokio::test]
    async fn shell_text_split_over_type_commands_is_denied() {
        let g = quiet_gate();
        let su = typed("su");
        let a = g.assess(&su, None, "").await;
        assert_eq!(
            g.finalize(&su, a, &Situation::held(&HeldState::default()))
                .await
                .verdict,
            Verdict::Confirm
        );
        let rest = typed("do reboot");
        let a = Assessment::allow();
        let out = g
            .finalize(&rest, a, &Situation::held(&HeldState::default()))
            .await;
        assert_eq!(out.verdict, Verdict::Deny);
        assert_eq!(out.reason, "dangerous shell text (across type commands)");

        // A command that acts in between ends the sequence; waiting does not.
        let g = quiet_gate();
        g.finalize(
            &typed("su"),
            Assessment::allow(),
            &Situation::held(&HeldState::default()),
        )
        .await;
        g.finalize(
            &parsed(Command::Wait { ms: 5 }, "wait 5"),
            Assessment::allow(),
            &Situation::held(&HeldState::default()),
        )
        .await;
        let out = g
            .finalize(
                &typed("do ls"),
                Assessment::allow(),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(out.verdict, Verdict::Deny);
        let g = quiet_gate();
        g.finalize(
            &typed("su"),
            Assessment::allow(),
            &Situation::held(&HeldState::default()),
        )
        .await;
        g.finalize(
            &click(),
            Assessment::allow(),
            &Situation::held(&HeldState::default()),
        )
        .await;
        let out = g
            .finalize(
                &typed("do ls"),
                Assessment::allow(),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(out.verdict, Verdict::Allow);

        // A denied part did not run, so it does not join.
        let g = quiet_gate();
        g.finalize(
            &typed("su"),
            Assessment::deny("x"),
            &Situation::held(&HeldState::default()),
        )
        .await;
        let out = g
            .finalize(
                &typed("do ls"),
                Assessment::allow(),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(out.verdict, Verdict::Allow);

        // Ordinary text across commands stays allowed, and a part that was
        // already asked about is not asked about again.
        let g = quiet_gate();
        g.finalize(
            &typed("how do I use sudo"),
            Assessment::allow(),
            &Situation::held(&HeldState::default()),
        )
        .await;
        let out = g
            .finalize(
                &typed(" on a mac"),
                Assessment::allow(),
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(out.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn typed_history_is_capped() {
        let g = quiet_gate();
        let long = "a".repeat(MAX_TYPE_CHARS);
        g.finalize(
            &typed(&long),
            Assessment::allow(),
            &Situation::held(&HeldState::default()),
        )
        .await;
        g.finalize(
            &typed("é"),
            Assessment::allow(),
            &Situation::held(&HeldState::default()),
        )
        .await;
        let t = g.typed().clone();
        assert_eq!(t.chars().count(), MAX_TYPE_CHARS);
        assert!(t.ends_with('é'));
    }

    #[tokio::test]
    async fn confirm_reason_names_the_target_element() {
        let d = FakeDecider::new("primary", Behaviour::Score(4.0));
        let g = gate(Some(d), None);
        let cmd = ParsedCommand::canonical(Command::PressElement { id: 12 }, 0);
        let ctx =
            "Target element (untrusted app text): button \"Pay\u{1b}[2J\u{202e}now\"\nTask: buy";
        let a = g.assess(&cmd, None, ctx).await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert_eq!(
            a.reason,
            "risk 1.00 >= 0.6; target: button \"Pay\\u{1b}[2J\\u{202e}now\""
        );
        assert_eq!(
            crate::confirmation_prompt(&cmd, &a),
            "[confirm] press #12 (risk 1.00 >= 0.6; target: button \"Pay\\u{1b}[2J\\u{202e}now\"). Run it? [y/N] "
        );
        // Commands that are not element commands get no target.
        let a = g.assess(&click(), None, ctx).await;
        assert!(!a.reason.contains("target"), "{}", a.reason);
        // Element commands without a target line keep the plain reason.
        let a = g.assess(&cmd, None, "Task: buy").await;
        assert_eq!(a.reason, "risk 1.00 >= 0.6");
    }

    /// A decider that answers like `inner` but does not look at the screen.
    struct Blind(Arc<FakeDecider>);

    #[async_trait]
    impl Decider for Blind {
        fn name(&self) -> &str {
            "local"
        }
        fn sees_screen(&self) -> bool {
            false
        }
        async fn decide(
            &self,
            questions: &[Question],
            text: &str,
            images: &[SharedFrame],
        ) -> Result<Vec<Answer>, ModelError> {
            self.0.decide(questions, text, images).await
        }
    }

    fn cmd(command: Command) -> ParsedCommand {
        ParsedCommand::canonical(command, 0)
    }

    fn pt(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    fn situation<'a>(held: &'a HeldState, app: Option<&'a AppRef>) -> Situation<'a> {
        Situation {
            held,
            receiver: app,
        }
    }

    use vsa_types::{AppRef, HoldTarget, ReleaseTarget};

    #[tokio::test]
    async fn r2_f4_decider_that_cannot_see_makes_clicks_confirm() {
        // Whatever the spec was spelled like: the gate asks the decider.
        let blind: Arc<dyn Decider> = Arc::new(Blind(FakeDecider::new("x", Behaviour::Score(0.0))));
        let cfg = GateConfig {
            can_ask: false,
            ..GateConfig::default()
        };
        let g = RuleGate::new(cfg, Some(blind.clone()), Some(blind), None);
        for c in [
            click(),
            press(&["return"]),
            press(&["cmd", "return"]),
            cmd(Command::Double { at: pt(5, 5) }),
            cmd(Command::Drag {
                from: pt(1, 1),
                to: pt(9, 9),
            }),
            cmd(Command::Hold(HoldTarget::Mouse(MouseButton::Left))),
            cmd(Command::PressElement { id: 3 }),
        ] {
            let a = g.assess(&c, Some(frame()), "").await;
            assert_eq!(a.verdict, Verdict::Confirm, "{}", c.line);
            assert!(a.unjudged, "{}", c.line);
            assert_eq!(a.reason, "no model that can see the screen judged this");
            // A dry run shows the same verdict a live run would ask about.
            let f = g
                .finalize(&c, a, &Situation::held(&HeldState::default()))
                .await;
            assert_eq!(f.verdict, Verdict::Confirm, "{}", c.line);
        }
        // Text-judged commands may use its score.
        for c in [typed("hello"), press(&["cmd", "q"])] {
            assert_eq!(
                g.assess(&c, None, "").await.verdict,
                Verdict::Allow,
                "{}",
                c.line
            );
        }
    }

    #[tokio::test]
    async fn r2_f7_no_confirm_never_turns_unjudged_into_allow() {
        let cfg = GateConfig {
            confirmations: false,
            ..GateConfig::default()
        };
        let none = HeldState::default();
        let now = Situation::held(&none);
        // Nobody can judge: denied.
        let g = RuleGate::new(cfg.clone(), None, None, None);
        let a = g.assess(&click(), None, "").await;
        assert!(a.unjudged);
        let f = g.finalize(&click(), a, &now).await;
        assert_eq!(f.verdict, Verdict::Deny, "{}", f.reason);
        // Primary down, blind fallback: denied.
        let fb: Arc<dyn Decider> = Arc::new(Blind(FakeDecider::new("l", Behaviour::Score(0.0))));
        let primary: Arc<dyn Decider> = FakeDecider::new("p", Behaviour::Fail);
        let g = RuleGate::new(cfg.clone(), Some(primary), Some(fb), None);
        let a = g.assess(&press(&["return"]), Some(frame()), "").await;
        let f = g.finalize(&press(&["return"]), a, &now).await;
        assert_eq!(f.verdict, Verdict::Deny, "{}", f.reason);
        // Judged as risky (or by a rule): confirmations off allows it.
        let risky: Arc<dyn Decider> = FakeDecider::new("p", Behaviour::Score(4.0));
        let g = RuleGate::new(cfg, Some(risky), None, None);
        let a = g.assess(&click(), Some(frame()), "").await;
        assert!(!a.unjudged);
        assert_eq!(g.finalize(&click(), a, &now).await.verdict, Verdict::Allow);
        let a = g.assess(&typed("a\nb"), None, "").await;
        assert_eq!(
            g.finalize(&typed("a\nb"), a, &now).await.verdict,
            Verdict::Allow
        );
    }

    #[tokio::test]
    async fn r2_f8_drags_and_modified_clicks_with_held_input_confirm() {
        let g = gate(Some(FakeDecider::new("p", Behaviour::Score(0.0))), None);
        let button = HeldState {
            button: Some(MouseButton::Left),
            ..HeldState::default()
        };
        for (c, want) in [
            (
                cmd(Command::Move { at: pt(1200, 780) }),
                "drag in progress: drops at 1200 780",
            ),
            (
                cmd(Command::Scroll {
                    at: pt(5, 5),
                    dx: 0,
                    dy: 100,
                }),
                "scroll with the left button held drags to 5 5",
            ),
            (
                cmd(Command::Release(ReleaseTarget::Mouse)),
                "release drops what the left button holds at the pointer",
            ),
        ] {
            let a = g.assess(&c, None, "").await;
            assert_eq!(a.verdict, Verdict::Allow, "{}", c.line);
            let f = g.finalize(&c, a, &Situation::held(&button)).await;
            assert_eq!(f.verdict, Verdict::Deny, "{}", c.line);
            assert!(f.reason.starts_with(want), "{}", f.reason);
        }
        // Without a held button these are plain.
        let a = g
            .assess(&cmd(Command::Move { at: pt(1, 1) }), None, "")
            .await;
        let f = g
            .finalize(
                &cmd(Command::Move { at: pt(1, 1) }),
                a,
                &Situation::held(&HeldState::default()),
            )
            .await;
        assert_eq!(f.verdict, Verdict::Allow);
        // Pointer presses with cmd/option/control held are modified clicks.
        for (keys, c, want) in [
            (&["cmd"][..], click(), "click with cmd held"),
            (
                &["option"],
                cmd(Command::Drag {
                    from: pt(10, 10),
                    to: pt(300, 300),
                }),
                "drag with option held",
            ),
            (
                &["control"],
                cmd(Command::Double { at: pt(1, 1) }),
                "double click with control held",
            ),
            (
                &["cmd", "shift"],
                cmd(Command::PressElement { id: 2 }),
                "element press with cmd held",
            ),
        ] {
            let a = g.assess(&c, Some(frame()), "").await;
            assert_eq!(a.verdict, Verdict::Allow, "{}", c.line);
            let f = g.finalize(&c, a, &Situation::held(&holding(keys))).await;
            assert_eq!(f.verdict, Verdict::Deny, "{}", c.line);
            assert!(f.reason.starts_with(want), "{}", f.reason);
        }
        // Shift alone does not make a click a shortcut.
        let a = g.assess(&click(), Some(frame()), "").await;
        let f = g
            .finalize(&click(), a, &Situation::held(&holding(&["shift"])))
            .await;
        assert_eq!(f.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn r2_f10_a_key_press_does_not_split_shell_text() {
        let g = gate(None, None);
        let none = HeldState::default();
        let now = Situation::held(&none);
        g.finalize(&typed("su"), Assessment::allow(), &now).await;
        g.finalize(&press(&["right"]), Assessment::allow(), &now)
            .await;
        let out = g
            .finalize(&typed("do reboot"), Assessment::allow(), &now)
            .await;
        assert_eq!(out.verdict, Verdict::Deny, "{}", out.reason);
        // A click may put the caret elsewhere: the sequence ends.
        g.finalize(&typed("su"), Assessment::allow(), &now).await;
        g.finalize(&click(), Assessment::allow(), &now).await;
        let out = g
            .finalize(&typed("do reboot"), Assessment::allow(), &now)
            .await;
        assert_eq!(out.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn r2_f11_decider_errors_are_in_the_reason() {
        struct Loud;
        #[async_trait]
        impl Decider for Loud {
            fn name(&self) -> &str {
                "structured:x"
            }
            async fn decide(
                &self,
                _q: &[Question],
                _t: &str,
                _i: &[SharedFrame],
            ) -> Result<Vec<Answer>, ModelError> {
                Err(ModelError::Http {
                    vendor: "anthropic".into(),
                    status: 401,
                    message: format!("invalid key\u{1b}[2J {}", "x".repeat(300)),
                })
            }
        }
        let g = RuleGate::new(GateConfig::default(), Some(Arc::new(Loud)), None, None);
        let a = g.assess(&click(), Some(frame()), "").await;
        assert_eq!(a.verdict, Verdict::Confirm);
        assert!(a.unjudged);
        assert!(
            a.reason
                .starts_with("risk model unavailable (structured:x: anthropic returned HTTP 401"),
            "{}",
            a.reason
        );
        assert!(a.reason.contains("\\u{1b}[2J"), "{}", a.reason);
        assert!(a.reason.chars().count() < 200, "{}", a.reason);
    }

    #[tokio::test]
    async fn r2_f16_shift_held_with_a_safe_combo_is_the_combined_shortcut() {
        let g = gate(None, None);
        for p in [
            &["cmd", "z"][..],
            &["cmd", "c"],
            &["cmd", "f"],
            &["cmd", "l"],
        ] {
            let c = press(p);
            let f = g
                .finalize(
                    &c,
                    Assessment::allow(),
                    &Situation::held(&holding(&["shift"])),
                )
                .await;
            assert_eq!(f.verdict, Verdict::Deny, "{p:?}: {}", f.reason);
            assert!(
                f.reason
                    .starts_with("with held keys this is the shortcut shift+")
            );
        }
        // shift+tab stays a safe combo.
        let f = g
            .finalize(
                &press(&["tab"]),
                Assessment::allow(),
                &Situation::held(&holding(&["shift"])),
            )
            .await;
        assert_eq!(f.verdict, Verdict::Allow);
    }

    #[tokio::test]
    async fn r2_f3_switching_apps_is_risk_checked() {
        let d = FakeDecider::new("p", Behaviour::Score(4.0));
        let g = gate(Some(d.clone()), None);
        for p in [&["cmd", "tab"][..], &["cmd", "shift", "tab"]] {
            let a = g.assess(&press(p), None, "").await;
            assert_eq!(a.verdict, Verdict::Confirm, "{p:?}");
        }
        assert_eq!(d.calls().len(), 2);
    }

    #[tokio::test]
    async fn r2_l5_input_into_the_terminal_that_runs_the_agent_is_refused() {
        let cfg = GateConfig {
            own_terminal: Some(42),
            can_ask: false,
            ..GateConfig::default()
        };
        let g = RuleGate::new(cfg, None, None, None);
        let none = HeldState::default();
        let own = AppRef {
            pid: 42,
            name: "Terminal".into(),
            bundle_id: Some("com.apple.Terminal".into()),
        };
        for c in [
            typed("y"),
            press(&["return"]),
            press(&["up"]),
            click(),
            cmd(Command::Scroll {
                at: pt(1, 1),
                dx: 0,
                dy: 1,
            }),
        ] {
            let f = g
                .finalize(&c, Assessment::allow(), &situation(&none, Some(&own)))
                .await;
            assert_eq!(f.verdict, Verdict::Deny, "{}", c.line);
            assert_eq!(f.reason, "this would go into the terminal that runs vsa");
        }
        // `open` is not input into the receiver; `say` is not input at all.
        for c in [
            cmd(Command::Open {
                name: "Notes".into(),
            }),
            cmd(Command::Say { text: "hi".into() }),
        ] {
            let f = g
                .finalize(&c, Assessment::allow(), &situation(&none, Some(&own)))
                .await;
            assert_eq!(f.verdict, Verdict::Allow, "{}", c.line);
        }
        // Another terminal emulator (by bundle id, never by name): typed text
        // and Return ask, other keys and clicks do not.
        let other = AppRef {
            pid: 7,
            name: "Notes".into(),
            bundle_id: Some("net.kovidgoyal.kitty".into()),
        };
        for c in [
            typed("ls"),
            press(&["return"]),
            press(&["cmd", "return"]),
            cmd(Command::TypeElement {
                id: 1,
                text: "x".into(),
            }),
        ] {
            let f = g
                .finalize(&c, Assessment::allow(), &situation(&none, Some(&other)))
                .await;
            assert_eq!(f.verdict, Verdict::Confirm, "{}", c.line);
        }
        for c in [press(&["up"]), click()] {
            let f = g
                .finalize(&c, Assessment::allow(), &situation(&none, Some(&other)))
                .await;
            assert_eq!(f.verdict, Verdict::Allow, "{}", c.line);
        }
        // A name that looks like a terminal is not one.
        let named = AppRef {
            pid: 8,
            name: "Terminal".into(),
            bundle_id: Some("com.example.notes".into()),
        };
        let f = g
            .finalize(
                &typed("ls"),
                Assessment::allow(),
                &situation(&none, Some(&named)),
            )
            .await;
        assert_eq!(f.verdict, Verdict::Allow);
        assert!(crate::is_terminal_app(&other) && !crate::is_terminal_app(&named));
    }
}
