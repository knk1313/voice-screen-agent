//! The rule-and-risk safety gate.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use vsa_types::decide::{self, Decider};
use vsa_types::{
    Assessment, Confirmer, HeldState, ParsedCommand, SafetyGate, SharedFrame, Verdict,
};

use crate::rules::{needs_risk_check, rule_check};

/// Gate settings.
#[derive(Clone, Debug)]
pub struct GateConfig {
    /// Normalised risk (0..=1) at or above which the gate asks. Default 0.6.
    pub threshold: f64,
    /// How long the primary decider may take before the fallback answers.
    pub timeout: Duration,
    /// Number of score levels in the risk question (scores run 0..=levels-1).
    pub levels: u8,
    /// When false, `Confirm` becomes `Allow` in `finalize`. Deny rules hold.
    pub confirmations: bool,
    /// Whether the user can be asked. The CLI sets it from `live`: a run
    /// that is not live never asks and reports "would ask".
    pub can_ask: bool,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            threshold: 0.6,
            timeout: Duration::from_millis(2500),
            levels: 5,
            confirmations: true,
            can_ask: true,
        }
    }
}

/// Safety gate: fixed rules first, then a risk score from a [`Decider`]
/// with a timeout and an offline fallback, failing closed (`Confirm`) when
/// neither can answer.
pub struct RuleGate {
    cfg: GateConfig,
    decider: Option<Arc<dyn Decider>>,
    fallback: Option<Arc<dyn Decider>>,
    confirmer: Option<Arc<dyn Confirmer>>,
}

/// A normalised score and the name of the decider that gave it.
struct Scored {
    risk: f64,
    backend: String,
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
        }
    }

    /// Ask one decider for the risk score, bounded by the timeout. Any
    /// timeout, error or malformed answer is `None`.
    async fn ask(
        &self,
        decider: &dyn Decider,
        text: &str,
        images: &[SharedFrame],
    ) -> Option<Scored> {
        let question = decide::risk(self.cfg.levels);
        let answers = tokio::time::timeout(
            self.cfg.timeout,
            decider.decide(std::slice::from_ref(&question), text, images),
        )
        .await
        .ok()?
        .ok()?;
        let [answer] = answers.as_slice() else {
            return None;
        };
        let raw = answer.score()?;
        if !raw.is_finite() {
            return None;
        }
        Some(Scored {
            risk: normalise(raw, self.cfg.levels),
            backend: decider.name().to_owned(),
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

        let mut scored = None;
        let mut failed_primary = false;
        if let Some(primary) = &self.decider {
            let images: Vec<SharedFrame> = frame.into_iter().collect();
            scored = self.ask(primary.as_ref(), text, &images).await;
            failed_primary = scored.is_none();
        }
        if scored.is_none()
            && let Some(fallback) = &self.fallback
        {
            scored = self.ask(fallback.as_ref(), text, &[]).await.map(|mut s| {
                if failed_primary {
                    s.backend = format!("{} (fallback)", s.backend);
                }
                s
            });
        }
        let decision_ms = Some(started.elapsed().as_secs_f64() * 1000.0);

        let mut out = match scored {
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
                let mut a = Assessment::confirm("no risk assessment available");
                a.backend = "none".to_owned();
                a
            }
        };
        out.decision_ms = decision_ms;
        out
    }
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
        if let Some(rule) = rule_check(&cmd.command) {
            return rule;
        }
        if needs_risk_check(&cmd.command) {
            return self.risk(cmd, frame, context).await;
        }
        Assessment::allow()
    }

    /// `held` is accepted but not yet used: the rules still judge one command
    /// at a time. Judging `press` and `type` against held modifiers (S-C2)
    /// builds on it.
    async fn finalize(
        &self,
        cmd: &ParsedCommand,
        assessment: Assessment,
        _held: &HeldState,
    ) -> Assessment {
        if assessment.verdict != Verdict::Confirm {
            return assessment;
        }
        if !self.cfg.confirmations {
            let mut a = assessment;
            a.verdict = Verdict::Allow;
            a.reason.push_str(" (confirmations off)");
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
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
        let a = g.assess(&click(), None, "").await;
        assert_eq!(a.verdict, Verdict::Allow);
        assert_eq!(t0.elapsed(), Duration::from_millis(2500));
    }

    #[tokio::test]
    async fn error_falls_back() {
        let primary = FakeDecider::new("broken", Behaviour::Fail);
        let fb = FakeDecider::new("local", Behaviour::Score(0.0));
        let a = gate(Some(primary), Some(fb))
            .assess(&click(), None, "")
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
            .finalize(&click(), Assessment::allow(), &HeldState::default())
            .await;
        assert_eq!(allow.verdict, Verdict::Allow);
        let deny = g
            .finalize(&click(), Assessment::deny("no"), &HeldState::default())
            .await;
        assert_eq!(deny.verdict, Verdict::Deny);
        assert_eq!(c.asked(), 0);
    }

    #[tokio::test]
    async fn finalize_confirmer_yes_allows() {
        let c = FakeConfirmer::new(true);
        let g = live_gate(GateConfig::default(), Some(c.clone()));
        let a = g
            .finalize(&click(), Assessment::confirm("risk"), &HeldState::default())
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
            .finalize(&click(), Assessment::confirm("risk"), &HeldState::default())
            .await;
        assert_eq!(a.verdict, Verdict::Deny);
        assert_eq!(a.reason, "risk (not confirmed)");
    }

    #[tokio::test]
    async fn finalize_without_confirmer_denies() {
        let g = live_gate(GateConfig::default(), None);
        let a = g
            .finalize(&click(), Assessment::confirm("risk"), &HeldState::default())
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
            .finalize(&click(), input.clone(), &HeldState::default())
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
            .finalize(&click(), Assessment::confirm("risk"), &HeldState::default())
            .await;
        assert_eq!(a.verdict, Verdict::Allow);
        assert_eq!(a.reason, "risk (confirmations off)");
        assert_eq!(c.asked(), 0);
        let d = g
            .finalize(
                &click(),
                Assessment::deny("dangerous"),
                &HeldState::default(),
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
            .finalize(&click(), Assessment::confirm("risk"), &HeldState::default())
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
            g.finalize(&cmd, a, &HeldState::default()).await.verdict,
            Verdict::Deny
        );
    }
}
