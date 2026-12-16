//! The command line: argument structs and the rules that tie flags together.
//!
//! Everything here is pure so the rules are unit-tested; the subcommands
//! only read the validated values. Facts about the running process (is
//! stdin a terminal, is this macOS) come in through [`Env`].

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use vsa_models::{DEFAULT_PROVIDER, is_fake_spec};
use vsa_runtime::{DEFAULT_AUTO_PAUSE, DEFAULT_MAX_SECONDS, DEFAULT_MAX_TURNS};
use vsa_types::{Autonomy, CoordinateSpace, Mode, StopKey};

#[derive(Debug, Parser)]
#[command(
    name = "vsa",
    version,
    about = "A voice and screen agent for macOS (14 or later).",
    long_about = "A voice and screen agent for macOS (14 or later).\n\n\
        Nothing reaches your apps unless you pass --live: without it every mode is a \
        dry run that plans, judges and shows the exact input it would post."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Cmd,
}

#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Run one task (typed or spoken) against the screen.
    Run(RunArgs),
    /// Check permissions, displays, keys and models, and say what to fix.
    Doctor(DoctorArgs),
    /// Parse command lines from stdin and show the OS events they map to.
    Parse(ParseArgs),
    /// Capture the screen for a while and print the capture statistics.
    Capture(CaptureArgs),
    /// Print the outcome and timing table of the newest run log in a folder.
    Replay(ReplayArgs),
    /// Serve the local HTTP API of docs/API.md on 127.0.0.1 (for the menu bar
    /// app and other local apps).
    Serve(ServeArgs),
}

/// How screenshots are taken on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum CaptureKind {
    /// ScreenCaptureKit one-shot screenshots.
    #[default]
    Sck,
    /// `/usr/sbin/screencapture` (slower fallback; cannot hide the overlay).
    Cli,
}

/// How the planner writes X and Y (`--coords`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CoordsArg {
    /// Screenshot pixels.
    Pixels,
    /// A 0-1000 grid over the screenshot.
    Norm1000,
}

impl CaptureKind {
    pub fn runtime(self) -> vsa_runtime::CaptureKind {
        match self {
            Self::Sck => vsa_runtime::CaptureKind::Sck,
            Self::Cli => vsa_runtime::CaptureKind::Cli,
        }
    }
}

impl CoordsArg {
    pub fn space(self) -> CoordinateSpace {
        match self {
            Self::Pixels => CoordinateSpace::Pixels,
            Self::Norm1000 => CoordinateSpace::Norm1000,
        }
    }
}

/// Model choices shared by `run` and `doctor`.
#[derive(Clone, Debug, Args)]
pub struct ModelArgs {
    /// Planner model: one VENDOR:MODEL string (e.g. anthropic:claude-haiku-5-5,
    /// openai:gpt-5-mini, ollama:qwen3-vl:8b, fake:demo).
    #[arg(long, default_value = DEFAULT_PROVIDER)]
    pub provider: String,
    /// Decision model for risk, "is it done" and "is this for me".
    /// Default: the planner's model (structured:<provider>), `local` for fake planners.
    #[arg(long)]
    pub decider: Option<String>,
    /// Speech-to-text model, needed only for voice input.
    #[arg(long)]
    pub stt: Option<String>,
    /// Read a vendor's key from another variable: VENDOR=ENV_NAME (repeatable).
    #[arg(long = "key-env", value_name = "VENDOR=ENV")]
    pub key_env: Vec<String>,
    /// Send a vendor's requests to another endpoint: VENDOR=URL (repeatable),
    /// e.g. ollama=http://gpu-box:11434/v1.
    #[arg(long = "base-url", value_name = "VENDOR=URL")]
    pub base_url: Vec<String>,
}

#[derive(Clone, Debug, Args)]
pub struct RunArgs {
    /// The task, typed.
    #[arg(long)]
    pub text: Option<String>,
    /// Listen on the microphone.
    #[arg(long)]
    pub voice: bool,
    /// Read speech from a WAV file instead of the microphone.
    #[arg(long, value_name = "WAV")]
    pub voice_file: Option<PathBuf>,
    /// drive (default: the real pointer and keyboard), background (inside one
    /// app, pointer untouched) or guide (only points and draws).
    #[arg(long, default_value = "drive", value_parser = parse_mode, value_name = "MODE")]
    pub mode: ModeArg,
    /// Let input reach the OS. Without it every mode is a dry run.
    #[arg(long)]
    pub live: bool,
    #[command(flatten)]
    pub models: ModelArgs,
    /// How the planner writes coordinates (default: the model family's convention).
    #[arg(long, value_enum)]
    pub coords: Option<CoordsArg>,
    /// Background mode: the app to act in, by name or bundle id (default:
    /// the app in front after the countdown, never this terminal).
    #[arg(long, value_name = "NAME")]
    pub target_app: Option<String>,
    /// Replay these images instead of capturing the screen (dry runs only).
    #[arg(long, num_args = 1.., value_name = "IMAGE")]
    pub frames: Vec<PathBuf>,
    /// Screenshot backend on macOS.
    #[arg(long, value_enum, default_value_t = CaptureKind::Sck)]
    pub capture: CaptureKind,
    /// Show the on-screen overlay (macOS).
    #[arg(long)]
    pub overlay: bool,
    /// Speak `say` lines aloud (macOS). With voice input the microphone is
    /// muted while the agent speaks.
    #[arg(long)]
    pub speak: bool,
    /// auto (default): act without asking; only the hard deny rules, the
    /// never-into-this-terminal rule and the kill switch hold. ask: judge
    /// every risky command with the decider and ask y/N first.
    #[arg(long, default_value = "auto", value_parser = parse_autonomy, value_name = "auto|ask")]
    pub autonomy: Autonomy,
    /// What stops a running task: esc-twice (default: Esc twice within 1 s)
    /// or esc (one Esc).
    #[arg(long, default_value = "esc-twice", value_parser = parse_stop_key, value_name = "esc|esc-twice")]
    pub stop_key: StopKey,
    /// Planner turns per task.
    #[arg(long, default_value_t = DEFAULT_MAX_TURNS, value_parser = clap::value_parser!(u32).range(1..=200), value_name = "N")]
    pub max_turns: u32,
    /// Seconds per task.
    #[arg(long, default_value_t = DEFAULT_MAX_SECONDS, value_parser = parse_seconds, value_name = "SECONDS")]
    pub max_seconds: f64,
    /// With --autonomy auto: seconds to wait (and show) before the cmd+delete
    /// family and text that presses Return; stop or take over to skip it.
    /// 0 turns the pause off.
    #[arg(long, default_value_t = DEFAULT_AUTO_PAUSE.as_secs_f64(), value_parser = parse_pause, value_name = "SECONDS")]
    pub auto_pause: f64,
    /// Let a live run send input to the terminal that runs vsa (the agent's
    /// keystrokes would land in your shell).
    #[arg(long)]
    pub allow_terminal_focus: bool,
    /// Folder for the JSONL run log (default: a per-user folder, see vsa
    /// doctor). Logs hold what the agent typed and read.
    #[arg(long, value_name = "DIR")]
    pub log_dir: Option<PathBuf>,
    /// Write every frame the planner could see into DIR as a JPEG file
    /// (`frame-NNNNNN.jpg`, owner-only), to check what the model was shown.
    #[arg(long, value_name = "DIR")]
    pub save_frames: Option<PathBuf>,
    /// Let a live run use a scripted (`fake:`) planner or speech-to-text,
    /// for testing the input path on a real machine. The scripted lines are
    /// posted to the app in front like a model's would be.
    #[arg(long)]
    pub allow_fake_live: bool,
    /// Test hook: planner replies for a `fake:` provider, one per turn.
    #[arg(long, hide = true, value_name = "TEXT")]
    pub fake_reply: Vec<String>,
}

/// `vsa serve`. Non-interactive: no typed "yes" and no countdown; `--live`
/// is the switch.
#[derive(Clone, Debug, Args)]
pub struct ServeArgs {
    /// Port on 127.0.0.1 (the only address it listens on). 0: any free port
    /// (see server.json).
    #[arg(long, default_value_t = 47821, value_name = "PORT")]
    pub port: u16,
    /// Let input reach the OS. Without it every task is a dry run.
    #[arg(long)]
    pub live: bool,
    /// drive (default), background or guide.
    #[arg(long, default_value = "drive", value_parser = parse_serve_mode, value_name = "MODE")]
    pub mode: Mode,
    /// auto (default): act without asking. ask: commands that would ask are
    /// refused, because a server has nobody to ask.
    #[arg(long, default_value = "auto", value_parser = parse_autonomy, value_name = "auto|ask")]
    pub autonomy: Autonomy,
    /// What stops a running task: esc (default for serve) or esc-twice.
    #[arg(long, default_value = "esc", value_parser = parse_stop_key, value_name = "esc|esc-twice")]
    pub stop_key: StopKey,
    /// Planner model: one VENDOR:MODEL string.
    #[arg(long, default_value = DEFAULT_PROVIDER, value_name = "SPEC")]
    pub provider: String,
    /// Decision model (default: the planner's model, `local` for fake planners).
    #[arg(long, value_name = "SPEC")]
    pub decider: Option<String>,
    /// Read a vendor's key from another variable: VENDOR=ENV_NAME (repeatable).
    #[arg(long = "key-env", value_name = "VENDOR=ENV")]
    pub key_env: Vec<String>,
    /// Send a vendor's requests to another endpoint: VENDOR=URL (repeatable).
    #[arg(long = "base-url", value_name = "VENDOR=URL")]
    pub base_url: Vec<String>,
    /// Planner turns per task.
    #[arg(long, default_value_t = DEFAULT_MAX_TURNS, value_parser = clap::value_parser!(u32).range(1..=200), value_name = "N")]
    pub max_turns: u32,
    /// Seconds per task.
    #[arg(long, default_value_t = DEFAULT_MAX_SECONDS, value_parser = parse_seconds, value_name = "SECONDS")]
    pub max_seconds: f64,
    /// Seconds to wait before the cmd+delete family and text that presses
    /// Return (0: off).
    #[arg(long, default_value_t = DEFAULT_AUTO_PAUSE.as_secs_f64(), value_parser = parse_pause, value_name = "SECONDS")]
    pub auto_pause: f64,
    /// Background mode: the app to act in (default: the app in front when
    /// a task starts).
    #[arg(long, value_name = "NAME")]
    pub target_app: Option<String>,
    /// A process the agent must never type into or read (repeatable; the
    /// menu bar app passes its own pid). This server is always protected.
    #[arg(long = "protect-pid", value_name = "PID")]
    pub protect_pid: Vec<i32>,
    /// Read one line of JSON with API keys from stdin at start-up
    /// ({"ANTHROPIC_API_KEY":"..."}), used before the environment. Then
    /// stdin stays open: when it closes, the server stops the task,
    /// releases input and exits.
    #[arg(long)]
    pub keys_stdin: bool,
    /// Make a new API token at start.
    #[arg(long)]
    pub rotate_token: bool,
    /// Folder for api-token and server.json (default:
    /// ~/Library/Application Support/voice-screen-agent on macOS).
    #[arg(long, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
    /// Folder for the JSONL run logs (default: a per-user folder).
    #[arg(long, value_name = "DIR")]
    pub log_dir: Option<PathBuf>,
    /// Replay these images instead of capturing the screen (dry runs only).
    #[arg(long, num_args = 1.., value_name = "IMAGE")]
    pub frames: Vec<PathBuf>,
    /// Screenshot backend on macOS.
    #[arg(long, value_enum, default_value_t = CaptureKind::Sck)]
    pub capture: CaptureKind,
    /// Let a live server use a scripted (`fake:`) planner.
    #[arg(long)]
    pub allow_fake_live: bool,
    /// Test hook: planner replies for a `fake:` provider, one per turn.
    #[arg(long, hide = true, value_name = "TEXT")]
    pub fake_reply: Vec<String>,
}

fn parse_serve_mode(s: &str) -> Result<Mode, String> {
    s.trim()
        .to_ascii_lowercase()
        .parse()
        .map_err(|_| format!("unknown mode {s:?}: use drive, background or guide"))
}

/// Check that the `serve` flags make sense together. The message is for
/// people.
pub fn validate_serve(a: &ServeArgs, macos: bool) -> Result<(), String> {
    if a.live && a.mode == Mode::Guide {
        return Err("guide mode never acts (it only points and draws): leave out --live.".into());
    }
    if a.live && !a.frames.is_empty() {
        return Err(
            "--frames replays saved images; they must never drive real input. Leave out --live."
                .into(),
        );
    }
    if a.target_app.is_some() && a.mode != Mode::Background {
        return Err("--target-app only applies to --mode background.".into());
    }
    if a.mode == Mode::Background && !macos {
        return Err(format!(
            "--mode background needs macOS accessibility, which this system ({}) does not have.",
            std::env::consts::OS
        ));
    }
    if !a.fake_reply.is_empty() && !a.provider.trim().starts_with("fake:") {
        return Err("--fake-reply only works with a fake: provider.".into());
    }
    if a.live && !a.allow_fake_live && (is_fake_spec(&a.provider) || !a.fake_reply.is_empty()) {
        return Err(format!(
            "the planner {} is a test double: a live server would post its scripted commands. \
             Pick a real model, or add --allow-fake-live on purpose.",
            crate::term::shown(a.provider.trim())
        ));
    }
    for p in &a.key_env {
        parse_key_env(p)?;
    }
    for p in &a.base_url {
        parse_base_url(p)?;
    }
    Ok(())
}

#[derive(Clone, Debug, Args)]
pub struct DoctorArgs {
    #[command(flatten)]
    pub models: ModelArgs,
    /// Ask macOS for each missing permission, so this terminal is listed in
    /// System Settings (some prompts appear once).
    #[arg(long)]
    pub request: bool,
}

#[derive(Clone, Debug, Args)]
pub struct ParseArgs {
    /// Assumed frame width in pixels.
    #[arg(long, default_value_t = 1280)]
    pub width: u32,
    /// Assumed frame height in pixels.
    #[arg(long, default_value_t = 800)]
    pub height: u32,
}

#[derive(Clone, Debug, Args)]
pub struct CaptureArgs {
    /// How long to capture.
    #[arg(long, default_value_t = 5.0)]
    pub seconds: f64,
    /// Replay these images instead of capturing the screen.
    #[arg(long, num_args = 1.., value_name = "IMAGE")]
    pub frames: Vec<PathBuf>,
    /// Screenshot backend on macOS.
    #[arg(long, value_enum, default_value_t = CaptureKind::Sck)]
    pub capture: CaptureKind,
    /// Write every frame the change gate keeps into DIR as a JPEG file (what
    /// the planner would see), for debugging.
    #[arg(long, value_name = "DIR")]
    pub save: Option<PathBuf>,
}

#[derive(Clone, Debug, Args)]
pub struct ReplayArgs {
    /// Folder that holds the run logs (`--log-dir` of `vsa run`; default:
    /// the same per-user folder).
    pub log_dir: Option<PathBuf>,
}

pub use vsa_runtime::log_dir;

/// `--mode` as written. `dry-run` is a hidden, deprecated spelling of
/// "drive without --live".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeArg {
    pub mode: Mode,
    pub deprecated_dry_run: bool,
}

impl ModeArg {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            deprecated_dry_run: false,
        }
    }
}

fn parse_autonomy(s: &str) -> Result<Autonomy, String> {
    s.parse()
}

fn parse_stop_key(s: &str) -> Result<StopKey, String> {
    s.parse()
}

/// Seconds per task: more than 0, at most an hour.
fn parse_seconds(s: &str) -> Result<f64, String> {
    match s.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 && v <= 3600.0 => Ok(v),
        _ => Err(format!(
            "{s:?} is not a number of seconds between 0 and 3600"
        )),
    }
}

/// The auto pause: 0 (off) to 60 seconds.
fn parse_pause(s: &str) -> Result<f64, String> {
    match s.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && (0.0..=60.0).contains(&v) => Ok(v),
        _ => Err(format!("{s:?} is not a number of seconds between 0 and 60")),
    }
}

fn parse_mode(s: &str) -> Result<ModeArg, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "dry-run" | "dryrun" | "dry_run" => Ok(ModeArg {
            mode: Mode::Drive,
            deprecated_dry_run: true,
        }),
        other => other
            .parse()
            .map(ModeArg::new)
            .map_err(|_| format!("unknown mode {other:?}: use drive, background or guide")),
    }
}

/// The one-line notice for `--mode dry-run`.
pub const DRY_RUN_NOTICE: &str = "note: --mode dry-run is deprecated: a run is a dry run unless you \
     pass --live (this is --mode drive without --live).";

/// Where the task comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputSource {
    Text(String),
    Microphone,
    WavFile(PathBuf),
}

/// What `validate_run` needs to know about the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Env {
    /// Standard input is a terminal (not a pipe or a file).
    pub stdin_tty: bool,
    /// Standard output is a terminal (prompts are printed there).
    pub stdout_tty: bool,
    pub macos: bool,
}

impl Env {
    pub fn current() -> Self {
        Self {
            stdin_tty: crate::term::stdin_is_terminal(),
            stdout_tty: crate::term::stdout_is_terminal(),
            macos: cfg!(target_os = "macos"),
        }
    }
}

/// Check that the `run` flags make sense together and say where the task
/// comes from. The message is for people.
pub fn validate_run(a: &RunArgs, env: Env) -> Result<InputSource, String> {
    let mode = a.mode.mode;
    if a.live && a.mode.deprecated_dry_run {
        return Err(
            "--mode dry-run with --live contradicts itself: use --mode drive --live, \
             or leave out --live for a dry run."
                .to_owned(),
        );
    }
    if a.live && mode == Mode::Guide {
        return Err("guide mode never acts (it only points and draws): leave out --live.".into());
    }
    if a.live && !a.frames.is_empty() {
        return Err(
            "--frames replays saved images; they must never drive real input. \
             Leave out --live (a dry run), or leave out --frames to use the screen."
                .to_owned(),
        );
    }
    if a.overlay && a.capture == CaptureKind::Cli {
        return Err(
            "--overlay needs --capture sck: the screencapture fallback cannot keep \
             the overlay out of the screenshots, so the model would see it."
                .to_owned(),
        );
    }
    if a.target_app.is_some() && mode != Mode::Background {
        return Err("--target-app only applies to --mode background.".to_owned());
    }
    if mode == Mode::Background && !env.macos {
        return Err(format!(
            "--mode background works inside one app through macOS accessibility, which this \
             system ({}) does not have, not even for a dry run. Use --mode drive (a dry run) \
             with --frames to preview plans here.",
            std::env::consts::OS
        ));
    }
    if !a.fake_reply.is_empty() && !a.models.provider.trim().starts_with("fake:") {
        return Err("--fake-reply only works with a fake: provider.".to_owned());
    }
    if a.live && !a.allow_fake_live {
        let scripted = if is_fake_spec(&a.models.provider) {
            Some(format!("the planner {}", a.models.provider.trim()))
        } else if !a.fake_reply.is_empty() {
            Some("--fake-reply".to_owned())
        } else {
            a.models
                .stt
                .as_deref()
                .filter(|s| is_fake_spec(s))
                .map(|s| format!("the speech-to-text {}", s.trim()))
        };
        if let Some(what) = scripted {
            return Err(format!(
                "{} is a test double: a live run would post its scripted commands to the app \
                 in front. Pick a real model, or add --allow-fake-live if you are testing the \
                 input path on purpose.",
                crate::term::shown(&what)
            ));
        }
    }
    let text = a.text.as_deref().map(str::trim);
    let source = match (text, a.voice, &a.voice_file) {
        (Some(""), _, _) => return Err("--text is empty: say what to do.".to_owned()),
        (Some(t), false, None) => InputSource::Text(t.to_owned()),
        (None, true, None) => InputSource::Microphone,
        (None, false, Some(p)) => InputSource::WavFile(p.clone()),
        (None, false, None) => {
            return Err("nothing to do: pass --text \"...\", --voice or --voice-file x.wav".into());
        }
        _ => return Err("pick one input: --text, --voice or --voice-file".to_owned()),
    };
    if !matches!(source, InputSource::Text(_)) && a.models.stt.is_none() {
        return Err(
            "voice input needs a speech-to-text model: add --stt SPEC, e.g. \
             --stt openai:gpt-4o-mini-transcribe or --stt \"command:whisper-cli -m model.bin -nt -f\""
                .to_owned(),
        );
    }
    if a.live && !env.stdin_tty {
        return Err(
            "--live needs an interactive terminal on stdin: you confirm the start and \
             risky actions by typing, and piped input cannot answer for you."
                .to_owned(),
        );
    }
    if a.live && !env.stdout_tty {
        return Err(
            "--live needs the terminal on stdout too: the start-up question and every \
             confirmation are printed there, and nobody would see them in a file or a pipe."
                .to_owned(),
        );
    }
    Ok(source)
}

/// One `VENDOR=VALUE` pair (`--key-env`, `--base-url`), vendor lowercased.
fn pair<'a>(flag: &str, text: &'a str) -> Result<(String, &'a str), String> {
    let (vendor, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{flag} expects VENDOR=VALUE, got {text:?}"))?;
    let vendor = vendor.trim().to_ascii_lowercase();
    if vendor.is_empty() {
        return Err(format!("{flag} expects VENDOR=VALUE, got {text:?}"));
    }
    Ok((vendor, value.trim()))
}

/// One `--key-env VENDOR=ENV` pair.
pub fn parse_key_env(text: &str) -> Result<(String, String), String> {
    let (vendor, env) = pair("--key-env", text)?;
    let valid_env = !env.is_empty()
        && env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !env.starts_with(|c: char| c.is_ascii_digit());
    if !valid_env {
        return Err(format!(
            "--key-env expects VENDOR=ENV_NAME (an environment variable name), got {text:?}"
        ));
    }
    Ok((vendor, env.to_owned()))
}

/// One `--base-url VENDOR=URL` pair: an http or https URL without spaces.
pub fn parse_base_url(text: &str) -> Result<(String, String), String> {
    let (vendor, url) = pair("--base-url", text)?;
    let lower = url.to_ascii_lowercase();
    let scheme_ok = lower.starts_with("http://") || lower.starts_with("https://");
    let host_ok = url
        .split_once("://")
        .is_some_and(|(_, rest)| !rest.is_empty());
    if !scheme_ok || !host_ok || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "--base-url expects VENDOR=http(s)://host[:port][/path], got {text:?}"
        ));
    }
    Ok((vendor, url.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use vsa_runtime::default_log_dir;

    const TTY_MAC: Env = Env {
        stdin_tty: true,
        stdout_tty: true,
        macos: true,
    };

    fn run_args(extra: &[&str]) -> Result<RunArgs, clap::Error> {
        let mut argv = vec!["vsa", "run"];
        argv.extend_from_slice(extra);
        Cli::try_parse_from(argv).map(|c| match c.command {
            Cmd::Run(a) => a,
            other => panic!("not run: {other:?}"),
        })
    }

    fn check_in(env: Env, extra: &[&str]) -> Result<InputSource, String> {
        validate_run(&run_args(extra).expect("parses"), env)
    }

    fn check(extra: &[&str]) -> Result<InputSource, String> {
        check_in(TTY_MAC, extra)
    }

    fn serve_args(extra: &[&str]) -> Result<ServeArgs, clap::Error> {
        let mut argv = vec!["vsa", "serve"];
        argv.extend_from_slice(extra);
        Cli::try_parse_from(argv).map(|c| match c.command {
            Cmd::Serve(a) => a,
            other => panic!("not serve: {other:?}"),
        })
    }

    #[test]
    fn serve_defaults_are_a_drive_dry_run_on_47821_stopped_by_one_esc() {
        let a = serve_args(&[]).expect("parses");
        assert_eq!(a.port, 47821);
        assert!(!a.live && !a.keys_stdin && !a.rotate_token);
        assert_eq!(a.mode, Mode::Drive);
        assert_eq!(a.autonomy, Autonomy::Auto);
        assert_eq!(a.stop_key, StopKey::Esc);
        assert_eq!(a.provider, DEFAULT_PROVIDER);
        assert_eq!((a.max_turns, a.max_seconds, a.auto_pause), (30, 300.0, 3.0));
        assert!(validate_serve(&a, true).is_ok());
        let a = serve_args(&[
            "--port",
            "5000",
            "--live",
            "--mode",
            "background",
            "--autonomy",
            "ask",
            "--stop-key",
            "esc-twice",
            "--protect-pid",
            "10",
            "--protect-pid",
            "11",
            "--keys-stdin",
            "--rotate-token",
            "--state-dir",
            "/s",
            "--key-env",
            "anthropic=MY_KEY",
            "--target-app",
            "Notes",
        ])
        .expect("parses");
        assert_eq!(a.port, 5000);
        assert_eq!(a.protect_pid, [10, 11]);
        assert_eq!(a.stop_key, StopKey::EscTwice);
        assert!(validate_serve(&a, true).is_ok());
        assert!(validate_serve(&a, false).is_err(), "background needs macOS");
    }

    #[test]
    fn serve_refuses_contradictions() {
        for (argv, needle) in [
            (&["--live", "--mode", "guide"][..], "guide mode never acts"),
            (&["--live", "--frames", "a.png"], "--frames"),
            (&["--target-app", "Notes"], "--target-app"),
            (&["--live", "--provider", "fake:demo"], "test double"),
            (&["--fake-reply", "done"], "--fake-reply"),
            (&["--key-env", "anthropic=1BAD"], "--key-env"),
        ] {
            let a = serve_args(argv).expect("parses");
            let e = validate_serve(&a, true).expect_err("refused");
            assert!(e.contains(needle), "{argv:?}: {e}");
        }
        let ok = serve_args(&["--live", "--provider", "fake:demo", "--allow-fake-live"])
            .expect("parses");
        assert!(validate_serve(&ok, true).is_ok());
        assert!(serve_args(&["--mode", "dry-run"]).is_err());
        assert!(serve_args(&["--port", "70000"]).is_err());
    }

    #[test]
    fn defaults_are_a_drive_dry_run_with_the_default_planner() {
        let a = run_args(&["--text", "hi"]).expect("parses");
        assert_eq!(a.mode, ModeArg::new(Mode::Drive));
        assert!(!a.live);
        assert_eq!(a.models.provider, DEFAULT_PROVIDER);
        assert_eq!(a.models.decider, None);
        assert_eq!(a.models.stt, None);
        assert_eq!(a.coords, None);
        assert_eq!(a.capture, CaptureKind::Sck);
        assert_eq!(a.log_dir, None);
        assert!(!a.allow_terminal_focus);
        assert_eq!(a.autonomy, Autonomy::Auto);
        assert_eq!(a.stop_key, StopKey::EscTwice);
        assert_eq!((a.max_turns, a.max_seconds), (30, 300.0));
        assert_eq!(a.auto_pause, 3.0);
    }

    #[test]
    fn autonomy_stop_key_and_limits() {
        let a = run_args(&[
            "--text",
            "x",
            "--autonomy",
            "ask",
            "--stop-key",
            "esc",
            "--max-turns",
            "50",
            "--max-seconds",
            "600",
            "--auto-pause",
            "0",
        ])
        .expect("parses");
        assert_eq!(a.autonomy, Autonomy::Ask);
        assert_eq!(a.stop_key, StopKey::Esc);
        assert_eq!((a.max_turns, a.max_seconds, a.auto_pause), (50, 600.0, 0.0));
        for bad in [
            &["--autonomy", "yolo"][..],
            &["--stop-key", "space"],
            &["--max-turns", "0"],
            &["--max-seconds", "-1"],
            &["--max-seconds", "nan"],
            &["--auto-pause", "61"],
            &["--no-confirm"],
        ] {
            let mut argv = vec!["--text", "x"];
            argv.extend_from_slice(bad);
            assert!(run_args(&argv).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn frames_take_several_values() {
        let a = run_args(&["--text", "x", "--frames", "a.png", "b.png"]).expect("parses");
        assert_eq!(
            a.frames,
            vec![PathBuf::from("a.png"), PathBuf::from("b.png")]
        );
    }

    #[test]
    fn modes_and_the_hidden_dry_run_alias() {
        for (arg, mode, deprecated) in [
            ("drive", Mode::Drive, false),
            ("Background", Mode::Background, false),
            ("guide", Mode::Guide, false),
            ("dry-run", Mode::Drive, true),
            ("DryRun", Mode::Drive, true),
        ] {
            let a = run_args(&["--text", "x", "--mode", arg]).expect("parses");
            assert_eq!(a.mode.mode, mode, "{arg}");
            assert_eq!(a.mode.deprecated_dry_run, deprecated, "{arg}");
        }
        assert!(run_args(&["--text", "x", "--mode", "turbo"]).is_err());
        assert!(DRY_RUN_NOTICE.contains("--live"));
    }

    #[test]
    fn coords_and_repeatable_model_pairs() {
        let a = run_args(&[
            "--text",
            "x",
            "--coords",
            "norm1000",
            "--base-url",
            "ollama=http://box:11434/v1",
            "--base-url",
            "openai=https://proxy/v1",
            "--key-env",
            "openai=OTHER",
        ])
        .expect("parses");
        assert_eq!(
            a.coords.map(CoordsArg::space),
            Some(CoordinateSpace::Norm1000)
        );
        assert_eq!(a.models.base_url.len(), 2);
        assert_eq!(a.models.key_env, vec!["openai=OTHER".to_owned()]);
        assert_eq!(CoordsArg::Pixels.space(), CoordinateSpace::Pixels);
    }

    #[test]
    fn flag_rules() {
        let table: &[(&[&str], Result<(), &str>)] = &[
            (&["--text", "x"], Ok(())),
            (&["--text", "x", "--mode", "guide"], Ok(())),
            (&["--text", "x", "--live"], Ok(())),
            (&["--text", "x", "--mode", "background"], Ok(())),
            (&["--text", "x", "--mode", "background", "--live"], Ok(())),
            (
                &["--text", "x", "--mode", "guide", "--live"],
                Err("never acts"),
            ),
            (
                &["--text", "x", "--mode", "dry-run", "--live"],
                Err("contradicts"),
            ),
            (
                &["--text", "x", "--live", "--frames", "a.png"],
                Err("must never drive real input"),
            ),
            (&["--text", "x", "--frames", "a.png"], Ok(())),
            (
                &["--text", "x", "--overlay", "--capture", "cli"],
                Err("--capture sck"),
            ),
            (&["--text", "x", "--overlay"], Ok(())),
            (
                &["--text", "x", "--target-app", "Notes"],
                Err("--target-app"),
            ),
            (
                &[
                    "--text",
                    "x",
                    "--mode",
                    "background",
                    "--target-app",
                    "Notes",
                ],
                Ok(()),
            ),
            (
                &["--text", "x", "--fake-reply", "done \"x\""],
                Err("fake: provider"),
            ),
            (
                &[
                    "--text",
                    "x",
                    "--provider",
                    "fake:t",
                    "--fake-reply",
                    "done \"x\"",
                ],
                Ok(()),
            ),
            (
                &["--text", "x", "--live", "--provider", "fake:demo"],
                Err("--allow-fake-live"),
            ),
            (
                &[
                    "--text",
                    "x",
                    "--live",
                    "--provider",
                    "fake:t",
                    "--fake-reply",
                    "click 1 1",
                ],
                Err("the planner fake:t is a test double"),
            ),
            (
                &[
                    "--voice",
                    "--live",
                    "--stt",
                    "fake:open notes",
                    "--provider",
                    "anthropic:m",
                ],
                Err("the speech-to-text fake:open notes is a test double"),
            ),
            (
                &[
                    "--text",
                    "x",
                    "--live",
                    "--provider",
                    "fake:demo",
                    "--allow-fake-live",
                ],
                Ok(()),
            ),
            (&["--text", "x", "--provider", "fake:demo"], Ok(())),
        ];
        for (argv, want) in table {
            let got = check(argv);
            match (want, &got) {
                (Ok(()), Ok(_)) => {}
                (Err(needle), Err(msg)) => assert!(msg.contains(needle), "{argv:?}: {msg}"),
                _ => panic!("{argv:?}: got {got:?}, want {want:?}"),
            }
        }
    }

    #[test]
    fn live_needs_a_terminal_and_dry_runs_do_not() {
        let piped = Env {
            stdin_tty: false,
            ..TTY_MAC
        };
        let err = check_in(piped, &["--text", "x", "--live"]).unwrap_err();
        assert!(err.contains("interactive terminal"), "{err}");
        assert!(check_in(piped, &["--text", "x"]).is_ok());
        // Frames with --live is refused for what it is, tty or not.
        let err = check_in(piped, &["--text", "x", "--live", "--frames", "a.png"]).unwrap_err();
        assert!(err.contains("--frames"), "{err}");
    }

    #[test]
    fn live_needs_stdout_on_the_terminal_for_its_prompts() {
        let redirected = Env {
            stdout_tty: false,
            ..TTY_MAC
        };
        let err = check_in(redirected, &["--text", "x", "--live"]).unwrap_err();
        assert!(err.contains("stdout"), "{err}");
        assert!(check_in(redirected, &["--text", "x"]).is_ok());
    }

    #[test]
    fn the_default_log_folder_is_per_user_and_never_the_current_folder() {
        let home = Path::new("/Users/me");
        assert_eq!(
            default_log_dir(true, Some(home), None),
            PathBuf::from("/Users/me/Library/Logs/vsa")
        );
        // XDG_STATE_HOME is for other systems only.
        assert_eq!(
            default_log_dir(true, Some(home), Some(Path::new("/x/state"))),
            PathBuf::from("/Users/me/Library/Logs/vsa")
        );
        let home = Path::new("/home/me");
        assert_eq!(
            default_log_dir(false, Some(home), Some(Path::new("/x/state"))),
            PathBuf::from("/x/state/vsa")
        );
        assert_eq!(
            default_log_dir(false, Some(home), None),
            PathBuf::from("/home/me/.local/state/vsa")
        );
        // A relative XDG_STATE_HOME is invalid and ignored.
        assert_eq!(
            default_log_dir(false, Some(home), Some(Path::new("rel"))),
            PathBuf::from("/home/me/.local/state/vsa")
        );
        assert_eq!(default_log_dir(false, None, None), PathBuf::from("runs"));
        assert_eq!(default_log_dir(true, None, None), PathBuf::from("runs"));
        assert_eq!(
            log_dir(Some(Path::new("mine"))),
            PathBuf::from("mine"),
            "--log-dir wins"
        );
    }

    #[test]
    fn capture_can_save_frames_and_replay_has_an_optional_folder() {
        let c = Cli::try_parse_from(["vsa", "capture", "--save", "out", "--seconds", "2"])
            .expect("parses");
        let Cmd::Capture(c) = c.command else {
            panic!("capture");
        };
        assert_eq!(c.save, Some(PathBuf::from("out")));
        let r = Cli::try_parse_from(["vsa", "replay"]).expect("parses");
        let Cmd::Replay(r) = r.command else {
            panic!("replay");
        };
        assert_eq!(r.log_dir, None);
    }

    #[test]
    fn background_off_macos_is_a_clear_error_even_dry() {
        let linux = Env {
            macos: false,
            ..TTY_MAC
        };
        let err = check_in(
            linux,
            &[
                "--text",
                "x",
                "--mode",
                "background",
                "--frames",
                "a.png",
                "--target-app",
                "Notes",
            ],
        )
        .unwrap_err();
        assert!(
            err.contains("accessibility") && err.contains("--frames"),
            "{err}"
        );
        assert!(check_in(linux, &["--text", "x", "--frames", "a.png"]).is_ok());
    }

    #[test]
    fn input_source_rules() {
        assert_eq!(
            check(&["--text", "  open Safari "]),
            Ok(InputSource::Text("open Safari".into()))
        );
        assert!(check(&[]).unwrap_err().contains("nothing to do"));
        assert!(check(&["--text", "  "]).unwrap_err().contains("empty"));
        assert!(
            check(&["--text", "x", "--voice"])
                .unwrap_err()
                .contains("pick one")
        );
        assert!(check(&["--voice"]).unwrap_err().contains("--stt"));
        assert_eq!(
            check(&["--voice", "--stt", "fake:hi"]),
            Ok(InputSource::Microphone)
        );
        assert_eq!(
            check(&["--voice-file", "a.wav", "--stt", "fake:hi"]),
            Ok(InputSource::WavFile("a.wav".into()))
        );
    }

    #[test]
    fn key_env_pairs() {
        assert_eq!(
            parse_key_env("Anthropic=MY_KEY"),
            Ok(("anthropic".into(), "MY_KEY".into()))
        );
        assert_eq!(
            parse_key_env(" openai = OPENAI_2 "),
            Ok(("openai".into(), "OPENAI_2".into()))
        );
        for bad in [
            "anthropic",
            "=X",
            "anthropic=",
            "a=has space",
            "a=1ABC",
            "a=sk-123",
        ] {
            assert!(parse_key_env(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn base_url_pairs() {
        assert_eq!(
            parse_base_url("Ollama=http://gpu-box:11434/v1"),
            Ok(("ollama".into(), "http://gpu-box:11434/v1".into()))
        );
        assert!(parse_base_url("openai-compatible=https://x.example/v1").is_ok());
        for bad in [
            "ollama",
            "=http://x",
            "ollama=",
            "ollama=gpu-box:11434",
            "ollama=ftp://x",
            "ollama=http://",
            "ollama=http://a b",
        ] {
            assert!(parse_base_url(bad).is_err(), "{bad}");
        }
    }
}
