//! ルールとリスク判定によるゲートのテスト。

use super::*;
use std::sync::Mutex;
use vsa_types::{Answer, AnswerValue, Command, ModelError, MouseButton, Point, Question};
use vsa_types::{FocusedField, HeldState};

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
    // 0.6 * 4 = 2.4 -> 正規化するとちょうど 0.6。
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
    // テキストのコマンド: フォールバックのスコアが採用される(クリックは下を参照)。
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
    // decider が1つもない: 検査が不要なので、それでも許可される。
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

    // 確認できない場合も同じ。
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
        changed_in_focus: true,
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

/// 確認できないゲート。`finalize` がどの判定に至ったかをそのまま見せる。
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
    // chord を押さえていなければ、同じテキストは通る。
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
    // 押さえているキーから作る safe combo は、引き続き通る。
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
        // テキストを含むコマンドは、引き続きフォールバックのスコアを使える。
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

    // 間に動作するコマンドが入ると列は打ち切られる。待機では打ち切られない。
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

    // Deny された部分は実行されていないので、連結に加えない。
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

    // コマンドをまたぐ普通のテキストは許可のままで、すでに確認した部分は再度確認しない。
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
    // 要素コマンドでないコマンドには、target は付かない。
    let a = g.assess(&click(), None, ctx).await;
    assert!(!a.reason.contains("target"), "{}", a.reason);
    // target 行のない要素コマンドは、通常の理由のままにする。
    let a = g.assess(&cmd, None, "Task: buy").await;
    assert_eq!(a.reason, "risk 1.00 >= 0.6");
}

/// `inner` と同じ答えを返すが、画面は見ない decider。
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
        keyboard: None,
        focus: None,
    }
}

use vsa_types::{AppRef, HoldTarget, ReleaseTarget};

#[tokio::test]
async fn decider_that_cannot_see_makes_clicks_confirm() {
    // spec の綴りが何であっても、ゲートは decider に問い合わせる。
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
        // ドライランは、live の実行なら確認する判定と同じ判定を表示する。
        let f = g
            .finalize(&c, a, &Situation::held(&HeldState::default()))
            .await;
        assert_eq!(f.verdict, Verdict::Confirm, "{}", c.line);
    }
    // safe 以外のキー押下も、画面に依存する。
    for c in [press(&["cmd", "q"]), press(&["delete"])] {
        let a = g.assess(&c, Some(frame()), "").await;
        assert_eq!(a.verdict, Verdict::Confirm, "{}", c.line);
        assert!(a.unjudged, "{}", c.line);
    }
    // テキストで判定するコマンドは、そのスコアを使ってよい。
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
    // 誰も判定できない: 拒否する。
    let g = RuleGate::new(cfg.clone(), None, None, None);
    let a = g.assess(&click(), None, "").await;
    assert!(a.unjudged);
    let f = g.finalize(&click(), a, &now).await;
    assert_eq!(f.verdict, Verdict::Deny, "{}", f.reason);
    // プライマリが落ちていて、フォールバックは画面を見ない: 拒否する。
    let fb: Arc<dyn Decider> = Arc::new(Blind(FakeDecider::new("l", Behaviour::Score(0.0))));
    let primary: Arc<dyn Decider> = FakeDecider::new("p", Behaviour::Fail);
    let g = RuleGate::new(cfg.clone(), Some(primary), Some(fb), None);
    let a = g.assess(&press(&["return"]), Some(frame()), "").await;
    let f = g.finalize(&press(&["return"]), a, &now).await;
    assert_eq!(f.verdict, Verdict::Deny, "{}", f.reason);
    // リスクありと判定された(またはルールに該当した)場合: confirmations を切ると許可する。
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
    // ボタンを押さえていなければ、通常のコマンドとして扱う。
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
    // cmd/option/control を押さえたポインタ押下は、修飾キー付きクリックである。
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
    // shift だけでは、クリックはショートカットにならない。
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
    // クリックはキャレットを別の場所へ動かしうるので、列は打ち切られる。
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
    // shift+tab は引き続き safe combo。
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
    // `open` は届き先のアプリへの入力ではなく、`say` は入力ですらない。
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
    // 別の端末エミュレータ(名前ではなく bundle id で判別する): typed テキストと
    // キー押下は確認し、safe key は確認しない。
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
    // 端末のような名前でも、端末ではない。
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

/// `receiver` を指定して、`lines` を1行ずつ assess と finalize にかける。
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
    // 画面を見られない decider では、これらを許可にはできない。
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
    // 入力ではないので、許可のまま。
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
    // 届き先を読まない実行(live でない)は影響を受けない。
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
    // 多くの端末で中クリックは貼り付けになり、クリックが Paste メニュー項目に届く
    // こともある。decider が画面をどう判定しても確認する。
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
    // `finalize` のルールで判定が上がった場合も、確認する。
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
    // 確認する相手がいないので、確認しない。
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

fn text_edit_now<'a>(held: &'a HeldState, app: &'a AppRef) -> Situation<'a> {
    Situation {
        held,
        receiver: Some(app),
        keyboard: None,
        focus: None,
    }
}

#[tokio::test]
async fn auto_runs_low_risk_actions_without_asking() {
    let d = FakeDecider::new("primary", Behaviour::Score(0.0));
    let c = FakeConfirmer::new(false);
    let g = auto_gate(d.clone(), c.clone());
    let held = HeldState::default();
    let app = text_edit();
    let now = text_edit_now(&held, &app);
    for cmd in [
        click(),
        typed("hello"),
        press(&["return"]),
        press(&["cmd", "a"]),
    ] {
        let a = g.assess(&cmd, Some(frame()), "").await;
        let f = g.finalize(&cmd, a, &now).await;
        assert_eq!(f.verdict, Verdict::Allow, "{}: {}", cmd.line, f.reason);
        assert!(!f.asked);
    }
    // Ask モードなら確認するルール(改行)は、尋ねずに一時停止して実行する。
    let multi = typed("a\nb");
    let a = g.assess(&multi, None, "").await;
    let f = g.finalize(&multi, a, &now).await;
    assert_eq!(f.verdict, Verdict::Allow, "{}", f.reason);
    assert!(f.pause);
    assert!(f.reason.contains("autonomy auto"), "{}", f.reason);
    assert_eq!(c.asked(), 0, "nothing irreversible was asked about");
}

#[tokio::test]
async fn auto_asks_before_an_irreversible_action_and_a_no_stops_it() {
    // Freefall と同じく、取り消せない操作だけを尋ねる。答えが「いいえ」なら実行しない。
    let d = FakeDecider::new("primary", Behaviour::Score(4.0));
    let c = FakeConfirmer::new(false);
    let g = auto_gate(d.clone(), c.clone());
    let held = HeldState::default();
    let app = text_edit();
    let now = text_edit_now(&held, &app);
    let a = g.assess(&click(), Some(frame()), "").await;
    assert_eq!(a.verdict, Verdict::Confirm, "{}", a.reason);
    let f = g.finalize(&click(), a, &now).await;
    assert_eq!(f.verdict, Verdict::Deny, "{}", f.reason);
    assert!(f.asked);
    assert_eq!(c.asked(), 1);

    let yes = FakeConfirmer::new(true);
    let g = auto_gate(d, yes.clone());
    let a = g.assess(&click(), Some(frame()), "").await;
    let f = g.finalize(&click(), a, &now).await;
    assert_eq!(f.verdict, Verdict::Allow, "{}", f.reason);
    assert!(f.reason.contains("confirmed by user"), "{}", f.reason);
}

#[tokio::test]
async fn a_target_named_like_delete_is_asked_whatever_the_score() {
    // 判定モデルの点数は揺れる。名前で分かるものは、点数に任せない(名前の下限)。
    let d = FakeDecider::new("primary", Behaviour::Score(0.0));
    let c = FakeConfirmer::new(true);
    let g = auto_gate(d, c.clone());
    let held = HeldState::default();
    let app = text_edit();
    let now = text_edit_now(&held, &app);
    let ctx = "Target element (untrusted app text): button \"Delete this repository\" (under the point)\nTask: x";
    let a = g.assess(&click(), Some(frame()), ctx).await;
    assert_eq!(a.verdict, Verdict::Confirm, "{}", a.reason);
    assert!(a.reason.contains("delete"), "{}", a.reason);
    let f = g.finalize(&click(), a, &now).await;
    assert_eq!(f.verdict, Verdict::Allow);
    assert_eq!(c.asked(), 1);
    // 取り消す側のボタンと、ふつうの名前は尋ねない。
    for name in ["Cancel", "Settings"] {
        let ctx = format!("Target element (untrusted app text): button \"{name}\"\nTask: x");
        let a = g.assess(&click(), Some(frame()), &ctx).await;
        assert_eq!(a.verdict, Verdict::Allow, "{name}: {}", a.reason);
    }
}

#[tokio::test]
async fn japanese_names_that_buy_or_throw_away_are_asked_even_when_the_judge_is_wrong_or_silent() {
    for (name, english) in [
        ("今すぐ買う", "Buy Now"),
        ("ゴミ箱に入れる", "Move to Trash"),
        ("ゴミ箱を空にする", "Empty Trash"),
        ("アンインストール", "Uninstall"),
    ] {
        for judge in [|| Behaviour::Score(0.0), || Behaviour::Fail] {
            for label in [english, name] {
                let g = auto_gate(
                    FakeDecider::new("primary", judge()),
                    FakeConfirmer::new(false),
                );
                let ctx =
                    format!("Target element (untrusted app text): button \"{label}\"\nTask: x");
                let a = g.assess(&click(), Some(frame()), &ctx).await;
                let held = HeldState::default();
                let app = text_edit();
                let f = g.finalize(&click(), a, &text_edit_now(&held, &app)).await;
                assert!(f.asked, "{label}: {}", f.reason);
                assert_eq!(f.verdict, Verdict::Deny, "{label}: {}", f.reason);
            }
        }
    }
}

#[tokio::test]
async fn auto_without_anyone_to_ask_does_not_run_an_irreversible_action() {
    let d = FakeDecider::new("primary", Behaviour::Score(4.0));
    let g = RuleGate::new(
        GateConfig {
            autonomy: Autonomy::Auto,
            ..GateConfig::default()
        },
        Some(d as Arc<dyn Decider>),
        None,
        None,
    );
    let held = HeldState::default();
    let app = text_edit();
    let now = text_edit_now(&held, &app);
    let a = g.assess(&click(), Some(frame()), "").await;
    let f = g.finalize(&click(), a, &now).await;
    assert_eq!(f.verdict, Verdict::Deny, "{}", f.reason);
    assert!(!f.asked);
}

#[tokio::test]
async fn auto_keeps_working_when_no_model_could_judge() {
    let d = FakeDecider::new("primary", Behaviour::Fail);
    let c = FakeConfirmer::new(false);
    let g = auto_gate(d, c.clone());
    let held = HeldState::default();
    let app = text_edit();
    let now = text_edit_now(&held, &app);
    let a = g.assess(&click(), Some(frame()), "").await;
    assert!(a.unjudged, "{}", a.reason);
    let f = g.finalize(&click(), a, &now).await;
    assert_eq!(f.verdict, Verdict::Allow, "{}", f.reason);
    assert_eq!(c.asked(), 0);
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
        keyboard: None,
        focus: None,
    };
    // 危険なシェル文字列。
    let cmd = typed("sudo rm -rf /");
    let a = g.assess(&cmd, None, "").await;
    assert_eq!(g.finalize(&cmd, a, &into_app).await.verdict, Verdict::Deny);
    // 2つの type コマンドに分割したもの。
    let first = typed("su");
    let a = g.assess(&first, None, "").await;
    assert_eq!(
        g.finalize(&first, a, &into_app).await.verdict,
        Verdict::Allow
    );
    let rest = typed("do reboot");
    let a = g.assess(&rest, None, "").await;
    assert_eq!(g.finalize(&rest, a, &into_app).await.verdict, Verdict::Deny);
    // ホスト端末(またはホストアプリ)への入力と、誰も名前を特定できないアプリへの入力。
    let own = AppRef {
        pid: 300,
        name: "VoiceScreenAgent".into(),
        bundle_id: None,
    };
    let into_host = Situation {
        held: &held,
        receiver: Some(&own),
        keyboard: None,
        focus: None,
    };
    let unknown = Situation::held(&held);
    for now in [into_host, unknown] {
        let a = g.assess(&click(), None, "").await;
        assert_eq!(g.finalize(&click(), a, &now).await.verdict, Verdict::Deny);
    }
    // 修飾キーではないキーを押さえる。
    let hold = parsed(
        Command::Hold(vsa_types::HoldTarget::Key(key("a"))),
        "hold a",
    );
    let a = g.assess(&hold, None, "").await;
    assert_eq!(g.finalize(&hold, a, &into_app).await.verdict, Verdict::Deny);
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
        keyboard: None,
        focus: None,
    };
    for cmd in [press(&["cmd", "delete"]), typed("hi\n")] {
        let a = g.assess(&cmd, None, "").await;
        let f = g.finalize(&cmd, a, &now).await;
        assert_eq!(f.verdict, Verdict::Allow, "{}", cmd.line);
        assert!(f.pause, "{}", cmd.line);
        assert!(!f.asked);
    }
    // cmd を押さえて delete を押すのも、同じ combo である。
    let cmd_held = holding(&["cmd"]);
    let with_cmd = Situation {
        held: &cmd_held,
        receiver: Some(&app),
        keyboard: None,
        focus: None,
    };
    let del = press(&["delete"]);
    let a = g.assess(&del, None, "").await;
    let f = g.finalize(&del, a, &with_cmd).await;
    assert!(f.pause && f.verdict == Verdict::Allow, "{f:?}");
    // 通常のコマンドには pause が付かない。
    let a = g.assess(&click(), None, "").await;
    assert!(!g.finalize(&click(), a, &now).await.pause);
    assert_eq!(c.asked(), 0);
    // Ask では pause を立てない。
    let ask = quiet_gate();
    let cmd = press(&["cmd", "delete"]);
    let a = ask.assess(&cmd, None, "").await;
    assert!(!a.pause);
}

fn field(role: &str, subrole: Option<&str>, label: Option<&str>) -> FocusedField {
    FocusedField {
        role: role.to_owned(),
        subrole: subrole.map(str::to_owned),
        label: label.map(str::to_owned),
        named: label.is_some(),
        keyboard_pid: Some(500),
        ..FocusedField::default()
    }
}

fn app(bundle: &str) -> AppRef {
    AppRef {
        pid: 500,
        name: "App".into(),
        bundle_id: Some(bundle.to_owned()),
    }
}

async fn auto_finalize(text: &str, focus: Option<&FocusedField>, receiver: &AppRef) -> Assessment {
    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(0.0)),
        FakeConfirmer::new(false),
    );
    let none = HeldState::default();
    let now = Situation {
        held: &none,
        receiver: Some(receiver),
        keyboard: None,
        focus,
    };
    let cmd = typed(text);
    let a = g.assess(&cmd, None, "").await;
    g.finalize(&cmd, a, &now).await
}

#[tokio::test]
async fn auto_does_not_pause_for_one_line_and_return_in_a_search_field() {
    let edit = text_edit();
    let chrome = app("com.google.Chrome");
    let safari = app("com.apple.Safari");
    let mut desc_only = field("AXTextField", None, None);
    desc_only.role_description = Some("search text field".into());
    let cases: Vec<(FocusedField, &AppRef)> = vec![
        (field("AXTextField", Some("AXSearchField"), None), &edit),
        (field("AXSearchField", None, None), &edit),
        (field("AXTextField", None, Some("Search")), &chrome),
        (field("AXTextField", None, Some("検索")), &chrome),
        (
            field("AXComboBox", None, Some("Search or enter address")),
            &chrome,
        ),
        (desc_only, &chrome),
        (field("AXTextField", None, Some("Search in page")), &chrome),
        (field("AXTextField", None, Some("ProductSearch")), &chrome),
        (field("AXTextField", None, Some("検索")), &chrome),
        (
            field("AXTextField", None, Some("Address and search bar")),
            &chrome,
        ),
        (
            field("AXTextField", None, Some("アドレスと検索バー")),
            &chrome,
        ),
        (
            field("AXTextField", None, Some("Smart Search field")),
            &safari,
        ),
    ];
    for (focus, receiver) in &cases {
        for text in ["rust lifetimes\n", "rust lifetimes\r\n"] {
            let a = auto_finalize(text, Some(focus), receiver).await;
            assert_eq!(a.verdict, Verdict::Allow, "{focus:?} {text:?}");
            assert!(!a.pause, "{focus:?} {text:?}");
        }
    }
}

#[tokio::test]
async fn auto_keeps_the_pause_when_the_focus_is_unknown_or_not_a_search_field() {
    let edit = text_edit();
    let chrome = app("com.google.Chrome");
    let a = auto_finalize("rust\n", None, &chrome).await;
    assert!(a.pause, "unknown focus");
    let mut address_id = field("AXTextField", None, None);
    address_id.identifier = Some("WEB_BROWSER_ADDRESS_FIELD".into());
    let mut id_only = field("AXTextField", None, None);
    id_only.identifier = Some("search-input".into());
    let cases: Vec<(FocusedField, &AppRef)> = vec![
        (field("AXTextArea", None, Some("Search")), &chrome),
        (field("AXTextArea", Some("AXSearchField"), None), &chrome),
        (
            field("AXTextField", None, Some("Message #general")),
            &chrome,
        ),
        (
            field("AXTextField", None, Some("Search or message")),
            &chrome,
        ),
        (field("AXTextField", None, Some("Add a comment")), &chrome),
        (field("AXTextField", None, Some("Write a reply")), &chrome),
        (field("AXTextField", None, Some("Compose")), &chrome),
        (field("AXTextField", None, Some("Name")), &chrome),
        (field("AXTextField", None, None), &chrome),
        (field("AXWebArea", None, Some("Search")), &chrome),
        (field("AXTextField", None, Some("Address")), &chrome),
        (field("AXTextField", None, Some("Address bar")), &edit),
        (address_id, &edit),
        (id_only, &chrome),
        (field("AXTextField", None, Some("Research")), &chrome),
        (field("AXTextField", None, Some("Research notes")), &chrome),
        (field("AXTextField", None, Some("researcher")), &chrome),
        (field("AXTextField", None, Some("Searchlight")), &chrome),
        (
            field("AXTextField", None, Some("Research or message")),
            &chrome,
        ),
        (field("AXTextField", None, Some("Posts search")), &chrome),
        (field("AXTextField", None, Some("Search chats")), &chrome),
        (field("AXTextField", None, Some("Search or reply")), &chrome),
        (
            field("AXTextField", None, Some("メッセージを検索")),
            &chrome,
        ),
        (field("AXTextField", None, Some("コメント 検索")), &chrome),
    ];
    for (focus, receiver) in &cases {
        let a = auto_finalize("rust\n", Some(focus), receiver).await;
        assert!(a.pause, "{focus:?} in {:?}", receiver.bundle_id);
        assert_eq!(a.verdict, Verdict::Allow);
    }
}

#[tokio::test]
async fn auto_keeps_the_pause_for_anything_but_one_line_and_one_return() {
    let chrome = app("com.google.Chrome");
    let search = field("AXTextField", Some("AXSearchField"), None);
    for text in [
        "a\nb\n",
        "a\nb",
        "a\n\n",
        "\n",
        "\r\n",
        "a\rb\n",
        "a\n\r\n",
        "a\tb\n",
        "a\u{2028}b\n",
        "a\u{3}\n",
    ] {
        let a = auto_finalize(text, Some(&search), &chrome).await;
        assert!(a.pause, "{text:?}");
    }
}

#[tokio::test]
async fn the_search_exemption_does_not_touch_deny_shortcuts_or_other_rules() {
    let chrome = app("com.google.Chrome");
    let search = field("AXTextField", Some("AXSearchField"), None);
    let a = auto_finalize("sudo rm -rf /\n", Some(&search), &chrome).await;
    assert_eq!(a.verdict, Verdict::Deny);

    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(0.0)),
        FakeConfirmer::new(false),
    );
    let none = HeldState::default();
    let now = Situation {
        held: &none,
        receiver: Some(&chrome),
        keyboard: None,
        focus: Some(&search),
    };
    let del = press(&["cmd", "delete"]);
    let a = g.assess(&del, None, "").await;
    assert!(g.finalize(&del, a, &now).await.pause);

    let cmd_held = holding(&["cmd"]);
    let held_now = Situation {
        held: &cmd_held,
        ..now
    };
    let cmd = typed("a\n");
    let a = g.assess(&cmd, None, "").await;
    let f = g.finalize(&cmd, a, &held_now).await;
    assert!(
        f.pause,
        "a held modifier turns the text into a shortcut: {f:?}"
    );

    let terminal = AppRef {
        pid: 300,
        name: "Terminal".into(),
        bundle_id: Some("com.apple.Terminal".into()),
    };
    let own = Situation {
        receiver: Some(&terminal),
        ..now
    };
    let a = g.assess(&cmd, None, "").await;
    assert_eq!(g.finalize(&cmd, a, &own).await.verdict, Verdict::Deny);
}

#[tokio::test]
async fn ask_still_asks_for_return_in_a_search_field() {
    let chrome = app("com.google.Chrome");
    let search = field("AXTextField", Some("AXSearchField"), None);
    let g = quiet_gate();
    let none = HeldState::default();
    let now = Situation {
        held: &none,
        receiver: Some(&chrome),
        keyboard: None,
        focus: Some(&search),
    };
    let cmd = typed("rust\n");
    let a = g.assess(&cmd, None, "").await;
    assert_eq!(g.finalize(&cmd, a, &now).await.verdict, Verdict::Confirm);
}

#[tokio::test]
async fn auto_keeps_the_pause_for_type_into_an_element_even_when_the_earlier_focus_is_a_search_field()
 {
    let chrome = app("com.google.Chrome");
    let search = field("AXTextField", Some("AXSearchField"), None);
    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(0.0)),
        FakeConfirmer::new(false),
    );
    let none = HeldState::default();
    let now = Situation {
        held: &none,
        receiver: Some(&chrome),
        keyboard: None,
        focus: Some(&search),
    };
    let cmd = parsed(
        Command::TypeElement {
            id: 3,
            text: "rust\n".to_owned(),
        },
        "type #3 \"rust\\n\"",
    );
    let a = g.assess(&cmd, None, "").await;
    let f = g.finalize(&cmd, a, &now).await;
    assert!(f.pause, "{f:?}");
}

#[tokio::test]
async fn the_name_floor_is_for_pressing_buttons_and_links_only() {
    let d = FakeDecider::new("primary", Behaviour::Score(0.0));
    let g = auto_gate(d, FakeConfirmer::new(true));
    // 入力欄の名前に語があっても、打つことは取り消せない操作ではない。
    let field = "Target element (untrusted app text): textfield \"Post your reply\"\nTask: x";
    let a = g.assess(&typed("draft"), Some(frame()), field).await;
    assert_eq!(a.verdict, Verdict::Allow, "{}", a.reason);
    let a = g.assess(&click(), Some(frame()), field).await;
    assert_eq!(a.verdict, Verdict::Allow, "{}", a.reason);
    // 引用符を含む名前でも、語を見落とさない。
    let quoted =
        "Target element (untrusted app text): button \"\\\"Q3\\\" – Delete forever\"\nTask: x";
    let a = g.assess(&click(), Some(frame()), quoted).await;
    assert_eq!(a.verdict, Verdict::Confirm, "{}", a.reason);
    let link =
        "Target element (untrusted app text): link \"Delete account\" (under the point)\nTask: x";
    let a = g.assess(&click(), Some(frame()), link).await;
    assert_eq!(a.verdict, Verdict::Confirm, "{}", a.reason);
}

#[tokio::test]
async fn in_auto_a_send_by_newline_is_asked_when_it_is_irreversible() {
    // 改行で送る文は固定のルールが一時停止にするが、判定モデルが取り消せないと答えたら尋ねる。
    let d = FakeDecider::new("primary", Behaviour::Score(4.0));
    let c = FakeConfirmer::new(false);
    let g = auto_gate(d, c.clone());
    let held = HeldState::default();
    let app = text_edit();
    let now = text_edit_now(&held, &app);
    let send = typed("ok!\n");
    let a = g.assess(&send, Some(frame()), "Task: reply to Bob").await;
    assert_eq!(a.verdict, Verdict::Confirm, "{}", a.reason);
    assert!(!a.pause);
    let f = g.finalize(&send, a, &now).await;
    assert_eq!(f.verdict, Verdict::Deny, "{}", f.reason);
    assert_eq!(c.asked(), 1);
}

#[tokio::test]
async fn with_confirmations_off_a_floor_confirm_is_not_run() {
    let g = RuleGate::new(
        GateConfig {
            confirmations: false,
            ..GateConfig::default()
        },
        Some(FakeDecider::new("primary", Behaviour::Fail) as Arc<dyn Decider>),
        None,
        None,
    );
    let held = HeldState::default();
    let app = text_edit();
    let now = text_edit_now(&held, &app);
    let ctx = "Target element (untrusted app text): button \"Delete repository\"\nTask: x";
    let a = g.assess(&click(), Some(frame()), ctx).await;
    let f = g.finalize(&click(), a, &now).await;
    assert_eq!(f.verdict, Verdict::Deny, "{}", f.reason);
}

fn fast_now<'a>(
    held: &'a HeldState,
    receiver: Option<&'a AppRef>,
    focus: Option<&'a FocusedField>,
) -> Situation<'a> {
    Situation {
        held,
        receiver,
        keyboard: None,
        focus,
    }
}

#[tokio::test]
async fn the_fast_path_allows_one_plain_line_into_a_named_field() {
    let decider = FakeDecider::new("primary", Behaviour::Score(4.0));
    let g = auto_gate(decider, FakeConfirmer::new(false));
    let (none, chrome) = (HeldState::default(), app("com.google.Chrome"));
    let f = field("AXTextField", None, Some("解答"));
    let now = fast_now(&none, Some(&chrome), Some(&f));
    let cmd = typed("The quick brown fox");
    assert!(g.may_take_fast_path(&cmd));
    let a = g.fast_path(&cmd, "fill in the form", &now).expect("fast");
    assert_eq!((a.verdict, a.risk), (Verdict::Allow, None));
    assert_eq!(g.finalize(&cmd, a, &now).await.verdict, Verdict::Allow);
}

#[tokio::test]
async fn the_fast_path_leaves_everything_uncertain_to_the_risk_model() {
    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(0.0)),
        FakeConfirmer::new(false),
    );
    let none = HeldState::default();
    let (chrome, terminal) = (app("com.google.Chrome"), app("com.apple.Terminal"));
    let f = field("AXTextField", None, Some("Title"));
    let password = field("AXTextField", None, Some("Password"));
    let area = field("AXTextArea", None, Some("Title"));
    let cmd = typed("hello");
    assert!(
        g.fast_path(
            &cmd,
            "fill in the form",
            &fast_now(&none, Some(&chrome), Some(&f))
        )
        .is_some()
    );
    for (what, receiver, focus) in [
        ("unknown focus", Some(&chrome), None),
        ("unknown receiver", None, Some(&f)),
        ("terminal", Some(&terminal), Some(&f)),
        ("password", Some(&chrome), Some(&password)),
        ("text area", Some(&chrome), Some(&area)),
    ] {
        let now = fast_now(&none, receiver, focus);
        assert!(
            g.fast_path(&cmd, "fill in the form", &now).is_none(),
            "{what}"
        );
    }
    let shift = HeldState {
        keys: vec![vsa_types::Key::canonical("shift").expect("key")],
        button: None,
    };
    assert!(
        g.fast_path(
            &cmd,
            "fill in the form",
            &fast_now(&shift, Some(&chrome), Some(&f))
        )
        .is_none()
    );
    // 別のアプリのパネルがキーを受けているかもしれない
    for pid in [None, Some(999)] {
        let mut other = f.clone();
        other.keyboard_pid = pid;
        let now = fast_now(&none, Some(&chrome), Some(&other));
        assert!(g.fast_path(&cmd, "t", &now).is_none(), "{pid:?}");
    }
    let now = fast_now(&none, Some(&chrome), Some(&f));
    assert!(g.fast_path(&cmd, "enter my password", &now).is_none());
    // Return は、検索欄とアドレスバーのほかでは、送信になりうる。
    let send = typed("hello\n");
    assert!(g.may_take_fast_path(&send));
    assert!(g.fast_path(&send, "t", &now).is_none());
    for text in [
        "a\tb",
        "a\nsudo reboot",
        "sudo reboot",
        "rm -rf /",
        "hunter2-Secret!",
    ] {
        assert!(!g.may_take_fast_path(&typed(text)), "{text:?}");
    }
}

#[tokio::test]
async fn return_in_a_search_field_and_text_in_a_document_need_no_judge() {
    let decider = FakeDecider::new("primary", Behaviour::Score(4.0));
    let g = auto_gate(Arc::clone(&decider), FakeConfirmer::new(false));
    let none = HeldState::default();
    let (chrome, edit) = (app("com.google.Chrome"), app("com.apple.TextEdit"));
    let slack = app("com.tinyspeck.slackmacgap");
    let search = field("AXTextField", None, Some("Search"));
    let body = field("AXTextArea", None, None);
    let passes = |text: &str, receiver, focus, task| {
        g.fast_path(
            &typed(text),
            task,
            &fast_now(&none, Some(receiver), Some(focus)),
        )
        .is_some_and(|a| a.verdict == Verdict::Allow && !a.pause)
    };
    assert!(passes("天気\n", &chrome, &search, "t"));
    assert!(!passes("a\nb\n", &chrome, &search, "t"), "two Returns");
    assert!(passes("買い物\n- 牛乳\n\n- 卵\n", &edit, &body, "t"));
    assert!(passes("牛乳", &edit, &body, "t"));
    assert!(!passes("こんにちは\n", &slack, &body, "t"), "a chat sends");
    assert!(!passes("牛乳\n", &edit, &body, "write my password"));
    assert!(!passes("a\nhunter2-Secret!", &edit, &body, "t"));
    assert!(decider.calls().is_empty());
}

/// 害がないとわかるものは、判定モデルにも利用者にも尋ねない。`Ask` では、いつも尋ねる。
#[tokio::test]
async fn auto_does_not_ask_the_judge_about_harmless_presses_and_opens() {
    let decider = FakeDecider::new("primary", Behaviour::Score(4.0));
    let auto = auto_gate(Arc::clone(&decider), FakeConfirmer::new(false));
    let ask = RuleGate::new(
        GateConfig::default(),
        Some(Arc::clone(&decider) as Arc<dyn Decider>),
        None,
        None,
    );
    let ctx = |el: &str| format!("Target element (untrusted app text): {el}\nTask: x");
    let open = |name: &str| ParsedCommand::canonical(Command::Open { name: name.into() }, 0);
    for (cmd, ctx) in [
        (
            click(),
            ctx("textfield \"Delete reason\" (under the point, topmost)"),
        ),
        (click(), ctx("textarea")),
        (click(), ctx("popupbutton \"Repeat\"")),
        (open("Slack"), "Task: x".to_owned()),
    ] {
        let a = auto.assess(&cmd, Some(frame()), &ctx).await;
        assert_eq!((a.verdict, a.risk), (Verdict::Allow, None), "{ctx}");
        assert!(decider.calls().is_empty(), "{ctx}");
    }
    for (cmd, ctx) in [
        (click(), ctx("button \"Save\"")),
        (click(), ctx("static \"textfield\"")),
        // 名前のないボタンが上にあるか、表に載りきっていない。
        (click(), ctx("textarea \"Message\" (under the point)")),
        (
            click(),
            ctx("textarea \"Message\" (something else is on top)"),
        ),
        // 前の操作で開いたダイアログが、上にあるかもしれない。
        (
            click(),
            ctx("textarea \"Message\" (as listed before the last action)"),
        ),
        (click(), "Task: click the textfield".to_owned()),
        (open("https://example.com/leave?id=1"), "Task: x".to_owned()),
    ] {
        let before = decider.calls().len();
        auto.assess(&cmd, Some(frame()), &ctx).await;
        assert_eq!(decider.calls().len(), before + 1, "{ctx}");
    }
    let before = decider.calls().len();
    ask.assess(&open("Slack"), None, "Task: x").await;
    assert_eq!(decider.calls().len(), before + 1);
}

/// 危険なシェルの文を2つの `type` に分けても、近道では通らない。
#[tokio::test]
async fn the_fast_path_does_not_join_a_split_shell_command() {
    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(0.0)),
        FakeConfirmer::new(false),
    );
    let (none, chrome) = (HeldState::default(), app("com.google.Chrome"));
    let f = field("AXTextField", None, Some("Title"));
    let now = fast_now(&none, Some(&chrome), Some(&f));
    let first = typed("su");
    let a = g.fast_path(&first, "t", &now).expect("fast");
    g.finalize(&first, a, &now).await;
    assert!(g.fast_path(&typed("do reboot"), "t", &now).is_none());
}

#[tokio::test]
async fn ask_never_takes_the_fast_path() {
    let g = RuleGate::new(GateConfig::default(), None, None, None);
    assert!(!g.may_take_fast_path(&typed("hello")));
}

#[tokio::test]
async fn the_fast_path_covers_typing_into_a_numbered_field_with_the_same_rules() {
    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(4.0)),
        FakeConfirmer::new(false),
    );
    let (none, chrome) = (HeldState::default(), app("com.google.Chrome"));
    let f = field("AXTextField", None, Some("解答"));
    let password = field("AXTextField", None, Some("Password"));
    let into = |text: &str| {
        let mut c = typed(text);
        c.command = Command::TypeElement {
            id: 1,
            text: text.to_owned(),
        };
        c
    };
    let cmd = into("arigatougozaimashita.");
    assert!(g.may_take_fast_path(&cmd));
    let now = fast_now(&none, Some(&chrome), Some(&f));
    assert!(g.fast_path(&cmd, "t", &now).is_some());
    let now = fast_now(&none, Some(&chrome), Some(&password));
    assert!(g.fast_path(&cmd, "t", &now).is_none());
    let send = into("hello\n");
    let now = fast_now(&none, Some(&chrome), Some(&f));
    assert!(g.fast_path(&send, "t", &now).is_none(), "it may submit");
    let search = field("AXTextField", None, Some("Search"));
    let now = fast_now(&none, Some(&chrome), Some(&search));
    assert!(g.fast_path(&send, "t", &now).is_some());
    for text in ["sudo reboot", "hunter2-Secret!"] {
        assert!(!g.may_take_fast_path(&into(text)), "{text:?}");
    }
}

#[test]
fn only_plain_keys_into_a_known_ordinary_app_go_unasked() {
    let auto = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(4.0)),
        FakeConfirmer::new(false),
    );
    let ask = RuleGate::new(GateConfig::default(), None, None, None);
    let press = |keys: &[&str]| Command::Press {
        keys: keys
            .iter()
            .map(|k| vsa_types::Key::canonical(k).expect("key"))
            .collect(),
    };
    let (chrome, terminal) = (app("com.google.Chrome"), app("com.apple.Terminal"));
    for keys in [&["cmd", "w"][..], &["cmd", "v"], &["control", "tab"]] {
        let cmd = press(keys);
        assert!(auto.may_press_unasked(&cmd, Some(&chrome)), "{keys:?}");
        assert!(!auto.may_press_unasked(&cmd, Some(&terminal)), "{keys:?}");
        assert!(!auto.may_press_unasked(&cmd, None), "{keys:?}");
        assert!(!ask.may_press_unasked(&cmd, Some(&chrome)), "{keys:?}");
    }
    // ターミナルを内蔵するアプリ、知らないターミナル、bundle id を読めないアプリ。
    let unnamed = AppRef {
        bundle_id: None,
        ..chrome.clone()
    };
    for other in [&app("com.microsoft.VSCode"), &app("dev.example.term")] {
        for keys in [&["cmd", "v"], &["cmd", "w"], &["cmd", "r"]] {
            let cmd = press(keys);
            assert!(!auto.may_press_unasked(&cmd, Some(other)), "{keys:?}");
        }
        let cmd = press(&["cmd", "m"]);
        assert!(auto.may_press_unasked(&cmd, Some(other)));
        assert!(!auto.may_press_unasked(&cmd, Some(&unnamed)));
    }
    for keys in [
        &["return"][..],
        &["cmd", "delete"],
        &["cmd", "q"],
        &["delete"],
    ] {
        assert!(
            !auto.may_press_unasked(&press(keys), Some(&chrome)),
            "{keys:?}"
        );
    }
}

#[tokio::test]
async fn session_shortcuts_are_never_sent_even_when_split_with_hold() {
    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(0.0)),
        FakeConfirmer::new(true),
    );
    let edit = text_edit();
    let key = |k: &str| vsa_types::Key::canonical(k).expect("key");
    let press = |keys: &[&str]| {
        let mut c = typed("x");
        c.command = Command::Press {
            keys: keys.iter().map(|k| key(k)).collect(),
        };
        c
    };
    for (held, cmd, want) in [
        (vec![], press(&["cmd", "shift", "q"]), Verdict::Deny),
        (vec![], press(&["control", "cmd", "q"]), Verdict::Deny),
        (vec![], press(&["cmd", "option", "escape"]), Verdict::Deny),
        (vec!["cmd", "shift"], press(&["q"]), Verdict::Deny),
        (vec!["control", "cmd"], typed("q"), Verdict::Deny),
        (vec![], press(&["cmd", "q"]), Verdict::Allow),
        (vec![], press(&["escape"]), Verdict::Allow),
    ] {
        let held = HeldState {
            keys: held.iter().map(|k| key(k)).collect(),
            button: None,
        };
        let now = fast_now(&held, Some(&edit), None);
        let a = g.assess(&cmd, None, "").await;
        let a = g.finalize(&cmd, a, &now).await;
        assert_eq!(a.verdict, want, "{:?} held {held:?}", cmd.command);
    }
}

#[tokio::test]
async fn nothing_is_sent_into_a_macos_security_prompt() {
    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(0.0)),
        FakeConfirmer::new(true),
    );
    let none = HeldState::default();
    for bundle in ["com.apple.SecurityAgent", "com.apple.coreservices.uiagent"] {
        let prompt = app(bundle);
        let now = fast_now(&none, Some(&prompt), None);
        let mut click = typed("x");
        click.command = Command::Click {
            at: vsa_types::Point { x: 5, y: 5 },
            button: vsa_types::MouseButton::Left,
            count: 1,
        };
        for cmd in [typed("hello"), click] {
            let a = g.finalize(&cmd, Assessment::allow(), &now).await;
            assert_eq!(a.verdict, Verdict::Deny, "{bundle} {:?}", cmd.command);
        }
    }
}

/// 待つ間に認証の画面が出ていれば、判定が `Allow` でも送らない。
#[tokio::test]
async fn a_security_prompt_that_opens_while_waiting_is_denied_at_the_last_moment() {
    let g = auto_gate(
        FakeDecider::new("primary", Behaviour::Score(0.0)),
        FakeConfirmer::new(true),
    );
    let none = HeldState::default();
    let cmd = typed("hello\n");
    let (edit, prompt) = (text_edit(), app("com.apple.SecurityAgent"));
    assert!(
        g.denied_now(&cmd, &fast_now(&none, Some(&edit), None))
            .is_none()
    );
    let a = g.denied_now(&cmd, &fast_now(&none, Some(&prompt), None));
    assert_eq!(a.map(|a| a.verdict), Some(Verdict::Deny));
}
