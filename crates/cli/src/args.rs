//! The command line: argument structs and the rules that tie flags together.
//!
//! Everything here is pure so the rules are unit-tested; the subcommands
//! only read the validated values.

use std::fmt;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use vsa_models::{DEFAULT_DECIDER, DEFAULT_PROVIDER};
use vsa_types::Mode;

#[derive(Debug, Parser)]
#[command(
    name = "vsa",
    version,
    about = "A voice and screen agent for macOS. Dry-run by default: nothing is posted."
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
    /// Print the timing table of the newest run log in a folder.
    Replay(ReplayArgs),
}

/// How screenshots are taken on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum CaptureKind {
    /// ScreenCaptureKit one-shot screenshots.
    #[default]
    Sck,
    /// `/usr/sbin/screencapture` (slower fallback).
    Cli,
}

/// Model choices shared by `run` and `doctor`.
#[derive(Clone, Debug, Args)]
pub struct ModelArgs {
    /// Planner model spec (vendor:model).
    #[arg(long, default_value = DEFAULT_PROVIDER)]
    pub provider: String,
    /// Decision model spec for risk, "is it done" and "is this for me".
    #[arg(long, default_value = DEFAULT_DECIDER)]
    pub decider: String,
    /// Speech-to-text spec, needed only for voice input.
    #[arg(long)]
    pub stt: Option<String>,
    /// Read a vendor's key from another variable: VENDOR=ENV_NAME (repeatable).
    #[arg(long = "key-env", value_name = "VENDOR=ENV")]
    pub key_env: Vec<String>,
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
    /// dry-run (default), background, drive or guide.
    #[arg(long, default_value = "dry-run", value_parser = parse_mode)]
    pub mode: ModeArg,
    /// Allow an acting mode (drive, background) to post real input.
    #[arg(long)]
    pub live: bool,
    #[command(flatten)]
    pub models: ModelArgs,
    /// Background mode: the app to act in (default: the frontmost app).
    #[arg(long, value_name = "NAME")]
    pub target_app: Option<String>,
    /// Replay these images instead of capturing the screen.
    #[arg(long, num_args = 1.., value_name = "IMAGE")]
    pub frames: Vec<PathBuf>,
    /// Screenshot backend on macOS.
    #[arg(long, value_enum, default_value_t = CaptureKind::Sck)]
    pub capture: CaptureKind,
    /// Show the on-screen overlay (macOS).
    #[arg(long)]
    pub overlay: bool,
    /// Speak `say` lines aloud (macOS).
    #[arg(long)]
    pub speak: bool,
    /// Do not ask before risky actions (deny rules still hold).
    #[arg(long)]
    pub no_confirm: bool,
    /// Folder for the JSONL run log.
    #[arg(long, default_value = "runs", value_name = "DIR")]
    pub log_dir: PathBuf,
}

#[derive(Clone, Debug, Args)]
pub struct DoctorArgs {
    #[command(flatten)]
    pub models: ModelArgs,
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
}

#[derive(Clone, Debug, Args)]
pub struct ReplayArgs {
    /// Folder that holds the run logs (`--log-dir` of `vsa run`).
    #[arg(default_value = "runs")]
    pub log_dir: PathBuf,
}

/// `--mode` as written. Whether input is posted is `--live`, not the mode;
/// `dry-run` is a deprecated alias for "drive, not live" kept until the
/// command line is reworked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeArg {
    DryRun,
    Mode(Mode),
}

impl ModeArg {
    /// The mode the agent runs in (`dry-run` previews Drive).
    pub fn mode(self) -> Mode {
        match self {
            Self::DryRun => Mode::Drive,
            Self::Mode(m) => m,
        }
    }

    /// A mode that would post input when live (drive, background).
    pub fn can_act(self) -> bool {
        matches!(self, Self::Mode(Mode::Drive | Mode::Background))
    }
}

impl fmt::Display for ModeArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DryRun => f.write_str("dry-run"),
            Self::Mode(m) => m.fmt(f),
        }
    }
}

fn parse_mode(s: &str) -> Result<ModeArg, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "dry-run" | "dryrun" | "dry_run" => Ok(ModeArg::DryRun),
        other => other.parse().map(ModeArg::Mode).map_err(|_| {
            format!("unknown mode {other:?}: use dry-run, background, drive or guide")
        }),
    }
}

/// Where the task comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputSource {
    Text(String),
    Microphone,
    WavFile(PathBuf),
}

/// Check that the `run` flags make sense together and say where the task
/// comes from. The message is for people.
pub fn validate_run(a: &RunArgs) -> Result<InputSource, String> {
    let acting = a.mode.can_act();
    if acting && !a.live {
        let what = match a.mode.mode() {
            Mode::Drive => "moves your real pointer and types on your keyboard",
            _ => "posts real input to the target app",
        };
        return Err(format!(
            "--mode {} {what}. Add --live to mean it (the default, dry-run, posts nothing).",
            a.mode
        ));
    }
    if a.live && !acting {
        return Err(format!(
            "--live only applies to --mode drive or background; --mode {} never posts input.",
            a.mode
        ));
    }
    if a.target_app.is_some() && a.mode != ModeArg::Mode(Mode::Background) {
        return Err("--target-app only applies to --mode background.".to_owned());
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
    Ok(source)
}

/// One `--key-env VENDOR=ENV` pair, vendor lowercased.
pub fn parse_key_env(pair: &str) -> Result<(String, String), String> {
    let (vendor, env) = pair
        .split_once('=')
        .ok_or_else(|| format!("--key-env expects VENDOR=ENV_NAME, got {pair:?}"))?;
    let vendor = vendor.trim().to_ascii_lowercase();
    let env = env.trim();
    let valid_env = !env.is_empty()
        && env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !env.starts_with(|c: char| c.is_ascii_digit());
    if vendor.is_empty() || !valid_env {
        return Err(format!(
            "--key-env expects VENDOR=ENV_NAME (an environment variable name), got {pair:?}"
        ));
    }
    Ok((vendor, env.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_args(extra: &[&str]) -> Result<RunArgs, clap::Error> {
        let mut argv = vec!["vsa", "run"];
        argv.extend_from_slice(extra);
        Cli::try_parse_from(argv).map(|c| match c.command {
            Cmd::Run(a) => a,
            other => panic!("not run: {other:?}"),
        })
    }

    fn check(extra: &[&str]) -> Result<InputSource, String> {
        validate_run(&run_args(extra).expect("parses"))
    }

    #[test]
    fn defaults_are_dry_run_and_the_default_models() {
        let a = run_args(&["--text", "hi"]).expect("parses");
        assert_eq!(a.mode, ModeArg::DryRun);
        assert_eq!(a.mode.mode(), Mode::Drive);
        assert!(!a.live);
        assert_eq!(a.models.provider, DEFAULT_PROVIDER);
        assert_eq!(a.models.decider, DEFAULT_DECIDER);
        assert_eq!(a.models.stt, None);
        assert_eq!(a.capture, CaptureKind::Sck);
        assert_eq!(a.log_dir, PathBuf::from("runs"));
    }

    #[test]
    fn frames_take_several_values() {
        let a = run_args(&[
            "--text",
            "x",
            "--frames",
            "a.png",
            "b.png",
            "--log-dir",
            "d",
        ])
        .expect("parses");
        assert_eq!(
            a.frames,
            vec![PathBuf::from("a.png"), PathBuf::from("b.png")]
        );
        assert_eq!(a.log_dir, PathBuf::from("d"));
    }

    #[test]
    fn unknown_mode_is_a_parse_error() {
        assert!(run_args(&["--text", "x", "--mode", "turbo"]).is_err());
    }

    #[test]
    fn dry_run_is_an_alias_for_drive_not_live() {
        for (arg, want) in [
            ("dry-run", ModeArg::DryRun),
            ("DryRun", ModeArg::DryRun),
            ("drive", ModeArg::Mode(Mode::Drive)),
            ("background", ModeArg::Mode(Mode::Background)),
            ("guide", ModeArg::Mode(Mode::Guide)),
        ] {
            let a = run_args(&["--text", "x", "--mode", arg]).expect("parses");
            assert_eq!(a.mode, want, "{arg}");
        }
        assert_eq!(ModeArg::DryRun.mode(), Mode::Drive);
        assert!(!ModeArg::DryRun.can_act());
        assert_eq!(ModeArg::DryRun.to_string(), "dry-run");
        assert_eq!(ModeArg::Mode(Mode::Guide).to_string(), "guide");
    }

    #[test]
    fn mode_and_live_rules() {
        let table: &[(&[&str], Result<(), &str>)] = &[
            (&["--text", "x"], Ok(())),
            (&["--text", "x", "--mode", "guide"], Ok(())),
            (&["--text", "x", "--mode", "drive", "--live"], Ok(())),
            (&["--text", "x", "--mode", "background", "--live"], Ok(())),
            (&["--text", "x", "--mode", "drive"], Err("real pointer")),
            (&["--text", "x", "--mode", "background"], Err("Add --live")),
            (&["--text", "x", "--live"], Err("only applies")),
            (
                &["--text", "x", "--mode", "guide", "--live"],
                Err("only applies"),
            ),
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
                    "--live",
                    "--target-app",
                    "Notes",
                ],
                Ok(()),
            ),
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
        assert!(
            check(&["--voice", "--voice-file", "a.wav"])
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
}
