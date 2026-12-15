//! Building the parts of a session from the command line: models, the frame
//! source, the command sink, the safety gate and the brain's settings. No
//! agent logic lives here, only choices between library types.
//!
//! [`plan_session`] is the one place that turns `(mode, live)` into the
//! brain's config, the gate's config, the sink and the takeover policy, so
//! the three liveness flags (brain, gate, executor) cannot disagree.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use vsa_act::{EventExecutor, RecordingBackend};
use vsa_brain::BrainConfig;
use vsa_capture::{CaptureConfig, Capturer, FrameRing, ReplayGrabber};
use vsa_macos::{
    CgEventBackend, CliGrabber, FilterInvalidator, GrabOptions, MacOpener, ScreenshotGrabber,
};
use vsa_macos_ax::{AxElementSource, BackgroundExecutor};
use vsa_models::{FakeProvider, LocalDecider, ModelConfig, default_decider_for, required_key_env};
use vsa_safety::{GateConfig, RuleGate, Takeover};
use vsa_types::decide::{Answer, Decider, Question};
use vsa_types::{
    AppOpener, CommandSink, Confirmer, CoordinateSpace, InterruptFlag, Mode, ModelError,
    PostTarget, Provider, ScreenGrabber, SessionClock, SharedFrame, StopFlag, Stt,
};

use crate::args::{CaptureKind, ModelArgs, parse_base_url, parse_key_env};
use crate::input::SharedInput;

/// How long each replayed image stays "on screen".
const REPLAY_PERIOD: Duration = Duration::from_secs(1);
/// Frames kept for the planner.
const RING_SIZE: usize = 8;
/// The decider spec of the offline keyword heuristic.
pub const LOCAL_DECIDER: &str = "local";

/// Where commands go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkKind {
    /// Plan the events and post nothing (dry runs of Drive, and Guide).
    Plan,
    /// The system event stream: the real pointer and keyboard.
    Hid,
    /// Inside one app through accessibility, events to its pid as the
    /// fallback (Background, live or dry).
    App,
}

/// Session settings that follow from `(mode, live)`.
#[derive(Clone, Debug)]
pub struct SessionPlan {
    pub brain: BrainConfig,
    pub gate: GateConfig,
    pub sink: SinkKind,
    /// Whether the sink may post (the executor's `live`).
    pub sink_live: bool,
    pub takeover: Takeover,
    /// Print pointing and ink in the terminal (guide mode's answer).
    pub show_targets: bool,
}

impl SessionPlan {
    /// Commands reach the OS: needs the kill switch, a terminal and a yes.
    pub fn acts(&self) -> bool {
        self.brain.acts()
    }
}

/// Options that do not depend on the mode.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanOptions {
    pub no_confirm: bool,
    pub coords: Option<CoordinateSpace>,
}

/// The one function that derives every liveness-dependent setting. Guide
/// never acts, so `live` with Guide is an error.
pub fn plan_session(mode: Mode, live: bool, opts: PlanOptions) -> Result<SessionPlan, String> {
    if live && mode == Mode::Guide {
        return Err("guide mode never acts: leave out --live.".to_owned());
    }
    let (sink, sink_live) = match (mode, live) {
        (Mode::Guide, _) | (Mode::Drive, false) => (SinkKind::Plan, false),
        (Mode::Drive, true) => (SinkKind::Hid, true),
        (Mode::Background, live) => (SinkKind::App, live),
    };
    let brain = BrainConfig {
        mode,
        live,
        coordinate_space: opts.coords,
        ..BrainConfig::default()
    };
    let gate = GateConfig {
        confirmations: !opts.no_confirm,
        can_ask: brain.acts(),
        ..GateConfig::default()
    };
    Ok(SessionPlan {
        gate,
        sink,
        sink_live,
        takeover: Takeover::for_mode(mode, live),
        show_targets: mode == Mode::Guide,
        brain,
    })
}

/// The model config with every `--key-env` and `--base-url` applied.
pub fn model_config(m: &ModelArgs) -> Result<ModelConfig, String> {
    let mut cfg = ModelConfig::default();
    for pair in &m.key_env {
        let (vendor, env) = parse_key_env(pair)?;
        cfg = cfg.with_key_env(&vendor, &env);
    }
    for pair in &m.base_url {
        let (vendor, url) = parse_base_url(pair)?;
        cfg = cfg.with_base_url(&vendor, &url);
    }
    Ok(cfg)
}

/// True when the variable is set and not blank. Never reads it further.
pub fn env_is_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.to_string_lossy().trim().is_empty())
}

/// The variable `spec` needs that is not set, if any. `present` says
/// whether a variable is set (injected so tests need no environment).
pub fn missing_key_env(
    spec: &str,
    cfg: &ModelConfig,
    present: &dyn Fn(&str) -> bool,
) -> Option<String> {
    required_key_env(spec, cfg).filter(|env| !present(env))
}

/// The decider spec a run uses, and a notice when it had to fall back:
/// `--decider`, else the planner's own model (`default_decider_for`); when
/// that needs a key that is not set, the offline `local` decider.
pub fn decider_choice(
    m: &ModelArgs,
    cfg: &ModelConfig,
    present: &dyn Fn(&str) -> bool,
) -> (String, Option<String>) {
    let spec = m
        .decider
        .clone()
        .unwrap_or_else(|| default_decider_for(&m.provider));
    match missing_key_env(&spec, cfg, present) {
        Some(env) => (
            LOCAL_DECIDER.to_owned(),
            Some(format!(
                "decider {spec}: {env} is not set, using the offline 'local' decider"
            )),
        ),
        None => (spec, None),
    }
}

/// What a live session with the offline decider means, in plain words. It
/// describes the gate as wired by [`gate`]: no model can see the screen, so
/// commands judged on screen ask, the rest is keyword matching.
pub const LOCAL_LIVE_WARNING: &str = "WARNING: live run with the offline 'local' decider: \
     risk checks are keyword-only (send, delete, pay, password...). Clicks, drags, \
     double clicks, holding the mouse, element presses and Return/Enter/Space will ask \
     you every time, because nothing can judge them from the screen. Typing, other keys \
     and open run without asking unless a keyword or a fixed rule flags them. Set the \
     decider's API key (see vsa doctor) for screen-aware risk checks.";

/// The planner. A missing key is an error that names the variable.
/// `fake_replies` replace the script of a `fake:` planner (tests).
pub fn planner(
    spec: &str,
    cfg: &ModelConfig,
    fake_replies: &[String],
) -> Result<Arc<dyn Provider>, String> {
    if let Some(env) = missing_key_env(spec, cfg, &env_is_set) {
        return Err(format!(
            "the planner {spec} needs {env}, which is not set. Set it (export {env}=...), \
             pick another model with --provider, or try the offline demo: --provider fake:demo"
        ));
    }
    if !fake_replies.is_empty() {
        let model = spec.trim().strip_prefix("fake:").unwrap_or("script");
        return Ok(Arc::new(
            FakeProvider::new(model).with_replies(fake_replies.iter().cloned()),
        ));
    }
    vsa_models::provider(spec, cfg).map_err(|e| format!("planner {spec}: {e}"))
}

/// The decider for `spec` (already chosen by [`decider_choice`]).
pub fn decider(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Decider>, String> {
    vsa_models::decider(spec, cfg).map_err(|e| format!("decider {spec}: {e}"))
}

/// Speech to text. A missing key is an error, as for the planner.
pub fn stt(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Stt>, String> {
    if let Some(env) = missing_key_env(spec, cfg, &env_is_set) {
        return Err(format!(
            "speech-to-text {spec} needs {env}, which is not set. Set it, or pick another \
             --stt (command:<local whisper> needs no key)"
        ));
    }
    vsa_models::stt(spec, cfg).map_err(|e| format!("speech-to-text {spec}: {e}"))
}

/// The gate's primary risk model when a live run has only the offline
/// decider: it never answers, so the gate falls back to the keyword
/// heuristic and asks about every command it would judge on screen.
struct NoScreenModel;

#[async_trait]
impl Decider for NoScreenModel {
    fn name(&self) -> &str {
        "no screen-aware model"
    }

    async fn decide(
        &self,
        _questions: &[Question],
        _text: &str,
        _images: &[SharedFrame],
    ) -> Result<Vec<Answer>, ModelError> {
        Err(ModelError::Unsupported(
            "no decider that can see the screen".to_owned(),
        ))
    }
}

/// The rule gate: the chosen decider first, the offline one as fallback,
/// `confirmer` when the plan can ask. In a live run whose decider is the
/// offline one, the primary is [`NoScreenModel`] (see [`LOCAL_LIVE_WARNING`]).
pub fn gate(
    plan: &SessionPlan,
    decider: Arc<dyn Decider>,
    decider_spec: &str,
    confirmer: Option<Arc<dyn Confirmer>>,
) -> Arc<RuleGate> {
    let primary: Arc<dyn Decider> = if plan.acts() && decider_spec == LOCAL_DECIDER {
        Arc::new(NoScreenModel)
    } else {
        decider
    };
    let confirmer = confirmer.filter(|_| plan.gate.can_ask);
    Arc::new(RuleGate::new(
        plan.gate.clone(),
        Some(primary),
        Some(Arc::new(LocalDecider::new())),
        confirmer,
    ))
}

/// A grabber and, for ScreenCaptureKit, the handle that makes it rebuild
/// its content filter (the overlay calls it when its windows change).
pub struct Grabber {
    pub grabber: Box<dyn ScreenGrabber>,
    pub invalidator: Option<FilterInvalidator>,
}

/// Replayed images, or the screen under the pointer on macOS.
pub fn grabber(frames: &[PathBuf], kind: CaptureKind) -> Result<Grabber, String> {
    if !frames.is_empty() {
        let g = ReplayGrabber::new(frames.to_vec(), REPLAY_PERIOD)
            .map_err(|e| format!("cannot replay frames: {e}"))?;
        return Ok(Grabber {
            grabber: Box::new(g),
            invalidator: None,
        });
    }
    if !cfg!(target_os = "macos") {
        return Err(format!(
            "screen capture needs macOS (this is {}). Pass --frames a.png b.png to replay images.",
            std::env::consts::OS
        ));
    }
    let display = vsa_macos::display_under_cursor()
        .or_else(|| vsa_macos::displays().into_iter().next())
        .ok_or("no display found to capture")?;
    match kind {
        CaptureKind::Sck => {
            let g = ScreenshotGrabber::new(display, GrabOptions::default())
                .map_err(|e| format!("screen capture: {e}"))?;
            let invalidator = Some(g.invalidator());
            Ok(Grabber {
                grabber: Box::new(g),
                invalidator,
            })
        }
        CaptureKind::Cli => Ok(Grabber {
            grabber: Box::new(
                CliGrabber::new(display).map_err(|e| format!("screen capture: {e}"))?,
            ),
            invalidator: None,
        }),
    }
}

/// Start capturing into a new ring, at the idle rate until a run starts.
pub fn start_capture(
    grabber: Box<dyn ScreenGrabber>,
    clock: SessionClock,
) -> (Arc<FrameRing>, Capturer) {
    let ring = Arc::new(FrameRing::new(RING_SIZE));
    let capturer = Capturer::start(grabber, Arc::clone(&ring), clock, CaptureConfig::default());
    capturer.set_active(false);
    (ring, capturer)
}

/// Where the overlay finds the grabber's [`FilterInvalidator`] once the
/// session has built it (the overlay starts first, on the main thread).
#[derive(Clone, Default)]
pub struct InvalidatorSlot(Arc<Mutex<Option<FilterInvalidator>>>);

impl InvalidatorSlot {
    pub fn set(&self, inv: Option<FilterInvalidator>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = inv;
        }
    }

    /// The overlay's "my windows changed" callback.
    pub fn callback(&self) -> Box<dyn Fn() + Send> {
        let slot = Arc::clone(&self.0);
        Box::new(move || {
            if let Ok(slot) = slot.lock()
                && let Some(inv) = slot.as_ref()
            {
                inv.invalidate();
            }
        })
    }
}

/// The process the background mode acts in.
#[derive(Clone, Debug)]
pub struct TargetApp {
    pub pid: i32,
    pub name: String,
}

/// `--target-app` (a running app) or the frontmost app.
pub fn target_app(name: Option<&str>) -> Result<TargetApp, String> {
    let found = match name {
        Some(n) => vsa_macos::find_app(n).ok_or_else(|| {
            format!(
                "{n} is not running. Open it first, or leave out --target-app to use the frontmost app."
            )
        })?,
        None => vsa_macos::frontmost_app()
            .ok_or("no frontmost app found; name one with --target-app")?,
    };
    Ok(TargetApp {
        pid: found.pid,
        name: found.name,
    })
}

/// The pieces of the command sink.
pub struct SinkParts {
    pub sink: Box<dyn CommandSink>,
    /// Background mode reads the target app's accessibility tree.
    pub elements: Option<Arc<AxElementSource>>,
}

/// Everything a sink needs besides the plan.
pub struct SinkDeps<'a> {
    pub target: Option<&'a TargetApp>,
    pub clock: SessionClock,
    pub stop: &'a StopFlag,
    pub interrupt: &'a InterruptFlag,
    /// Live backends are installed here, so the kill switch can release
    /// what they hold.
    pub input: &'a SharedInput,
}

/// The command sink the plan asks for. Live sinks post through `input`.
pub fn sink(plan: &SessionPlan, d: SinkDeps<'_>) -> Result<SinkParts, String> {
    let opener: Arc<dyn AppOpener> = Arc::new(MacOpener::new());
    let backend = |live: bool| -> Result<Box<dyn vsa_types::InputBackend>, String> {
        if live {
            let b = CgEventBackend::new().map_err(|e| format!("cannot post input: {e}"))?;
            Ok(d.input.install(Box::new(b)))
        } else {
            Ok(Box::new(RecordingBackend::new()))
        }
    };
    let executor = |target: PostTarget, live: bool| -> Result<EventExecutor, String> {
        Ok(
            EventExecutor::new(backend(live)?, target, d.clock, d.stop.clone(), live)
                .with_opener(Arc::clone(&opener))
                .with_interrupt(d.interrupt.clone()),
        )
    };
    match plan.sink {
        SinkKind::Plan => Ok(SinkParts {
            sink: Box::new(executor(PostTarget::Hid, false)?),
            elements: None,
        }),
        SinkKind::Hid => Ok(SinkParts {
            sink: Box::new(executor(PostTarget::Hid, true)?),
            elements: None,
        }),
        SinkKind::App => {
            let app = d.target.ok_or("background mode needs a target app")?;
            let fallback = executor(PostTarget::Process(app.pid), plan.sink_live)?;
            let source = Arc::new(AxElementSource::new(app.pid));
            let exec = BackgroundExecutor::new(
                app.pid,
                Box::new(fallback),
                Arc::clone(&source),
                Arc::clone(&opener),
                d.clock,
                d.stop.clone(),
                plan.sink_live,
            );
            Ok(SinkParts {
                sink: Box::new(exec),
                elements: Some(source),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [(Mode, bool); 6] = [
        (Mode::Drive, false),
        (Mode::Drive, true),
        (Mode::Background, false),
        (Mode::Background, true),
        (Mode::Guide, false),
        (Mode::Guide, true),
    ];

    #[test]
    fn a_h1_one_function_keeps_the_liveness_flags_in_step() {
        for (mode, live) in ALL {
            let plan = plan_session(mode, live, PlanOptions::default());
            if mode == Mode::Guide && live {
                assert!(plan.is_err(), "guide live");
                continue;
            }
            let Ok(plan) = plan else {
                panic!("{mode} live={live}");
            };
            let acts = live && mode != Mode::Guide;
            assert_eq!(plan.brain.mode, mode);
            assert_eq!(plan.brain.live, live);
            assert_eq!(plan.brain.acts(), acts, "{mode} live={live}");
            assert_eq!(plan.gate.can_ask, acts, "{mode} live={live}");
            assert_eq!(plan.sink_live, acts, "{mode} live={live}");
            assert_eq!(plan.acts(), acts);
            assert_eq!(plan.takeover, Takeover::for_mode(mode, live));
            assert_eq!(plan.show_targets, mode == Mode::Guide);
            let want_sink = match (mode, live) {
                (Mode::Drive, true) => SinkKind::Hid,
                (Mode::Background, _) => SinkKind::App,
                _ => SinkKind::Plan,
            };
            assert_eq!(plan.sink, want_sink, "{mode} live={live}");
            assert!(plan.gate.confirmations);
        }
    }

    #[test]
    fn plan_options_reach_the_configs() {
        let plan = plan_session(
            Mode::Drive,
            true,
            PlanOptions {
                no_confirm: true,
                coords: Some(CoordinateSpace::Norm1000),
            },
        )
        .expect("plan");
        assert!(!plan.gate.confirmations);
        assert_eq!(plan.brain.coordinate_space, Some(CoordinateSpace::Norm1000));
        let dry = plan_session(Mode::Drive, false, PlanOptions::default()).expect("plan");
        assert_eq!(dry.brain.coordinate_space, None);
    }

    fn models(provider: &str, decider: Option<&str>) -> ModelArgs {
        ModelArgs {
            provider: provider.into(),
            decider: decider.map(str::to_owned),
            stt: None,
            key_env: Vec::new(),
            base_url: Vec::new(),
        }
    }

    #[test]
    fn a_m4_the_decider_follows_the_planner_unless_given() {
        let cfg = ModelConfig::default();
        let all = |_: &str| true;
        let none = |_: &str| false;
        assert_eq!(
            decider_choice(&models("openai:gpt-x", None), &cfg, &all),
            ("structured:openai:gpt-x".to_owned(), None)
        );
        assert_eq!(
            decider_choice(&models("ollama:qwen:8b", None), &cfg, &none),
            ("structured:ollama:qwen:8b".to_owned(), None)
        );
        assert_eq!(
            decider_choice(&models("fake:demo", None), &cfg, &none),
            ("local".to_owned(), None)
        );
        assert_eq!(
            decider_choice(&models("fake:demo", Some("fake")), &cfg, &none),
            ("fake".to_owned(), None)
        );
        let (spec, notice) = decider_choice(&models("anthropic:m", None), &cfg, &none);
        assert_eq!(spec, "local");
        let notice = notice.expect("notice");
        assert!(
            notice.contains("ANTHROPIC_API_KEY") && notice.contains("'local'"),
            "{notice}"
        );
    }

    #[test]
    fn missing_key_respects_overrides_and_presence() {
        let cfg = ModelConfig::default().with_key_env("anthropic", "MY_ANTHROPIC");
        let none = |_: &str| false;
        let only_mine = |n: &str| n == "MY_ANTHROPIC";
        assert_eq!(
            missing_key_env("anthropic:m", &cfg, &none).as_deref(),
            Some("MY_ANTHROPIC")
        );
        assert_eq!(missing_key_env("anthropic:m", &cfg, &only_mine), None);
        assert_eq!(missing_key_env("fake:demo", &cfg, &none), None);
        assert_eq!(missing_key_env("openai-compatible:m", &cfg, &none), None);
    }

    #[test]
    fn model_config_applies_and_checks_pairs() {
        let mut m = models("fake:demo", None);
        m.key_env = vec!["anthropic".into()];
        assert!(model_config(&m).is_err());
        m.key_env = vec!["anthropic=OTHER".into()];
        m.base_url = vec!["ollama=gpu-box".into()];
        assert!(model_config(&m).is_err());
        m.base_url = vec!["ollama=http://gpu-box:11434/v1".into()];
        let cfg = model_config(&m).expect("valid");
        assert_eq!(
            required_key_env("anthropic:m", &cfg).as_deref(),
            Some("OTHER")
        );
    }

    #[test]
    fn planner_without_key_names_the_variable_and_the_demo() {
        let cfg = ModelConfig::default().with_key_env("anthropic", "VSA_TEST_SURELY_UNSET_KEY");
        let err = planner("anthropic:claude-haiku-5-5", &cfg, &[])
            .err()
            .expect("missing key");
        assert!(err.contains("VSA_TEST_SURELY_UNSET_KEY"), "{err}");
        assert!(err.contains("--provider fake:demo"), "{err}");
        assert!(planner("fake:demo", &cfg, &[]).is_ok());
        let p = planner("fake:t", &cfg, &["done \"x\"".to_owned()]).expect("fake");
        assert_eq!(p.name(), "fake:t");
    }

    #[tokio::test]
    async fn s_h6_live_local_gate_asks_about_clicks() {
        use vsa_types::{Command, MouseButton, ParsedCommand, Point, SafetyGate, Verdict};
        let click = ParsedCommand::canonical(
            Command::Click {
                at: Point::new(5, 5),
                button: MouseButton::Left,
                count: 1,
            },
            0,
        );
        let typed = ParsedCommand::canonical(
            Command::Type {
                text: "hello".into(),
            },
            0,
        );
        let local: Arc<dyn Decider> = Arc::new(LocalDecider::new());
        let live = plan_session(Mode::Drive, true, PlanOptions::default()).expect("plan");
        let g = gate(&live, Arc::clone(&local), LOCAL_DECIDER, None);
        assert_eq!(g.assess(&click, None, "").await.verdict, Verdict::Confirm);
        assert_eq!(g.assess(&typed, None, "").await.verdict, Verdict::Allow);
        // A dry run keeps the plain keyword score (nothing to protect).
        let dry = plan_session(Mode::Drive, false, PlanOptions::default()).expect("plan");
        let g = gate(&dry, local, LOCAL_DECIDER, None);
        assert_eq!(g.assess(&click, None, "").await.verdict, Verdict::Allow);
        assert!(LOCAL_LIVE_WARNING.contains("keyword-only"));
    }

    #[test]
    fn capture_without_frames_off_macos_is_a_clear_error() {
        if cfg!(target_os = "macos") {
            return;
        }
        let Err(err) = grabber(&[], CaptureKind::Sck) else {
            panic!("no capture off macOS");
        };
        assert!(
            err.contains("needs macOS") && err.contains("--frames"),
            "{err}"
        );
    }

    #[test]
    fn invalidator_slot_reaches_the_grabber_handle() {
        let slot = InvalidatorSlot::default();
        let cb = slot.callback();
        cb(); // nothing set yet: harmless
        slot.set(Some(FilterInvalidator::default()));
        cb();
    }

    #[tokio::test]
    async fn dry_sinks_post_nothing_and_background_needs_a_target() {
        let stop = StopFlag::new();
        let interrupt = InterruptFlag::new();
        let input = SharedInput::new();
        let deps = || SinkDeps {
            target: None,
            clock: SessionClock::new(),
            stop: &stop,
            interrupt: &interrupt,
            input: &input,
        };
        for mode in [Mode::Drive, Mode::Guide] {
            let plan = plan_session(mode, false, PlanOptions::default()).expect("plan");
            let Ok(parts) = sink(&plan, deps()) else {
                panic!("dry sink");
            };
            assert!(parts.elements.is_none());
        }
        let plan = plan_session(Mode::Background, false, PlanOptions::default()).expect("plan");
        assert!(sink(&plan, deps()).is_err());
        // Nothing was installed for the kill switch to release.
        assert_eq!(input.release_all(Duration::ZERO), 0);
    }
}
