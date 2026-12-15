//! Building the parts of a session from the command line: models, the frame
//! source, the command sink for the mode, the safety gate and the input tap.
//! No agent logic lives here, only choices between library types.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use vsa_act::{EventExecutor, RecordingBackend};
use vsa_capture::{CaptureConfig, Capturer, FrameRing, ReplayGrabber};
use vsa_macos::{CgEventBackend, CliGrabber, GrabOptions, InputTap, MacOpener, ScreenshotGrabber};
use vsa_macos_ax::{AxElementSource, BackgroundExecutor};
use vsa_models::{LocalDecider, ModelConfig, split_spec};
use vsa_safety::{GateConfig, InputArbiter, RuleGate, Takeover, TerminalConfirmer};
use vsa_types::{
    AppOpener, CommandSink, Decider, InputBackend, Mode, PostTarget, Provider, ScreenGrabber,
    SessionClock, StopFlag, Stt,
};

use crate::args::{CaptureKind, ModelArgs, parse_key_env};

/// Environment variables that hold keys, by vendor, for `doctor`.
pub const KEY_VENDORS: &[&str] = &["anthropic", "openai", "openrouter", "groq"];

/// How long each replayed image stays "on screen".
const REPLAY_PERIOD: Duration = Duration::from_secs(1);
/// Frames kept for the planner.
const RING_SIZE: usize = 8;

/// The model config with every `--key-env` applied.
pub fn model_config(m: &ModelArgs) -> Result<ModelConfig, String> {
    let mut cfg = ModelConfig::default();
    for pair in &m.key_env {
        let (vendor, env) = parse_key_env(pair)?;
        cfg = cfg.with_key_env(&vendor, &env);
    }
    Ok(cfg)
}

/// The vendor whose API key a spec needs, or `None` for specs that need no
/// key (fakes, local servers, the offline decider, a local command).
pub fn key_vendor(spec: &str) -> Option<String> {
    let (vendor, rest) = split_spec(spec);
    match vendor.as_str() {
        "structured" => key_vendor(rest),
        "anthropic" | "openai" | "openrouter" | "groq" => Some(vendor),
        _ => None,
    }
}

/// The variable that is missing for `spec`, if any. `present` says whether
/// an environment variable is set (injected so tests need no environment).
pub fn missing_key_env(
    spec: &str,
    cfg: &ModelConfig,
    present: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let vendor = key_vendor(spec)?;
    let env = cfg.key_env(&vendor)?;
    (!present(&env)).then_some(env)
}

/// True when the variable is set and not blank. Never reads it further.
pub fn env_is_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.to_string_lossy().trim().is_empty())
}

/// The planner. A missing key is an error that names the variable.
pub fn planner(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Provider>, String> {
    if let Some(env) = missing_key_env(spec, cfg, &env_is_set) {
        return Err(format!(
            "the planner {spec} needs {env}, which is not set. Set it (export {env}=...), \
             pick another model with --provider, or try the offline demo: --provider fake:demo"
        ));
    }
    vsa_models::provider(spec, cfg).map_err(|e| format!("planner {spec}: {e}"))
}

/// The decider, falling back to the offline one (with a notice) when its key
/// is missing.
pub fn decider(
    spec: &str,
    cfg: &ModelConfig,
    notice: &dyn Fn(&str),
) -> Result<(Arc<dyn Decider>, String), String> {
    let spec = match missing_key_env(spec, cfg, &env_is_set) {
        Some(env) => {
            notice(&format!(
                "decider {spec}: {env} is not set, using the offline 'local' decider"
            ));
            "local".to_owned()
        }
        None => spec.to_owned(),
    };
    let d = vsa_models::decider(&spec, cfg).map_err(|e| format!("decider {spec}: {e}"))?;
    Ok((d, spec))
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

/// Replayed images, or the screen under the pointer on macOS.
pub fn grabber(frames: &[PathBuf], kind: CaptureKind) -> Result<Box<dyn ScreenGrabber>, String> {
    if !frames.is_empty() {
        let g = ReplayGrabber::new(frames.to_vec(), REPLAY_PERIOD)
            .map_err(|e| format!("cannot replay frames: {e}"))?;
        return Ok(Box::new(g));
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
        CaptureKind::Sck => ScreenshotGrabber::new(display, GrabOptions::default())
            .map(|g| Box::new(g) as Box<dyn ScreenGrabber>)
            .map_err(|e| format!("screen capture: {e}")),
        CaptureKind::Cli => CliGrabber::new(display)
            .map(|g| Box::new(g) as Box<dyn ScreenGrabber>)
            .map_err(|e| format!("screen capture: {e}")),
    }
}

/// Start capturing into a new ring.
pub fn start_capture(
    grabber: Box<dyn ScreenGrabber>,
    clock: SessionClock,
) -> (Arc<FrameRing>, Capturer) {
    let ring = Arc::new(FrameRing::new(RING_SIZE));
    let capturer = Capturer::start(grabber, Arc::clone(&ring), clock, CaptureConfig::default());
    (ring, capturer)
}

/// Who receives user takeover. Only live Drive shares the pointer with the
/// user, so only it is interrupted by the user's input.
pub fn takeover(mode: Mode, live: bool) -> Takeover {
    match mode {
        Mode::Drive if live => Takeover::Interrupt,
        Mode::Drive | Mode::Background | Mode::Guide => Takeover::Ignore,
    }
}

/// Safety gate settings: the user is asked only when the run acts.
pub fn gate_config(mode: Mode, live: bool, no_confirm: bool) -> GateConfig {
    GateConfig {
        confirmations: !no_confirm,
        can_ask: live && mode != Mode::Guide,
        ..GateConfig::default()
    }
}

/// The rule gate with the offline decider as fallback and the terminal as
/// the confirmer when the run acts.
pub fn gate(mode: Mode, live: bool, no_confirm: bool, decider: Arc<dyn Decider>) -> Arc<RuleGate> {
    let cfg = gate_config(mode, live, no_confirm);
    let confirmer: Option<Arc<dyn vsa_types::Confirmer>> = if cfg.can_ask {
        Some(Arc::new(TerminalConfirmer::new()))
    } else {
        None
    };
    Arc::new(RuleGate::new(
        cfg,
        Some(decider),
        Some(Arc::new(LocalDecider::new())),
        confirmer,
    ))
}

/// Feed the input tap into the arbiter. `Err` says why there is no tap.
pub fn input_tap(arbiter: &Arc<InputArbiter>) -> Result<InputTap, String> {
    let a = Arc::clone(arbiter);
    InputTap::start(Box::new(move |input| a.handle(input))).map_err(|e| e.to_string())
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
            format!("{n} is not running. Open it first, or leave out --target-app to use the frontmost app.")
        })?,
        None => vsa_macos::frontmost_app()
            .ok_or("no frontmost app found; name one with --target-app")?,
    };
    Ok(TargetApp {
        pid: found.pid,
        name: found.name,
    })
}

/// The pieces of the command sink for one mode.
pub struct SinkParts {
    pub sink: Box<dyn CommandSink>,
    /// Background mode reads the target app's accessibility tree.
    pub elements: Option<Arc<AxElementSource>>,
}

/// The command sink for `mode`. Guide and runs that are not live plan only;
/// live drive posts to the system stream; background acts inside one app
/// (not live: it decides its accessibility routes without taking them).
pub fn sink(
    mode: Mode,
    live: bool,
    target: Option<&TargetApp>,
    clock: SessionClock,
    stop: &StopFlag,
) -> Result<SinkParts, String> {
    let opener: Arc<dyn AppOpener> = Arc::new(MacOpener::new());
    match (mode, live) {
        (Mode::Guide, _) | (Mode::Drive, false) => {
            let exec = EventExecutor::new(
                Box::new(RecordingBackend::new()),
                PostTarget::Hid,
                clock,
                stop.clone(),
                false,
            )
            .with_opener(opener);
            Ok(SinkParts {
                sink: Box::new(exec),
                elements: None,
            })
        }
        (Mode::Drive, true) => {
            let backend = CgEventBackend::new().map_err(|e| format!("cannot post input: {e}"))?;
            let exec = EventExecutor::new(
                Box::new(backend),
                PostTarget::Hid,
                clock,
                stop.clone(),
                true,
            )
            .with_opener(opener);
            Ok(SinkParts {
                sink: Box::new(exec),
                elements: None,
            })
        }
        (Mode::Background, _) => {
            let app = target.ok_or("background mode needs a target app")?;
            let backend: Box<dyn InputBackend> = if live {
                Box::new(CgEventBackend::new().map_err(|e| format!("cannot post input: {e}"))?)
            } else {
                Box::new(RecordingBackend::new())
            };
            let fallback = EventExecutor::new(
                backend,
                PostTarget::Process(app.pid),
                clock,
                stop.clone(),
                live,
            )
            .with_opener(Arc::clone(&opener));
            let source = Arc::new(AxElementSource::new(app.pid));
            let exec = BackgroundExecutor::new(
                app.pid,
                Box::new(fallback),
                Arc::clone(&source),
                opener,
                clock,
                stop.clone(),
                live,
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

    #[test]
    fn key_vendors_by_spec() {
        let table = [
            ("anthropic:claude-haiku-5-5", Some("anthropic")),
            ("structured:anthropic:claude-haiku-5-5", Some("anthropic")),
            ("structured:openrouter:google/x", Some("openrouter")),
            ("openai:gpt-x", Some("openai")),
            ("groq:whisper", Some("groq")),
            ("Anthropic:m", Some("anthropic")),
            ("fake:demo", None),
            ("local", None),
            ("fake", None),
            ("ollama:llama3.2:3b", None),
            ("lmstudio:m", None),
            ("openai-compatible:m", None),
            ("structured:ollama:m", None),
            ("command:whisper-cli -f", None),
        ];
        for (spec, want) in table {
            assert_eq!(key_vendor(spec).as_deref(), want, "{spec}");
        }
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
        assert_eq!(
            missing_key_env("openai:m", &cfg, &only_mine).as_deref(),
            Some("OPENAI_API_KEY")
        );
        assert_eq!(missing_key_env("fake:demo", &cfg, &none), None);
    }

    #[test]
    fn model_config_rejects_bad_key_env() {
        let m = ModelArgs {
            provider: "fake:demo".into(),
            decider: "local".into(),
            stt: None,
            key_env: vec!["anthropic".into()],
        };
        assert!(model_config(&m).is_err());
        let ok = ModelArgs {
            key_env: vec!["anthropic=OTHER".into()],
            ..m
        };
        let cfg = model_config(&ok).expect("valid");
        assert_eq!(cfg.key_env("anthropic").as_deref(), Some("OTHER"));
    }

    #[test]
    fn planner_without_key_names_the_variable_and_the_demo() {
        let cfg = ModelConfig::default().with_key_env("anthropic", "VSA_TEST_SURELY_UNSET_KEY");
        let err = planner("anthropic:claude-haiku-5-5", &cfg)
            .err()
            .expect("missing key");
        assert!(err.contains("VSA_TEST_SURELY_UNSET_KEY"), "{err}");
        assert!(err.contains("--provider fake:demo"), "{err}");
        assert!(planner("fake:demo", &cfg).is_ok());
    }

    #[test]
    fn decider_falls_back_to_local_with_a_notice() {
        let cfg = ModelConfig::default().with_key_env("anthropic", "VSA_TEST_SURELY_UNSET_KEY");
        let notices = std::sync::Mutex::new(Vec::<String>::new());
        let note = |s: &str| {
            if let Ok(mut n) = notices.lock() {
                n.push(s.to_owned());
            }
        };
        let (_, spec) = decider("structured:anthropic:m", &cfg, &note).expect("falls back");
        assert_eq!(spec, "local");
        let (_, spec) = decider("local", &cfg, &note).expect("local");
        assert_eq!(spec, "local");
        let n = notices.lock().map(|n| n.clone()).unwrap_or_default();
        assert_eq!(n.len(), 1);
        assert!(n[0].contains("VSA_TEST_SURELY_UNSET_KEY"));
    }

    #[test]
    fn mode_settings() {
        assert_eq!(takeover(Mode::Drive, true), Takeover::Interrupt);
        for (m, live) in [
            (Mode::Drive, false),
            (Mode::Background, true),
            (Mode::Background, false),
            (Mode::Guide, false),
        ] {
            assert_eq!(takeover(m, live), Takeover::Ignore, "{m} live={live}");
        }
        for (mode, live, can_ask) in [
            (Mode::Drive, false, false),
            (Mode::Guide, false, false),
            (Mode::Guide, true, false),
            (Mode::Drive, true, true),
            (Mode::Background, true, true),
            (Mode::Background, false, false),
        ] {
            let g = gate_config(mode, live, false);
            assert_eq!(g.can_ask, can_ask, "{mode} live={live}");
            assert!(g.confirmations);
        }
        assert!(!gate_config(Mode::Drive, true, true).confirmations);
    }

    #[test]
    fn capture_without_frames_off_macos_is_a_clear_error() {
        if cfg!(target_os = "macos") {
            return;
        }
        let err = grabber(&[], CaptureKind::Sck).err().expect("no capture");
        assert!(
            err.contains("needs macOS") && err.contains("--frames"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn dry_run_sink_posts_nothing() {
        let Ok(parts) = sink(
            Mode::Drive,
            false,
            None,
            SessionClock::new(),
            &StopFlag::new(),
        ) else {
            panic!("dry-run sink");
        };
        assert!(parts.elements.is_none());
        for live in [false, true] {
            assert!(
                sink(
                    Mode::Background,
                    live,
                    None,
                    SessionClock::new(),
                    &StopFlag::new()
                )
                .is_err()
            );
        }
    }
}
