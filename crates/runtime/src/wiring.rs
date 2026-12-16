//! Building the parts of a session: models, the frame source, the command
//! sink, the safety gate and the brain's settings. No agent logic lives
//! here, only choices between library types.
//!
//! [`plan_session`] is the one place that turns `(mode, live)` into the
//! brain's config, the gate's config, the sink and the takeover policy, so
//! the three liveness flags (brain, gate, executor) cannot disagree.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vsa_act::{EventExecutor, RecordingBackend};
use vsa_brain::{BrainConfig, ReceiverFn};
use vsa_capture::{CaptureConfig, Capturer, FrameRing, ReplayGrabber};
use vsa_macos::{
    AppInfo, CgEventBackend, CliGrabber, FilterInvalidator, GrabOptions, MacOpener,
    ScreenshotGrabber,
};
use vsa_macos_ax::{AxElementSource, BackgroundExecutor, DriveElementSource, DriveExecutor};
use vsa_models::{
    FakeProvider, LocalDecider, ModelConfig, default_decider_for, is_fake_spec, required_key_env,
};
use vsa_safety::{GateConfig, RuleGate, Takeover};
use vsa_types::decide::Decider;
use vsa_types::{
    AppOpener, AppRef, Autonomy, CommandSink, Confirmer, CoordinateSpace, ElementSource,
    InterruptFlag, Mode, PostTarget, Provider, ScreenGrabber, SessionClock, StopFlag, Stt,
};

use crate::input::SharedInput;

/// How screenshots are taken on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureKind {
    /// ScreenCaptureKit one-shot screenshots.
    #[default]
    Sck,
    /// `/usr/sbin/screencapture` (slower fallback; cannot hide the overlay).
    Cli,
}

/// The model specs of a session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelChoice {
    pub provider: String,
    /// `None`: the planner's own model (`default_decider_for`).
    pub decider: Option<String>,
    /// Speech to text, for voice input only.
    pub stt: Option<String>,
}

/// Resolves an environment variable name to its value (`None`: unset).
pub type KeyLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// How long each replayed image stays "on screen".
const REPLAY_PERIOD: Duration = Duration::from_secs(1);
/// Frames kept for the planner.
const RING_SIZE: usize = 8;
/// The decider spec of the offline keyword heuristic, used when the chosen
/// decider has no key. (What the gate does with a decider that cannot see
/// the screen comes from `Decider::sees_screen`, never from this name.)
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
    pub takeover: Takeover,
    /// Drive mode with the front app's element table.
    pub drive_elements: bool,
}

impl SessionPlan {
    /// Commands reach the OS: needs the kill switch, a terminal and a yes.
    pub fn acts(&self) -> bool {
        self.brain.acts()
    }

    /// Print pointing and ink in the terminal (guide mode's answer).
    pub fn show_targets(&self) -> bool {
        self.brain.mode == Mode::Guide
    }
}

/// Options that do not depend on the mode.
#[derive(Clone, Copy, Debug)]
pub struct PlanOptions {
    pub autonomy: Autonomy,
    pub coords: Option<CoordinateSpace>,
    pub max_turns: u32,
    pub max_seconds: f64,
    pub auto_pause: Duration,
    /// Drive mode reads the front app's element table (not with replayed
    /// frames: the table would describe another screen).
    pub drive_elements: bool,
}

impl Default for PlanOptions {
    fn default() -> Self {
        let brain = BrainConfig::default();
        Self {
            autonomy: Autonomy::Ask,
            coords: None,
            max_turns: brain.max_turns,
            max_seconds: brain.max_seconds,
            auto_pause: brain.auto_pause,
            drive_elements: false,
        }
    }
}

/// How long a turn waits for the front app's table in Drive mode (the walk
/// itself stops after about 0.8 s).
const DRIVE_ELEMENT_WAIT: Duration = Duration::from_millis(1000);

/// The one function that derives every liveness-dependent setting. Guide
/// never acts, so `live` with Guide is an error.
pub fn plan_session(mode: Mode, live: bool, opts: PlanOptions) -> Result<SessionPlan, String> {
    if live && mode == Mode::Guide {
        return Err("guide mode never acts: leave out --live.".to_owned());
    }
    let sink = match (mode, live) {
        (Mode::Guide, _) | (Mode::Drive, false) => SinkKind::Plan,
        (Mode::Drive, true) => SinkKind::Hid,
        (Mode::Background, _) => SinkKind::App,
    };
    let defaults = BrainConfig::default();
    let brain = BrainConfig {
        mode,
        live,
        coordinate_space: opts.coords,
        autonomy: opts.autonomy,
        max_turns: opts.max_turns,
        max_seconds: opts.max_seconds,
        auto_pause: opts.auto_pause,
        element_wait: if mode == Mode::Drive && opts.drive_elements {
            DRIVE_ELEMENT_WAIT
        } else {
            defaults.element_wait
        },
        ..defaults
    };
    let gate = GateConfig {
        can_ask: brain.acts(),
        autonomy: opts.autonomy,
        ..GateConfig::default()
    };
    Ok(SessionPlan {
        gate,
        sink,
        takeover: Takeover::for_mode(mode, live),
        drive_elements: opts.drive_elements && mode == Mode::Drive,
        brain,
    })
}

/// The model config with every key variable override (`vendor`, `ENV`),
/// base URL (`vendor`, `URL`) and key lookup applied.
pub fn model_config(
    key_envs: &[(String, String)],
    base_urls: &[(String, String)],
    lookup: Option<&KeyLookup>,
) -> ModelConfig {
    let mut cfg = ModelConfig::default();
    for (vendor, env) in key_envs {
        cfg = cfg.with_key_env(vendor, env);
    }
    for (vendor, url) in base_urls {
        cfg = cfg.with_base_url(vendor, url);
    }
    if let Some(f) = lookup {
        let f = Arc::clone(f);
        cfg = cfg.with_key_lookup(move |name| f(name));
    }
    cfg
}

/// True when the variable is set and not blank. Never reads it further.
pub fn env_is_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.to_string_lossy().trim().is_empty())
}

/// Whether a key variable is set, through `lookup` when given, else in the
/// process environment. Never keeps the value.
pub fn key_is_set(lookup: Option<&KeyLookup>, name: &str) -> bool {
    match lookup {
        Some(f) => f(name).is_some_and(|v| !v.trim().is_empty()),
        None => env_is_set(name),
    }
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
    m: &ModelChoice,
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

/// What a live `Autonomy::Ask` session means when the decider cannot see
/// the screen (`!Decider::sees_screen()`, e.g. the offline `local` one):
/// commands whose risk depends on the screen are unjudged, so they ask.
pub fn blind_decider_warning(decider: &str) -> String {
    format!(
        "WARNING: live run with a decider that cannot see the screen ({}): risk checks are \
         keyword-only (send, delete, pay, password...). Clicks, drags, double clicks, holding \
         the mouse, element presses and every key press except arrows, Tab, Escape and a few \
         safe shortcuts ask you every time (nothing can judge them from the screen). Typing \
         and open run unless a keyword or a fixed rule flags them. Set the decider's API key \
         for screen-aware risk checks, or use --autonomy auto.",
        vsa_types::text::escape_hidden(decider)
    )
}

/// The start-up line of a live run in `Autonomy::Auto`.
pub const AUTO_LINE: &str = "autonomy auto: the agent acts without asking. It still never \
     types dangerous shell commands or into the app that runs it, pauses a few seconds before \
     the cmd+delete family and text that presses Return (stop it then), and your own mouse or \
     keyboard input takes over in drive mode.";

/// Test doubles never judge a live run: a fake decider scores everything 0.
pub fn check_live_decider(acts: bool, decider_spec: &str) -> Result<(), String> {
    if acts && is_fake_spec(decider_spec) {
        return Err(format!(
            "the decider {} is a test double (it scores every command as safe): a live run \
             needs a real decider, or leave out --decider.",
            vsa_types::text::escape_hidden(decider_spec)
        ));
    }
    Ok(())
}

/// The planner. A missing key is an error that names the variable.
/// `fake_replies` replace the script of a `fake:` planner (tests).
pub fn planner(
    spec: &str,
    cfg: &ModelConfig,
    fake_replies: &[String],
) -> Result<Arc<dyn Provider>, String> {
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

/// Speech to text (a missing key is checked by the caller).
pub fn stt(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Stt>, String> {
    vsa_models::stt(spec, cfg).map_err(|e| format!("speech-to-text {spec}: {e}"))
}

/// The rule gate: the chosen decider first, the offline one as fallback,
/// `confirmer` when the plan can ask, the pids of the terminal that runs
/// vsa (input that would reach it is refused), and whether the brain reads
/// the receiver before each command (`receiver_expected`: then a receiver
/// it cannot tell is refused too). A decider that cannot see the screen is
/// handled by the gate (`Decider::sees_screen`).
pub fn gate(
    plan: &SessionPlan,
    decider: Arc<dyn Decider>,
    confirmer: Option<Arc<dyn Confirmer>>,
    own_terminal: Vec<i32>,
    receiver_expected: bool,
) -> Arc<RuleGate> {
    let confirmer = confirmer.filter(|_| plan.gate.can_ask);
    let cfg = GateConfig {
        own_terminal,
        receiver_expected: receiver_expected && plan.acts(),
        ..plan.gate.clone()
    };
    Arc::new(RuleGate::new(
        cfg,
        Some(decider),
        Some(Arc::new(LocalDecider::new())),
        confirmer,
    ))
}

/// Who receives input right now, for the gate: the frontmost app in a live
/// drive run, the target app in background mode. `None` in other runs
/// (nothing reaches an app).
pub fn receiver(plan: &SessionPlan, target: Option<&AppInfo>) -> Option<ReceiverFn> {
    match (plan.sink, target) {
        (SinkKind::App, Some(t)) => {
            let app = AppRef::from(t.clone());
            Some(Arc::new(move || Some(app.clone())))
        }
        (SinkKind::Hid, _) => Some(Arc::new(|| vsa_macos::frontmost_app().map(AppRef::from))),
        _ => None,
    }
}

/// A grabber and, for ScreenCaptureKit, the handle that makes it rebuild
/// its content filter (the overlay calls it when its windows change).
pub struct Grabber {
    pub grabber: Box<dyn ScreenGrabber>,
    pub invalidator: Option<FilterInvalidator>,
}

/// Screen Recording as ScreenCaptureKit sees it: the preflight
/// (`CGPreflightScreenCaptureAccess`) may disagree with ScreenCaptureKit
/// for a tool run under a terminal, so when the ScreenCaptureKit grabber
/// could be made (`sck_grabber_made`), a missing Screen Recording reported
/// by the preflight is dropped; when it failed, it stays. `None`: the
/// screencapture fallback, where the preflight decides.
pub fn screen_recording_by_capture(
    mut missing: Vec<vsa_macos::MissingPermission>,
    sck_grabber_made: Option<bool>,
) -> Vec<vsa_macos::MissingPermission> {
    if sck_grabber_made == Some(true) {
        missing.retain(|m| m.kind != vsa_macos::PermissionKind::ScreenRecording);
    }
    missing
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

/// The app background mode acts in: `--target-app` (a running app), else
/// the frontmost app that is not the terminal running vsa
/// (`vsa_macos::default_target_app`).
pub fn target_app(name: Option<&str>, skip: &[i32]) -> Result<AppInfo, String> {
    match name {
        Some(n) => vsa_macos::find_app(n).ok_or_else(|| {
            format!(
                "{} is not running. Open it first, or leave out --target-app to use the app in \
                 front.",
                vsa_types::text::escape_hidden(n)
            )
        }),
        None => vsa_macos::default_target_app()
            .filter(|a| !skip.contains(&a.pid))
            .ok_or_else(|| {
                "no app other than this terminal is in front; name one with --target-app".to_owned()
            }),
    }
}

/// The pieces of the command sink.
pub struct SinkParts {
    pub sink: Box<dyn CommandSink>,
    /// The element tables the brain reads: the target app's (Background),
    /// the front app's (Drive with elements).
    pub elements: Option<Arc<dyn ElementSource>>,
}

/// The pid of the app in front, or `None` when it must not be read (the
/// app hosting the agent) or is unknown.
pub type FrontPid = Arc<dyn Fn() -> Option<i32> + Send + Sync>;

/// Everything a sink needs besides the plan.
pub struct SinkDeps<'a> {
    pub target: Option<&'a AppInfo>,
    pub clock: SessionClock,
    pub stop: &'a StopFlag,
    pub interrupt: &'a InterruptFlag,
    /// The live backend, installed once per session: the kill switch can
    /// release what it holds.
    pub input: &'a SharedInput,
    /// Drive mode with elements: the app whose table is read.
    pub front: Option<FrontPid>,
}

/// The command sink the plan asks for. Live sinks post through `input`.
pub fn sink(plan: &SessionPlan, d: SinkDeps<'_>) -> Result<SinkParts, String> {
    let opener: Arc<dyn AppOpener> = Arc::new(MacOpener::new());
    let backend = |live: bool| -> Result<Box<dyn vsa_types::InputBackend>, String> {
        if !live {
            return Ok(Box::new(RecordingBackend::new()));
        }
        if !d.input.is_installed() {
            let b = CgEventBackend::new().map_err(|e| format!("cannot post input: {e}"))?;
            drop(d.input.install(Box::new(b)));
        }
        Ok(d.input.handle())
    };
    // Drive mode: `#N` on the front app's table, with the real pointer.
    let drive = |exec: EventExecutor| -> SinkParts {
        match (&d.front, plan.drive_elements) {
            (Some(front), true) => {
                let source = Arc::new(DriveElementSource::new(Arc::clone(front)));
                let sink = DriveExecutor::new(
                    Box::new(exec),
                    Arc::clone(&source),
                    d.clock,
                    d.stop.clone(),
                    plan.acts(),
                );
                SinkParts {
                    sink: Box::new(sink),
                    elements: Some(source as Arc<dyn ElementSource>),
                }
            }
            _ => SinkParts {
                sink: Box::new(exec),
                elements: None,
            },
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
        SinkKind::Plan if plan.brain.mode == Mode::Guide => Ok(SinkParts {
            sink: Box::new(executor(PostTarget::Hid, false)?),
            elements: None,
        }),
        SinkKind::Plan => Ok(drive(executor(PostTarget::Hid, false)?)),
        SinkKind::Hid => Ok(drive(executor(PostTarget::Hid, true)?)),
        SinkKind::App => {
            let app = d.target.ok_or("background mode needs a target app")?;
            let fallback = executor(PostTarget::Process(app.pid), plan.acts())?;
            let source = Arc::new(AxElementSource::new(app.pid));
            let exec = BackgroundExecutor::new(
                app.pid,
                Box::new(fallback),
                Arc::clone(&source),
                Arc::clone(&opener),
                d.clock,
                d.stop.clone(),
                plan.acts(),
            )
            // Pixel clicks are judged on the screenshot, which shows the app
            // in front: they only run while the target app is that app.
            .with_front_check(Arc::new(|| vsa_macos::frontmost_app().map(|a| a.pid)));
            Ok(SinkParts {
                sink: Box::new(exec),
                elements: Some(source as Arc<dyn ElementSource>),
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
    fn one_function_keeps_the_liveness_flags_in_step() {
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
            assert_eq!(plan.acts(), acts, "{mode} live={live}");
            assert_eq!(plan.takeover, Takeover::for_mode(mode, live));
            assert_eq!(plan.show_targets(), mode == Mode::Guide);
            assert!(
                plan.gate.own_terminal.is_empty(),
                "learnt at the start-up yes"
            );
            assert!(
                !plan.gate.receiver_expected,
                "set when the receiver is wired"
            );
            let want_sink = match (mode, live) {
                (Mode::Drive, true) => SinkKind::Hid,
                (Mode::Background, _) => SinkKind::App,
                _ => SinkKind::Plan,
            };
            assert_eq!(plan.sink, want_sink, "{mode} live={live}");
            assert!(plan.gate.confirmations);
            assert_eq!(plan.gate.autonomy, Autonomy::Ask);
            assert!(!plan.drive_elements);
        }
    }

    #[test]
    fn plan_options_reach_the_configs() {
        let plan = plan_session(
            Mode::Drive,
            true,
            PlanOptions {
                autonomy: Autonomy::Auto,
                coords: Some(CoordinateSpace::Norm1000),
                max_turns: 30,
                max_seconds: 300.0,
                auto_pause: Duration::from_secs(2),
                drive_elements: true,
            },
        )
        .expect("plan");
        assert_eq!(plan.gate.autonomy, Autonomy::Auto);
        assert_eq!(plan.brain.autonomy, Autonomy::Auto);
        assert_eq!((plan.brain.max_turns, plan.brain.max_seconds), (30, 300.0));
        assert_eq!(plan.brain.auto_pause, Duration::from_secs(2));
        assert!(plan.drive_elements);
        assert_eq!(plan.brain.element_wait, DRIVE_ELEMENT_WAIT);
        assert_eq!(plan.brain.coordinate_space, Some(CoordinateSpace::Norm1000));
        let dry = plan_session(Mode::Drive, false, PlanOptions::default()).expect("plan");
        assert_eq!(dry.brain.coordinate_space, None);
    }

    fn models(provider: &str, decider: Option<&str>) -> ModelChoice {
        ModelChoice {
            provider: provider.into(),
            decider: decider.map(str::to_owned),
            stt: None,
        }
    }

    #[test]
    fn the_decider_follows_the_planner_unless_given() {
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
    fn model_config_applies_overrides_and_the_key_lookup() {
        let lookup: KeyLookup =
            Arc::new(|name: &str| (name == "OTHER").then(|| "sk-from-keychain".to_owned()));
        let cfg = model_config(
            &[("anthropic".into(), "OTHER".into())],
            &[("ollama".into(), "http://gpu-box:11434/v1".into())],
            Some(&lookup),
        );
        assert_eq!(
            required_key_env("anthropic:m", &cfg).as_deref(),
            Some("OTHER")
        );
        assert!(key_is_set(Some(&lookup), "OTHER"));
        assert!(!key_is_set(Some(&lookup), "ANTHROPIC_API_KEY"));
        let blank: KeyLookup = Arc::new(|_| Some("  ".to_owned()));
        assert!(!key_is_set(Some(&blank), "OTHER"));
    }

    #[test]
    fn planner_builds_fakes_with_scripted_replies() {
        let cfg = ModelConfig::default();
        assert!(planner("fake:demo", &cfg, &[]).is_ok());
        let p = planner("fake:t", &cfg, &["done \"x\"".to_owned()]).expect("fake");
        assert_eq!(p.name(), "fake:t");
    }

    fn click() -> vsa_types::ParsedCommand {
        use vsa_types::{Command, MouseButton, ParsedCommand, Point};
        ParsedCommand::canonical(
            Command::Click {
                at: Point::new(5, 5),
                button: MouseButton::Left,
                count: 1,
            },
            0,
        )
    }

    #[tokio::test]
    async fn a_decider_that_cannot_see_the_screen_asks_about_clicks_however_spelled() {
        use vsa_types::{Command, ParsedCommand, SafetyGate, Verdict};
        let typed = ParsedCommand::canonical(
            Command::Type {
                text: "hello".into(),
            },
            0,
        );
        let cfg = ModelConfig::default();
        for spec in ["local", "LOCAL", " local", "local:x"] {
            let local = decider(spec, &cfg).expect("local decider");
            assert!(!local.sees_screen(), "{spec}");
            for live in [true, false] {
                // A dry run shows what live would do.
                let plan = plan_session(Mode::Drive, live, PlanOptions::default()).expect("plan");
                let g = gate(&plan, Arc::clone(&local), None, Vec::new(), false);
                let v = g.assess(&click(), None, "").await;
                assert_eq!(v.verdict, Verdict::Confirm, "{spec} live={live}");
                assert!(v.unjudged, "{spec}");
                assert_eq!(g.assess(&typed, None, "").await.verdict, Verdict::Allow);
            }
        }
    }

    #[tokio::test]
    async fn auto_judges_nothing_with_the_decider_and_still_refuses_the_host() {
        use vsa_types::{HeldState, SafetyGate, Situation, Verdict};
        let plan = plan_session(
            Mode::Drive,
            true,
            PlanOptions {
                autonomy: Autonomy::Auto,
                ..PlanOptions::default()
            },
        )
        .expect("plan");
        let local = decider("local", &ModelConfig::default()).expect("local");
        let g = gate(&plan, local, None, vec![300], true);
        let held = HeldState::default();
        let app = AppRef {
            pid: 400,
            name: "TextEdit".into(),
            bundle_id: Some("com.apple.TextEdit".into()),
        };
        let now = Situation {
            held: &held,
            receiver: Some(&app),
        };
        let v = g.assess(&click(), None, "").await;
        assert!(v.risk.is_none());
        let v = g.finalize(&click(), v, &now).await;
        assert_eq!(v.verdict, Verdict::Allow, "{}", v.reason);
        let host = AppRef { pid: 300, ..app };
        let now = Situation {
            held: &held,
            receiver: Some(&host),
        };
        let v = g.assess(&click(), None, "").await;
        assert_eq!(g.finalize(&click(), v, &now).await.verdict, Verdict::Deny);
        assert!(blind_decider_warning("local").contains("ask you every time"));
        assert!(AUTO_LINE.contains("takes over"));
    }

    #[tokio::test]
    async fn the_gate_refuses_input_to_the_terminal_that_runs_vsa() {
        use vsa_types::{HeldState, SafetyGate, Situation, Verdict};
        let plan = plan_session(Mode::Drive, true, PlanOptions::default()).expect("plan");
        let screen = Arc::new(vsa_models::FakeDecider::new()) as Arc<dyn Decider>;
        let g = gate(&plan, screen, None, vec![300], true);
        let terminal = AppRef {
            pid: 300,
            name: "ターミナル".into(),
            bundle_id: Some("com.apple.Terminal".into()),
        };
        let held = HeldState::default();
        let now = Situation {
            held: &held,
            receiver: Some(&terminal),
        };
        let v = g.assess(&click(), None, "").await;
        let v = g.finalize(&click(), v, &now).await;
        assert_eq!(v.verdict, Verdict::Deny, "{}", v.reason);
        assert!(v.reason.contains("terminal"), "{}", v.reason);
        // A live run that cannot tell who receives the input refuses it.
        let unknown = Situation {
            held: &held,
            receiver: None,
        };
        let v = g.assess(&click(), None, "").await;
        let v = g.finalize(&click(), v, &unknown).await;
        assert_eq!(v.verdict, Verdict::Deny, "{}", v.reason);
        assert!(
            v.reason.starts_with("cannot tell which app"),
            "{}",
            v.reason
        );
    }

    #[test]
    fn screen_capture_kit_decides_screen_recording() {
        use vsa_macos::{MissingPermission, PermissionKind};
        let missing = |kind, name| MissingPermission {
            kind,
            name,
            settings_pane: "pane",
            needs_restart: false,
        };
        let both = vec![
            missing(PermissionKind::ScreenRecording, "Screen Recording"),
            missing(PermissionKind::Accessibility, "Accessibility"),
        ];
        let kinds = |m: Vec<MissingPermission>| m.into_iter().map(|m| m.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds(screen_recording_by_capture(both.clone(), Some(true))),
            [PermissionKind::Accessibility]
        );
        assert_eq!(
            kinds(screen_recording_by_capture(both.clone(), Some(false))).len(),
            2
        );
        assert_eq!(kinds(screen_recording_by_capture(both, None)).len(), 2);
    }

    #[test]
    fn fake_deciders_are_refused_for_live_runs_only() {
        for spec in ["fake", "fake:x", "structured:fake:x", " FAKE "] {
            assert!(check_live_decider(true, spec).is_err(), "{spec}");
            assert!(check_live_decider(false, spec).is_ok(), "{spec}");
        }
        assert!(check_live_decider(true, "local").is_ok());
        assert!(check_live_decider(true, "structured:anthropic:m").is_ok());
    }

    #[test]
    fn the_receiver_is_the_target_in_background_and_nothing_in_dry_drive_runs() {
        let target = AppInfo {
            pid: 42,
            name: "Notes".into(),
            bundle_id: Some("com.apple.Notes".into()),
        };
        let bg = plan_session(Mode::Background, false, PlanOptions::default()).expect("plan");
        let r = receiver(&bg, Some(&target)).expect("background receiver");
        assert_eq!(r().map(|a| a.pid), Some(42));
        let dry = plan_session(Mode::Drive, false, PlanOptions::default()).expect("plan");
        assert!(receiver(&dry, None).is_none());
        let guide = plan_session(Mode::Guide, false, PlanOptions::default()).expect("plan");
        assert!(receiver(&guide, None).is_none());
        let live = plan_session(Mode::Drive, true, PlanOptions::default()).expect("plan");
        assert!(receiver(&live, None).is_some());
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
            front: None,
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
