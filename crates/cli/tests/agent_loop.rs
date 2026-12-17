//! 実物の部品(ルールゲート、イベント executor、フレームの ring)をつないだ planner
//! のループ。台本どおりに動くモデル、台本どおりに答えるユーザー、そしてクリックの
//! たびに「アプリ」が新しいフレームで反応するバックエンドを使う。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use vsa_act::EventExecutor;
use vsa_brain::{Brain, BrainConfig, BrainDeps, RunStatus};
use vsa_capture::FrameRing;
use vsa_models::{FakeProvider, FakeReply, LocalDecider};
use vsa_safety::{GateConfig, RuleGate};
use vsa_types::decide::Decider;
use vsa_types::{
    Answer, AnswerValue, Assessment, Autonomy, Confirmer, Frame, InputBackend, InputError,
    ModelError, OsEvent, ParsedCommand, PostTarget, Question, SessionClock, SharedFrame, StopFlag,
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn frame(t: f64) -> Frame {
    Frame {
        jpeg: Default::default(),
        width: 1280,
        height: 800,
        t,
        seq: 0,
        display: None,
        changed: true,
        diff: 9.0,
        changed_rect: None,
        changed_in_focus: true,
        label: String::new(),
    }
}

/// リスクは、表示されたフレームによって決まる。フレーム 1 は無害な画面(スコア 0)で、
/// それ以降のフレームは、ポインタの下に Send ボタンがある(スコア 4)。
#[derive(Default)]
struct ByFrame {
    seen: Mutex<Vec<(String, Vec<u64>)>>,
}

#[async_trait]
impl Decider for ByFrame {
    fn name(&self) -> &str {
        "by-frame"
    }
    async fn decide(
        &self,
        q: &[Question],
        text: &str,
        images: &[SharedFrame],
    ) -> Result<Vec<Answer>, ModelError> {
        let seqs: Vec<u64> = images.iter().map(|f| f.seq).collect();
        let first = text.lines().next().unwrap_or("").to_owned();
        lock(&self.seen).push((first, seqs.clone()));
        let score = if seqs.iter().any(|s| *s > 1) {
            4.0
        } else {
            0.0
        };
        Ok(answers(q, score))
    }
}

fn answers(q: &[Question], score: f64) -> Vec<Answer> {
    q.iter()
        .map(|q| Answer {
            name: q.name.clone(),
            value: AnswerValue::Score(score),
            latency_ms: 1.0,
            backend: "test".into(),
        })
        .collect()
}

/// 常に同じリスク。
struct Always(f64);

#[async_trait]
impl Decider for Always {
    fn name(&self) -> &str {
        "always"
    }
    async fn decide(
        &self,
        q: &[Question],
        _t: &str,
        _i: &[SharedFrame],
    ) -> Result<Vec<Answer>, ModelError> {
        Ok(answers(q, self.0))
    }
}

/// 送られたものを記録する。マウスアップのたびに、アプリが新しいフレームで反応する。
struct Reacting {
    ring: Arc<FrameRing>,
    clock: SessionClock,
    posted: Arc<Mutex<Vec<String>>>,
}

impl InputBackend for Reacting {
    fn name(&self) -> &str {
        "reacting"
    }
    fn post(&mut self, e: &OsEvent, _t: PostTarget) -> Result<(), InputError> {
        lock(&self.posted).push(e.to_string());
        if matches!(e, OsEvent::MouseUp { .. }) {
            self.ring.push(frame(self.clock.now()));
        }
        Ok(())
    }
}

/// `wait` のあとで yes と答える。
struct SlowYes {
    asked: AtomicU32,
    wait: Duration,
}

#[async_trait]
impl Confirmer for SlowYes {
    async fn confirm(&self, _c: &ParsedCommand, _a: &Assessment) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.wait).await;
        true
    }
}

struct Rig {
    brain: Brain,
    posted: Arc<Mutex<Vec<String>>>,
    ring: Arc<FrameRing>,
    clock: SessionClock,
}

impl Rig {
    fn clicks(&self) -> usize {
        lock(&self.posted)
            .iter()
            .filter(|e| e.starts_with("mouse_down"))
            .count()
    }

    /// 実行中のキャプチャが、残したフレームの合間に行うこと: 最新のフレームが、まだ
    /// 画面を表していることを確認する。
    fn verify_continuously(&self) -> tokio::task::JoinHandle<()> {
        let (ring, clock) = (Arc::clone(&self.ring), self.clock);
        tokio::spawn(async move {
            loop {
                ring.mark_verified(clock.now());
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    }
}

fn rig(replies: Vec<FakeReply>, decider: Arc<dyn Decider>, yes: Arc<SlowYes>, turns: u32) -> Rig {
    rig_with(replies, decider, yes, turns, Autonomy::Ask)
}

fn rig_with(
    replies: Vec<FakeReply>,
    decider: Arc<dyn Decider>,
    yes: Arc<SlowYes>,
    turns: u32,
    autonomy: Autonomy,
) -> Rig {
    let ring = Arc::new(FrameRing::new(8));
    let clock = SessionClock::new();
    ring.push(frame(clock.now()));
    let stop = StopFlag::new();
    let posted = Arc::new(Mutex::new(Vec::new()));
    let backend = Reacting {
        ring: Arc::clone(&ring),
        clock,
        posted: Arc::clone(&posted),
    };
    let sink = EventExecutor::new(
        Box::new(backend),
        PostTarget::Hid,
        clock,
        stop.clone(),
        true,
    );
    let gate = Arc::new(RuleGate::new(
        GateConfig {
            autonomy,
            ..GateConfig::default()
        },
        Some(decider),
        Some(Arc::new(LocalDecider::new())),
        Some(yes),
    ));
    let provider = Arc::new(FakeProvider::new("t").with_replies(replies));
    let mut deps = BrainDeps::new(provider, ring.clone(), Box::new(sink), gate);
    deps.stop = stop;
    deps.clock = clock;
    let cfg = BrainConfig {
        live: true,
        verify_done: false,
        max_turns: turns,
        early_done_threshold: None,
        replan_check: Some(false),
        app_response_timeout: Duration::from_millis(100),
        max_seconds: 30.0,
        autonomy,
        ..BrainConfig::default()
    };
    Rig {
        brain: Brain::new(deps, cfg),
        posted,
        ring,
        clock,
    }
}

fn yes_after(ms: u64) -> Arc<SlowYes> {
    Arc::new(SlowYes {
        asked: AtomicU32::new(0),
        wait: Duration::from_millis(ms),
    })
}

#[tokio::test]
async fn the_second_click_of_a_reply_is_judged_on_the_frame_after_the_first() {
    let d = Arc::new(ByFrame::default());
    let yes = yes_after(0);
    let mut rig = rig(
        vec!["click 100 100\nwait 300\nclick 640 360\ndone \"x\"\n".into()],
        d.clone(),
        yes.clone(),
        2,
    );
    let capture = rig.verify_continuously();
    let r = rig.brain.run("t").await;
    capture.abort();
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let seen = lock(&d.seen).clone();
    let second = seen
        .iter()
        .find(|(line, _)| line.contains("click 640 360"))
        .map(|(_, seqs)| seqs.clone());
    // 最初のクリックが生んだフレームで判定されたので、確認の対象になった。
    assert_eq!(second, Some(vec![2]), "{seen:?}");
    assert_eq!(yes.asked.load(Ordering::SeqCst), 1);
    assert_eq!(rig.clicks(), 2);
}

#[tokio::test]
async fn an_approval_is_not_reused_on_a_changed_screen() {
    // ターン 1: リスクのあるクリック。ユーザーは 300 ms 後に yes と答えるが、確認して
    // いる間に画面が変わったので、実行しない。ターン 2: 新しい画面での同じ行は、もう
    // 一度確認され、そのあとで実行される。
    let yes = yes_after(300);
    let mut rig = rig(
        vec![
            "click 640 360\n".into(),
            "click 640 360\ndone \"x\"\n".into(),
        ],
        Arc::new(Always(4.0)),
        yes.clone(),
        3,
    );
    let ring = Arc::clone(&rig.ring);
    let clock = rig.clock;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        ring.push(frame(clock.now()));
    });
    let capture = rig.verify_continuously();
    let r = rig.brain.run("t").await;
    capture.abort();
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(yes.asked.load(Ordering::SeqCst), 2);
    assert_eq!(rig.clicks(), 1);
}

#[tokio::test]
async fn an_approval_on_an_unchanged_screen_runs_without_costing_a_turn() {
    // モデルがスクリーンショットを読み直し、毎ターン1ピクセルずれた点を書く: 承認は
    // すべて、すぐに実行される。
    let yes = yes_after(300);
    let mut rig = rig(
        vec![
            "click 640 360\n".into(),
            "click 641 360\n".into(),
            "click 640 361\n".into(),
            "click 640 360\n".into(),
        ],
        Arc::new(Always(4.0)),
        yes.clone(),
        4,
    );
    let capture = rig.verify_continuously();
    let r = rig.brain.run("t").await;
    capture.abort();
    assert_eq!(r.status, RunStatus::MaxTurns, "{r:?}");
    assert_eq!(yes.asked.load(Ordering::SeqCst), 4);
    assert_eq!(rig.clicks(), 4);
}

#[tokio::test]
async fn an_approval_asked_by_a_finalize_rule_is_not_run_on_a_changed_screen() {
    // decider はクリックを許可する。`finalize` の、キーを押さえているときのルールが
    // 確認する("click with cmd held")。そして、回答の前に画面が変わる。
    let yes = yes_after(300);
    let mut rig = rig(
        vec!["hold cmd\nclick 640 360\n".into()],
        Arc::new(Always(0.0)),
        yes.clone(),
        1,
    );
    let ring = Arc::clone(&rig.ring);
    let clock = rig.clock;
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        ring.push(frame(clock.now()));
    });
    let capture = rig.verify_continuously();
    rig.brain.run("t").await;
    capture.abort();
    assert_eq!(yes.asked.load(Ordering::SeqCst), 1);
    assert_eq!(rig.clicks(), 0, "{:?}", lock(&rig.posted));
}

#[tokio::test]
async fn auto_asks_before_each_irreversible_click_with_the_real_gate() {
    // 最初のフレームのあとに最高点を付ける decider: Auto でも取り消せない操作は1行ずつ
    // 尋ね、操作のあとのクリックとキーは新しい画面で判定する。
    let d = Arc::new(ByFrame::default());
    let yes = yes_after(0);
    let mut rig = rig_with(
        vec!["click 100 100\nclick 640 360\npress cmd+a\ndone \"x\"\n".into()],
        d.clone(),
        yes.clone(),
        2,
        Autonomy::Auto,
    );
    let capture = rig.verify_continuously();
    let r = rig.brain.run("t").await;
    capture.abort();
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(rig.clicks(), 2);
    // 1つ目は返信の前の画面(点数 0)で判定して尋ねず、2つ目と cmd+a は操作のあとの
    // 画面(点数 4)で判定して尋ねた。
    let seen = lock(&d.seen).clone();
    assert!(
        seen.iter()
            .any(|(l, s)| l.contains("click 640 360") && s.iter().any(|x| *x > 1)),
        "{seen:?}"
    );
    assert_eq!(yes.asked.load(Ordering::SeqCst), 2, "{seen:?}");
}
