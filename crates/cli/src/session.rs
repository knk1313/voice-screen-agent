//! One `vsa run` session on top of `vsa_runtime::Runtime`:
//! [`Session::build`] turns the flags into runtime options and starts it,
//! then does what only the command line does (the start-up "yes", the
//! countdown and the check that this terminal is not in front, the y/N
//! confirmer, signals); [`Session::run`] runs the task (typed or spoken)
//! and tears everything down in order.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use vsa_macos::AppInfo;
use vsa_overlay::OverlayHandle;
use vsa_runtime::{InvalidatorSlot, Notice, RunStatus, Runtime, RuntimeError, RuntimeOptions};
use vsa_types::{AudioSource, Autonomy, Confirmer, Mode, Presenter, SessionClock, StopFlag};
use vsa_voice::{MuteGate, WavFileSource};

use crate::args::{self, DRY_RUN_NOTICE, InputSource, RunArgs, parse_base_url, parse_key_env};
use crate::capture_cmd::{FrameSaving, Saver};
use crate::confirm::{Return, START_TIMEOUT, TtyConfirmer, is_yes};
use crate::focus::{self, HostTerminal};
use crate::killswitch;
use crate::presenters::{Presenters, SpokenWithMute, TerminalPresenter};
use crate::run::{self, exit_code, live_warning, mode_line};
use crate::term::{Printer, StdinLines, shown};

/// Seconds a live run waits after the "yes", so the user can bring the
/// app to work in to the front (drive, and background without
/// `--target-app`).
const START_DELAY: Duration = Duration::from_secs(3);

/// A built session, ready to run.
pub struct Session {
    source: InputSource,
    printer: Printer,
    rt: Runtime,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    mute: MuteGate,
    /// `--save-frames`: the saver and its folder.
    frames: Option<(FrameSaving, PathBuf)>,
}

/// The message for a runtime that could not start.
pub fn start_error(e: &RuntimeError, provider: &str) -> String {
    match e {
        RuntimeError::MissingKey { env } => format!(
            "a model needs {env}, which is not set (planner {}). Set it (export {env}=...), \
             pick another model with --provider, or try the offline demo: --provider fake:demo",
            shown(provider)
        ),
        RuntimeError::Permission { what, fix } => format!(
            "a live run needs these permissions for the app that runs this terminal: {what}. \
             {fix} Then run vsa again (reopen the terminal if macOS asks you to)."
        ),
        other => other.to_string(),
    }
}

/// The live-run start: warning, the typed "yes", the countdown, and the
/// checks that the agent's input will not land in this terminal.
struct Start<'a> {
    args: &'a RunArgs,
    printer: &'a Printer,
    stop: StopFlag,
    lines: &'a StdinLines,
}

impl Start<'_> {
    /// Ask for the "yes"; record the app it was typed in.
    async fn yes(
        &self,
        mode: Mode,
        target: Option<&AppInfo>,
        host: &mut HostTerminal,
    ) -> Result<(), String> {
        let app = target.map(|t| t.name.as_str());
        if let Some(w) = live_warning(mode, app, self.args.autonomy, self.args.stop_key) {
            self.printer.line(&w);
        }
        if vsa_macos::secure_input_active() {
            self.printer.line(
                "Secure Input is on right now: the agent will not post input until it is off.",
            );
        }
        let answer = tokio::select! {
            biased;
            () = self.stop.stopped() => None,
            a = self.lines.ask(self.printer, "Type yes to start: ", START_TIMEOUT) => a,
        };
        if self.stop.is_stopped() {
            return Err("stopped before the start".to_owned());
        }
        if !answer.as_deref().is_some_and(is_yes) {
            return Err("not started (the answer was not yes)".to_owned());
        }
        host.answered(vsa_macos::frontmost_app().as_ref(), focus::over_ssh());
        Ok(())
    }

    async fn countdown(&self) -> Result<(), String> {
        self.printer.line(&format!(
            "starting in {} s: bring the app to work in to the front",
            START_DELAY.as_secs()
        ));
        tokio::select! {
            () = tokio::time::sleep(START_DELAY) => Ok(()),
            () = self.stop.stopped() => Err("stopped before the start".to_owned()),
        }
    }

    /// Live drive: after the countdown the terminal must not be in front.
    async fn drive(&self, host: &mut HostTerminal) -> Result<(), String> {
        self.yes(Mode::Drive, None, host).await?;
        self.countdown().await?;
        let front = vsa_macos::frontmost_app();
        if let Some(warning) =
            focus::start_check(host.focus(front.as_ref()), self.args.allow_terminal_focus)?
        {
            self.printer.line(&warning);
        }
        Ok(())
    }

    /// Live background: the named target, or the app in front after the
    /// countdown; never this terminal.
    async fn background(&self, host: &mut HostTerminal) -> Result<AppInfo, String> {
        let skip = host.own_pids(false);
        let named = match self.args.target_app.as_deref() {
            Some(n) => Some(vsa_runtime::wiring::target_app(Some(n), &skip)?),
            None => None,
        };
        self.yes(Mode::Background, named.as_ref(), host).await?;
        let target = match named {
            Some(t) => t,
            None => {
                self.countdown().await?;
                vsa_runtime::wiring::target_app(None, &skip)?
            }
        };
        focus::check_target(&target, host, self.args.allow_terminal_focus)?;
        Ok(target)
    }
}

/// The runtime options a `vsa run` asks for.
pub fn options(
    a: &RunArgs,
    source: &InputSource,
    notice: Notice,
    slot: InvalidatorSlot,
) -> Result<RuntimeOptions, String> {
    let key_envs = a
        .models
        .key_env
        .iter()
        .map(|p| parse_key_env(p))
        .collect::<Result<Vec<_>, _>>()?;
    let base_urls = a
        .models
        .base_url
        .iter()
        .map(|p| parse_base_url(p))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RuntimeOptions {
        provider: a.models.provider.clone(),
        decider: a.models.decider.clone(),
        stt: match source {
            InputSource::Text(_) => None,
            _ => a.models.stt.clone(),
        },
        mode: a.mode.mode,
        live: a.live,
        autonomy: a.autonomy,
        stop_key: a.stop_key,
        target_app: a.target_app.clone().filter(|_| !a.live),
        max_turns: a.max_turns,
        max_seconds: a.max_seconds,
        auto_pause: Duration::from_secs_f64(a.auto_pause),
        key_lookup: None,
        key_envs,
        base_urls,
        log_dir: Some(args::log_dir(a.log_dir.as_deref())),
        confirmer: None,
        host_app_pid: None,
        coords: a.coords.map(crate::args::CoordsArg::space),
        frames: a.frames.clone(),
        capture: a.capture.runtime(),
        fake_replies: a.fake_reply.clone(),
        allow_fake_live: a.allow_fake_live,
        microphone: *source == InputSource::Microphone,
        notice: Some(notice),
        invalidator: Some(slot),
    })
}

impl Session {
    /// Build everything a run needs. `Err` is a message for people.
    pub async fn build(
        args: RunArgs,
        source: InputSource,
        overlay: Option<OverlayHandle>,
        slot: InvalidatorSlot,
    ) -> Result<Self, String> {
        let mode = args.mode.mode;
        let acts = args.live && mode != Mode::Guide;
        let printer = Printer::new(SessionClock::new());
        printer.line(&format!(
            "vsa {} | {}",
            env!("CARGO_PKG_VERSION"),
            mode_line(mode, args.live, args.autonomy)
        ));
        if args.mode.deprecated_dry_run {
            printer.line(DRY_RUN_NOTICE);
        }
        let mute = MuteGate::new();
        let mut tasks = Vec::new();
        let presenter = presenters(&args, &source, overlay.clone(), &printer, &mute, &mut tasks);
        let notice: Notice = Arc::new(move |line: &str| printer.line(line));
        let opts = options(&args, &source, notice, slot)?;
        let rt =
            Runtime::start(opts, presenter).map_err(|e| start_error(&e, &args.models.provider))?;
        let stop = rt.stop_handle();
        killswitch::install_panic_hook(stop.clone(), rt.input());
        tasks.push(killswitch::watch_signals(
            stop.clone(),
            rt.input(),
            printer,
            overlay,
        ));

        // The terminal that runs vsa: never typed into, never read.
        let mut host = HostTerminal::detect();
        let lines = acts.then(|| Arc::new(StdinLines::spawn()));
        if let Some(lines) = &lines {
            let start = Start {
                args: &args,
                printer: &printer,
                stop: stop.flag(),
                lines,
            };
            match mode {
                Mode::Background => {
                    let target = start.background(&mut host).await?;
                    printer.line(&format!(
                        "target app: {} (pid {})",
                        shown(&target.name),
                        target.pid
                    ));
                    rt.set_target(Some(target));
                }
                _ => start.drive(&mut host).await?,
            }
        }
        rt.set_protected_pids(host.own_pids(args.allow_terminal_focus && acts));
        if let (Some(lines), Autonomy::Ask) = (lines, args.autonomy) {
            let refocus = (mode == Mode::Drive).then(|| Return { host: host.clone() });
            let confirmer = TtyConfirmer::new(lines, rt.arbiter(), printer, refocus);
            rt.set_confirmer(Some(Arc::new(confirmer) as Arc<dyn Confirmer>));
        }

        let frames = match &args.save_frames {
            Some(dir) => {
                let saving = FrameSaving::new(Saver::new(dir)?, rt.frames());
                printer.line(&format!(
                    "saving the frames the planner can see in {} (owner-only)",
                    shown(&dir.display().to_string())
                ));
                tasks.push(saving.spawn_watch());
                Some((saving, dir.clone()))
            }
            None => None,
        };
        Ok(Self {
            source,
            printer,
            rt,
            tasks,
            mute,
            frames,
        })
    }

    /// Run the task, report, tear down in order; the exit code.
    pub async fn run(self) -> Result<u8, String> {
        let Self {
            source,
            printer,
            rt,
            tasks,
            mute,
            frames,
        } = self;
        let status: Option<RunStatus> = match source {
            InputSource::Text(text) => Some(run::text_once(&rt, &printer, &text).await),
            InputSource::Microphone => {
                let audio = tokio::task::spawn_blocking(|| {
                    vsa_macos::MicSource::new()
                        .and_then(|m| Box::new(m).start())
                        .map_err(|e| format!("microphone: {e}"))
                })
                .await
                .map_err(|e| format!("microphone: {e}"))??;
                run::voice(&rt, &printer, audio, "microphone", mute, true).await?
            }
            InputSource::WavFile(path) => {
                let src = Box::new(WavFileSource::new(path));
                let name = src.name().to_owned();
                let audio = src.start().map_err(|e| format!("audio: {e}"))?;
                run::voice(&rt, &printer, audio, &name, mute, false).await?
            }
        };
        let flag = rt.stop_handle().flag();
        let stopped = flag.is_stopped() || status == Some(RunStatus::Stopped);
        if let (true, Some(why)) = (stopped, flag.reason()) {
            printer.line(&format!("stopped: {}", shown(&why)));
        }

        // Shutdown: the background tasks, then the runtime (it releases
        // held input and gives the input source back, then stops capture
        // and the tap).
        for t in &tasks {
            t.abort();
        }
        let stats = rt.capture_stats();
        let failure = rt.capture_failure();
        let log_path = rt.last_log();
        rt.shutdown();
        killswitch::report_restore_failure(&printer);
        let mut cap = format!(
            "capture: {} grabs, {} kept by the change gate, last grab {:.0} ms",
            stats.grabs, stats.kept, stats.last_grab_ms
        );
        if stats.errors > 0 {
            cap.push_str(&format!(
                ", {} errors ({})",
                stats.errors,
                failure.unwrap_or_default()
            ));
        }
        printer.block(&format!("\n{cap}"));
        if let Some(path) = log_path {
            printer.block(&format!(
                "log: {} (holds what the agent read and typed)",
                path.display()
            ));
        }
        if let Some((saving, dir)) = frames {
            match saving.save_now() {
                Ok(n) => printer.block(&format!("frames: {n} saved in {}", dir.display())),
                Err(e) => printer.block(&format!("frames: {e}")),
            }
        }
        Ok(exit_code(status, stopped))
    }
}

/// The terminal, the overlay and speech, as one presenter.
fn presenters(
    args: &RunArgs,
    source: &InputSource,
    overlay: Option<OverlayHandle>,
    printer: &Printer,
    mute: &MuteGate,
    tasks: &mut Vec<tokio::task::JoinHandle<()>>,
) -> Arc<dyn Presenter> {
    let mode = args.mode.mode;
    let mut all = Presenters::new().with(Arc::new(TerminalPresenter::new(
        *printer,
        mode == Mode::Guide,
    )));
    let has_overlay = overlay.is_some();
    if let Some(h) = overlay {
        all = all.with(Arc::new(h));
    }
    if args.speak {
        if cfg!(target_os = "macos") {
            let speech = Arc::new(vsa_macos::SpeechPresenter::new());
            if matches!(source, InputSource::Text(_)) {
                all = all.with(speech);
            } else {
                let spoken = SpokenWithMute::new(speech, mute.clone());
                tasks.push(spoken.watch());
                all = all.with(Arc::new(spoken));
            }
        } else {
            printer.line("--speak needs macOS; say lines are only printed");
        }
    }
    if mode == Mode::Guide && !has_overlay {
        printer.line("guide mode without --overlay: pointing and drawing are only printed");
    }
    Arc::new(all)
}

#[cfg(test)]
mod tests {
    use vsa_macos::{PermissionKind, missing_permissions};

    use super::*;

    #[test]
    fn a_live_run_names_every_missing_permission_at_once() {
        let have = vsa_macos::Permissions::default();
        let missing = missing_permissions(&have, &vsa_runtime::permission_needs(false));
        let text = start_error(&vsa_runtime::permission_error(&missing), "x");
        for name in ["Screen Recording", "Accessibility", "Input Monitoring"] {
            assert!(text.contains(name), "{name}: {text}");
        }
        assert!(text.contains("reopen the terminal"), "{text}");
        assert!(!missing.iter().any(|m| m.kind == PermissionKind::Microphone));
        assert!(vsa_runtime::permission_needs(true).microphone);
    }

    #[test]
    fn a_missing_key_names_the_variable_and_the_demo() {
        let e = RuntimeError::MissingKey {
            env: "ANTHROPIC_API_KEY".into(),
        };
        let text = start_error(&e, "anthropic:claude-haiku-5-5");
        assert!(text.contains("ANTHROPIC_API_KEY"), "{text}");
        assert!(text.contains("--provider fake:demo"), "{text}");
    }
}
