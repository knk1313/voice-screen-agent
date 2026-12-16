//! The planner loop wired from the real parts (rule gate, event executor,
//! frame ring), with a scripted model, a scripted user and a backend that
//! makes "the app" react to every click with a new frame.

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
        label: String::new(),
    }
}

/// Risk depends on the frame it is shown: frame 1 is a harmless screen
/// (score 0), any later frame has a Send button under the pointer (score 4).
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

/// Always the same risk.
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

/// Records what is posted; every mouse-up makes the app react with a new
/// frame.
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

/// Says yes after `wait`.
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

    /// What a running capture does between kept frames: confirm that the
    /// newest frame still shows the screen.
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
    // Judged on the frame the first click produced, so it was asked about.
    assert_eq!(second, Some(vec![2]), "{seen:?}");
    assert_eq!(yes.asked.load(Ordering::SeqCst), 1);
    assert_eq!(rig.clicks(), 2);
}

#[tokio::test]
async fn an_approval_is_not_reused_on_a_changed_screen() {
    // Turn 1: a risky click; the user says yes after 300 ms, but the screen
    // changed while they were asked: not run. Turn 2: the same line on the
    // new screen is asked about again, and then runs.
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
    // The model re-reads each screenshot and writes the point one pixel off
    // every turn: every approval runs at once.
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
    // The decider allows the click; the held-key rule in `finalize` asks
    // ("click with cmd held"), and the screen changes before the answer.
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
async fn auto_runs_risky_clicks_with_the_real_gate_and_never_asks_the_decider() {
    // A decider that scores everything at the top: in Ask every click
    // would be asked about; in Auto it is never even consulted.
    let d = Arc::new(ByFrame::default());
    let yes = yes_after(0);
    let mut rig = rig_with(
        vec!["click 100 100\nclick 640 360\npress cmd+a\ndone \"x\"\n".into()],
        d.clone(),
        yes.clone(),
        2,
        Autonomy::Auto,
    );
    let r = rig.brain.run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(rig.clicks(), 2);
    assert!(lock(&d.seen).is_empty(), "no risk call in auto");
    assert_eq!(yes.asked.load(Ordering::SeqCst), 0, "nobody was asked");
}
