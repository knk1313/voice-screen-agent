//! Tests of the rule-and-risk gate.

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
    // A text command: the fallback's score stands (clicks: below).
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
    let cmd = ParsedCommand::canonical(Command::Hold(vsa_types::HoldTarget::Key(key("return"))), 0);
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
            press(&["cmd", "c"]),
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
async fn image_only_for_pointer_element_and_key_presses() {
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
        press(&["cmd", "q"]),
    ];
    let without = [
        typed("hello"),
        press(&["cmd", "c"]),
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
    assert_eq!(images, vec![1, 1, 1, 1, 1, 0, 0]);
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
    let ctx = "Target element (untrusted app text): button \"Pay\u{1b}[2J\u{202e}now\"\nTask: buy";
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
async fn decider_that_cannot_see_makes_clicks_confirm() {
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
    // Key presses other than safe ones depend on the screen too.
    for c in [press(&["cmd", "q"]), press(&["delete"])] {
        let a = g.assess(&c, Some(frame()), "").await;
        assert_eq!(a.verdict, Verdict::Confirm, "{}", c.line);
        assert!(a.unjudged, "{}", c.line);
    }
    // Text-judged commands may use its score.
    for c in [typed("hello")] {
        assert_eq!(
            g.assess(&c, None, "").await.verdict,
            Verdict::Allow,
            "{}",
            c.line
        );
    }
}

#[tokio::test]
async fn no_confirm_never_turns_unjudged_into_allow() {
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
async fn drags_and_modified_clicks_with_held_input_confirm() {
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
async fn a_key_press_does_not_split_shell_text() {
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
async fn decider_errors_are_in_the_reason() {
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
async fn shift_held_with_a_safe_combo_is_the_combined_shortcut() {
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
async fn switching_apps_is_risk_checked() {
    let d = FakeDecider::new("p", Behaviour::Score(4.0));
    let g = gate(Some(d.clone()), None);
    for p in [&["cmd", "tab"][..], &["cmd", "shift", "tab"]] {
        let a = g.assess(&press(p), None, "").await;
        assert_eq!(a.verdict, Verdict::Confirm, "{p:?}");
    }
    assert_eq!(d.calls().len(), 2);
}

#[tokio::test]
async fn input_into_the_terminal_that_runs_the_agent_is_refused() {
    let cfg = GateConfig {
        own_terminal: vec![42],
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
    // and key presses ask; safe keys do not.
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
    for c in [press(&["up"]), press(&["cmd", "c"])] {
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

fn terminal_app() -> AppRef {
    AppRef {
        pid: 500,
        name: "Terminal".into(),
        bundle_id: Some("com.apple.Terminal".into()),
    }
}

fn line(text: &str) -> ParsedCommand {
    let keys = |t: &str| -> Vec<vsa_types::Key> {
        t.split('+')
            .map(|k| vsa_types::Key::canonical(k).expect("key"))
            .collect()
    };
    match text.split_once(' ') {
        Some(("press", k)) => cmd(Command::Press { keys: keys(k) }),
        Some(("type", t)) => typed(t),
        _ => panic!("unsupported test line {text}"),
    }
}

/// Assess and finalize `lines` one after another with `receiver`.
async fn judge(g: &RuleGate, receiver: Option<&AppRef>, lines: &[&str]) -> Vec<Assessment> {
    let held = HeldState::default();
    let mut out = Vec::new();
    for l in lines {
        let c = line(l);
        let a = g.assess(&c, Some(frame()), "Task: tidy up\nRecent: ").await;
        out.push(g.finalize(&c, a, &situation(&held, receiver)).await);
    }
    out
}

#[tokio::test]
async fn every_key_press_into_another_terminal_asks() {
    let cfg = GateConfig {
        can_ask: false,
        own_terminal: vec![300],
        ..GateConfig::default()
    };
    let terminal = terminal_app();
    let asks = [
        "type ls",
        "press return",
        "press c",
        "press u",
        "press space",
        "press control+m",
        "press control+j",
        "press control+o",
        "press cmd+v",
        "press control+c",
        "press shift+return",
    ];
    let seeing = FakeDecider::new("seeing", Behaviour::Score(0.0));
    let blind: Arc<dyn Decider> = Arc::new(Blind(FakeDecider::new("x", Behaviour::Score(0.0))));
    for g in [
        RuleGate::new(cfg.clone(), Some(seeing), None, None),
        RuleGate::new(cfg.clone(), Some(blind), None, None),
    ] {
        for (l, a) in asks.iter().zip(judge(&g, Some(&terminal), &asks).await) {
            assert_eq!(a.verdict, Verdict::Confirm, "{l}: {}", a.reason);
        }
        let safe = ["press up", "press tab", "press escape", "press cmd+c"];
        for (l, a) in safe.iter().zip(judge(&g, Some(&terminal), &safe).await) {
            assert_eq!(a.verdict, Verdict::Allow, "{l}: {}", a.reason);
        }
    }
    let seeing = FakeDecider::new("seeing", Behaviour::Score(0.0));
    let g = RuleGate::new(cfg, Some(seeing), None, None);
    let asked = judge(&g, Some(&terminal), &["press c"]).await;
    assert_eq!(
        asked[0].reason,
        "Terminal is a terminal: this runs as shell"
    );
}

#[tokio::test]
async fn presses_that_send_or_delete_are_judged_on_the_screen() {
    let cfg = GateConfig {
        can_ask: false,
        ..GateConfig::default()
    };
    let lines = [
        "press cmd+shift+d",
        "press delete",
        "press cmd+d",
        "press cmd+x",
        "press option+delete",
        "press f5",
        "press y",
    ];
    let seeing = FakeDecider::new("seeing", Behaviour::Score(0.0));
    let g = RuleGate::new(cfg.clone(), Some(seeing.clone()), None, None);
    for (l, a) in lines.iter().zip(judge(&g, None, &lines).await) {
        assert_eq!(a.verdict, Verdict::Allow, "{l}: {}", a.reason);
    }
    let images: Vec<usize> = seeing.calls().iter().map(|(_, n)| *n).collect();
    assert_eq!(images, vec![1; lines.len()]);
    // A decider that cannot see the screen cannot clear them.
    let blind: Arc<dyn Decider> = Arc::new(Blind(FakeDecider::new("x", Behaviour::Score(0.0))));
    let g = RuleGate::new(cfg, Some(blind), None, None);
    for (l, a) in lines.iter().zip(judge(&g, None, &lines).await) {
        assert_eq!(a.verdict, Verdict::Confirm, "{l}: {}", a.reason);
        assert!(a.unjudged, "{l}");
    }
}

#[tokio::test]
async fn an_unknown_receiver_in_a_live_run_refuses_input() {
    let cfg = GateConfig {
        can_ask: false,
        own_terminal: vec![300],
        receiver_expected: true,
        ..GateConfig::default()
    };
    let seeing = FakeDecider::new("seeing", Behaviour::Score(0.0));
    let g = RuleGate::new(cfg.clone(), Some(seeing), None, None);
    let lines = ["type y", "press return", "press control+m", "press up"];
    for (l, a) in lines.iter().zip(judge(&g, None, &lines).await) {
        assert_eq!(a.verdict, Verdict::Deny, "{l}: {}", a.reason);
        assert!(
            a.reason.starts_with("cannot tell which app"),
            "{}",
            a.reason
        );
    }
    let none = HeldState::default();
    for c in [
        click(),
        cmd(Command::Scroll {
            at: pt(5, 5),
            dx: 0,
            dy: 10,
        }),
    ] {
        let f = g
            .finalize(&c, Assessment::allow(), &situation(&none, None))
            .await;
        assert_eq!(f.verdict, Verdict::Deny, "{}", c.line);
    }
    // Not input: still allowed.
    for c in [
        cmd(Command::Open {
            name: "Notes".into(),
        }),
        cmd(Command::Move { at: pt(1, 1) }),
        cmd(Command::Wait { ms: 5 }),
        cmd(Command::Release(ReleaseTarget::All)),
    ] {
        let f = g
            .finalize(&c, Assessment::allow(), &situation(&none, None))
            .await;
        assert_eq!(f.verdict, Verdict::Allow, "{}", c.line);
    }
    // A run that does not read the receiver (not live) is not affected.
    let g = RuleGate::new(
        GateConfig {
            receiver_expected: false,
            ..cfg
        },
        None,
        None,
        None,
    );
    let f = g
        .finalize(&typed("y"), Assessment::allow(), &situation(&none, None))
        .await;
    assert_eq!(f.verdict, Verdict::Allow);
}

#[tokio::test]
async fn every_pid_of_the_own_terminal_is_refused() {
    let cfg = GateConfig {
        can_ask: false,
        own_terminal: vec![42, 77],
        ..GateConfig::default()
    };
    let g = RuleGate::new(cfg, None, None, None);
    let none = HeldState::default();
    for pid in [42, 77] {
        let app = AppRef {
            pid,
            name: "iTerm2".into(),
            bundle_id: Some("com.googlecode.iterm2".into()),
        };
        let f = g
            .finalize(
                &typed("y"),
                Assessment::allow(),
                &situation(&none, Some(&app)),
            )
            .await;
        assert_eq!(f.verdict, Verdict::Deny, "{pid}");
        assert_eq!(f.reason, "this would go into the terminal that runs vsa");
    }
}

#[tokio::test]
async fn pointer_presses_into_another_terminal_ask() {
    // A middle click pastes in many terminals, and a click can reach a
    // Paste menu item: whatever the decider thinks of the screen.
    let cfg = GateConfig {
        can_ask: false,
        own_terminal: vec![300],
        ..GateConfig::default()
    };
    let terminal = terminal_app();
    let asks = [
        click(),
        cmd(Command::Click {
            at: pt(640, 400),
            button: MouseButton::Middle,
            count: 1,
        }),
        cmd(Command::Click {
            at: pt(640, 400),
            button: MouseButton::Right,
            count: 1,
        }),
        cmd(Command::Double { at: pt(640, 400) }),
        cmd(Command::Drag {
            from: pt(100, 100),
            to: pt(640, 400),
        }),
        cmd(Command::Hold(HoldTarget::Mouse(MouseButton::Left))),
        cmd(Command::PressElement { id: 1 }),
    ];
    let pass = [
        cmd(Command::Move { at: pt(640, 400) }),
        cmd(Command::Scroll {
            at: pt(640, 400),
            dx: 0,
            dy: 200,
        }),
        cmd(Command::Release(ReleaseTarget::Mouse)),
    ];
    let seeing = FakeDecider::new("seeing", Behaviour::Score(0.0));
    let g = RuleGate::new(cfg, Some(seeing), None, None);
    let held = HeldState::default();
    for c in &asks {
        let a = g.assess(c, Some(frame()), "Task: tidy up\nRecent: ").await;
        let f = g.finalize(c, a, &situation(&held, Some(&terminal))).await;
        assert_eq!(f.verdict, Verdict::Confirm, "{}: {}", c.line, f.reason);
        assert!(
            f.reason.starts_with("Terminal is a terminal"),
            "{}",
            f.reason
        );
    }
    for c in &pass {
        let a = g.assess(c, Some(frame()), "Task: tidy up\nRecent: ").await;
        let f = g.finalize(c, a, &situation(&held, Some(&terminal))).await;
        assert_eq!(f.verdict, Verdict::Allow, "{}: {}", c.line, f.reason);
    }
}

#[tokio::test]
async fn an_assessment_says_whether_the_user_was_asked() {
    let c = FakeConfirmer::new(true);
    let g = live_gate(GateConfig::default(), Some(c.clone()));
    let held = HeldState::default();
    let asked = g
        .finalize(
            &click(),
            Assessment::confirm("risk"),
            &Situation::held(&held),
        )
        .await;
    assert!(asked.asked);
    // A rule in `finalize` that raises the verdict asks too.
    let raised = g
        .finalize(
            &click(),
            Assessment::allow(),
            &Situation::held(&holding(&["cmd"])),
        )
        .await;
    assert_eq!(raised.verdict, Verdict::Allow, "{}", raised.reason);
    assert!(raised.asked);
    let no = live_gate(GateConfig::default(), Some(FakeConfirmer::new(false)));
    let refused = no
        .finalize(
            &click(),
            Assessment::confirm("risk"),
            &Situation::held(&held),
        )
        .await;
    assert_eq!(refused.verdict, Verdict::Deny);
    assert!(refused.asked);
    let passed = g
        .finalize(&click(), Assessment::allow(), &Situation::held(&held))
        .await;
    assert!(!passed.asked);
    // Nobody to ask: not asked.
    let alone = live_gate(GateConfig::default(), None);
    let unasked = alone
        .finalize(
            &click(),
            Assessment::confirm("risk"),
            &Situation::held(&held),
        )
        .await;
    assert!(!unasked.asked);
    assert_eq!(c.asked(), 2);
}

fn auto_gate(decider: Arc<FakeDecider>, confirmer: Arc<FakeConfirmer>) -> RuleGate {
    RuleGate::new(
        GateConfig {
            autonomy: Autonomy::Auto,
            own_terminal: vec![300],
            receiver_expected: true,
            ..GateConfig::default()
        },
        Some(decider as Arc<dyn Decider>),
        Some(FakeDecider::new("fallback", Behaviour::Score(4.0)) as Arc<dyn Decider>),
        Some(confirmer as Arc<dyn Confirmer>),
    )
}

fn text_edit() -> AppRef {
    AppRef {
        pid: 400,
        name: "TextEdit".into(),
        bundle_id: Some("com.apple.TextEdit".into()),
    }
}

#[tokio::test]
async fn auto_makes_no_risk_calls_and_never_asks() {
    let d = FakeDecider::new("primary", Behaviour::Score(4.0));
    let c = FakeConfirmer::new(false);
    let g = auto_gate(d.clone(), c.clone());
    let held = HeldState::default();
    let app = text_edit();
    let now = Situation {
        held: &held,
        receiver: Some(&app),
    };
    for cmd in [
        click(),
        typed("hello"),
        press(&["return"]),
        press(&["cmd", "a"]),
    ] {
        let a = g.assess(&cmd, Some(frame()), "").await;
        assert_eq!(a.verdict, Verdict::Allow, "{}", cmd.line);
        assert!(a.risk.is_none(), "{}", cmd.line);
        let f = g.finalize(&cmd, a, &now).await;
        assert_eq!(f.verdict, Verdict::Allow, "{}: {}", cmd.line, f.reason);
        assert!(!f.asked);
    }
    // A rule that would ask in Ask mode (a line break) runs without a prompt.
    let multi = typed("a\nb");
    let a = g.assess(&multi, None, "").await;
    let f = g.finalize(&multi, a, &now).await;
    assert_eq!(f.verdict, Verdict::Allow, "{}", f.reason);
    assert!(f.reason.contains("autonomy auto"), "{}", f.reason);
    assert!(d.calls().is_empty(), "no decider call in auto");
    assert_eq!(c.asked(), 0, "nobody is asked in auto");
}

#[tokio::test]
async fn auto_keeps_the_hard_deny_rules() {
    let d = FakeDecider::new("primary", Behaviour::Score(0.0));
    let c = FakeConfirmer::new(true);
    let g = auto_gate(d.clone(), c.clone());
    let held = HeldState::default();
    let app = text_edit();
    let into_app = Situation {
        held: &held,
        receiver: Some(&app),
    };
    // Dangerous shell text.
    let cmd = typed("sudo rm -rf /");
    let a = g.assess(&cmd, None, "").await;
    assert_eq!(g.finalize(&cmd, a, &into_app).await.verdict, Verdict::Deny);
    // Split over two type commands.
    let first = typed("su");
    let a = g.assess(&first, None, "").await;
    assert_eq!(
        g.finalize(&first, a, &into_app).await.verdict,
        Verdict::Allow
    );
    let rest = typed("do reboot");
    let a = g.assess(&rest, None, "").await;
    assert_eq!(g.finalize(&rest, a, &into_app).await.verdict, Verdict::Deny);
    // Input to the host terminal (or app) and to an app nobody can name.
    let own = AppRef {
        pid: 300,
        name: "VoiceScreenAgent".into(),
        bundle_id: None,
    };
    let into_host = Situation {
        held: &held,
        receiver: Some(&own),
    };
    let unknown = Situation::held(&held);
    for now in [into_host, unknown] {
        let a = g.assess(&click(), None, "").await;
        assert_eq!(g.finalize(&click(), a, &now).await.verdict, Verdict::Deny);
    }
    // Holding a key that is not a modifier.
    let hold = parsed(
        Command::Hold(vsa_types::HoldTarget::Key(key("a"))),
        "hold a",
    );
    let a = g.assess(&hold, None, "").await;
    assert_eq!(g.finalize(&hold, a, &into_app).await.verdict, Verdict::Deny);
    assert!(d.calls().is_empty());
    assert_eq!(c.asked(), 0);
}

#[tokio::test]
async fn ask_is_the_default_and_still_calls_the_decider() {
    assert_eq!(GateConfig::default().autonomy, Autonomy::Ask);
    let d = FakeDecider::new("primary", Behaviour::Score(0.0));
    let g = gate(Some(d.clone()), None);
    let a = g.assess(&click(), Some(frame()), "").await;
    assert_eq!(a.verdict, Verdict::Allow);
    assert_eq!(d.calls().len(), 1);
}

#[tokio::test]
async fn auto_marks_always_confirm_rules_as_a_pause_not_a_prompt() {
    let d = FakeDecider::new("primary", Behaviour::Score(0.0));
    let c = FakeConfirmer::new(false);
    let g = auto_gate(d.clone(), c.clone());
    let app = text_edit();
    let none = HeldState::default();
    let now = Situation {
        held: &none,
        receiver: Some(&app),
    };
    for cmd in [press(&["cmd", "delete"]), typed("hi\n")] {
        let a = g.assess(&cmd, None, "").await;
        let f = g.finalize(&cmd, a, &now).await;
        assert_eq!(f.verdict, Verdict::Allow, "{}", cmd.line);
        assert!(f.pause, "{}", cmd.line);
        assert!(!f.asked);
    }
    // Held cmd plus a pressed delete is the same combo.
    let cmd_held = holding(&["cmd"]);
    let with_cmd = Situation {
        held: &cmd_held,
        receiver: Some(&app),
    };
    let del = press(&["delete"]);
    let a = g.assess(&del, None, "").await;
    let f = g.finalize(&del, a, &with_cmd).await;
    assert!(f.pause && f.verdict == Verdict::Allow, "{f:?}");
    // Ordinary commands carry no pause.
    let a = g.assess(&click(), None, "").await;
    assert!(!g.finalize(&click(), a, &now).await.pause);
    assert_eq!(c.asked(), 0);
    // Ask never sets it.
    let ask = quiet_gate();
    let cmd = press(&["cmd", "delete"]);
    let a = ask.assess(&cmd, None, "").await;
    assert!(!a.pause);
}
