//! One `vsa run` session: [`Session::build`] turns the flags into models,
//! the kill switch, the start of a live run, the log, presenters, capture,
//! the sink, the gate and the brain; [`Session::run`] runs the task (typed
//! or spoken) and tears everything down in order.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use vsa_brain::{Brain, BrainDeps, JsonlLog};
use vsa_capture::Capturer;
use vsa_macos::{AppInfo, InputTap, MissingPermission, PermissionNeeds};
use vsa_overlay::OverlayHandle;
use vsa_safety::InputArbiter;
use vsa_types::{
    Activity, AudioSource, Confirmer, Decider, ElementSource, EventLog, FrameFeed, InputBackend,
    InterruptFlag, Mode, Presenter, Provider, SessionClock, StopFlag, Stt,
};
use vsa_voice::{MuteGate, WavFileSource};

use crate::args::{self, CaptureKind, DRY_RUN_NOTICE, InputSource, RunArgs};
use crate::capture_cmd::{FrameSaving, Saver};
use crate::confirm::{Return, START_TIMEOUT, TtyConfirmer, is_yes};
use crate::focus::{self, HostTerminal};
use crate::input::SharedInput;
use crate::killswitch;
use crate::presenters::{Presenters, SpokenWithMute, TerminalPresenter};
use crate::run::{self, exit_code, live_warning, mode_line};
use crate::term::{Printer, StdinLines, shown};
use crate::wiring::{self, InvalidatorSlot, PlanOptions, SessionPlan, SinkDeps};

/// Seconds a live run waits after the "yes", so the user can bring the
/// app to work in to the front (drive, and background without
/// `--target-app`).
const START_DELAY: Duration = Duration::from_secs(3);
/// How long releasing at the end may wait for the backend.
const RELEASE_WAIT: Duration = Duration::from_millis(500);

/// Things that must be torn down in order, whatever happens.
struct Teardown {
    input: SharedInput,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Teardown {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        // Drops the live backend while the main thread still services its
        // queue (it is waiting for this worker to finish).
        self.input.shutdown(RELEASE_WAIT);
    }
}

/// The models of a run.
struct Models {
    provider: Arc<dyn Provider>,
    decider: Arc<dyn Decider>,
    stt: Option<Arc<dyn Stt>>,
}

/// A built session, ready to run.
pub struct Session {
    source: InputSource,
    printer: Printer,
    stop: StopFlag,
    brain: Brain,
    capturer: Capturer,
    tap: Option<Arc<InputTap>>,
    teardown: Teardown,
    log_path: PathBuf,
    models: Models,
    mute: MuteGate,
    /// `--save-frames`: the saver and its folder.
    frames: Option<(FrameSaving, PathBuf)>,
}

/// The grants a live run needs, all at once.
pub fn permission_needs(source: &InputSource) -> PermissionNeeds {
    PermissionNeeds {
        screen_recording: true,
        accessibility: true,
        input_monitoring: true,
        microphone: *source == InputSource::Microphone,
    }
}

/// Every missing grant in one message, with where to turn it on.
pub fn missing_text(missing: &[MissingPermission]) -> String {
    let mut out = String::from(
        "a live run needs these permissions for the app that runs this terminal (asked for \
         now; it is listed in System Settings):",
    );
    for m in missing {
        out.push_str(&format!("\n  - {}: {}", m.name, m.settings_pane));
    }
    if missing.iter().any(|m| m.needs_restart) {
        out.push_str("\nThen quit and reopen the terminal and run vsa again.");
    } else {
        out.push_str("\nThen run vsa again.");
    }
    out
}

/// The live-run start: warning, the typed "yes", the countdown, and the
/// checks that the agent's input will not land in this terminal.
struct Start<'a> {
    args: &'a RunArgs,
    printer: &'a Printer,
    stop: &'a StopFlag,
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
        if let Some(w) = live_warning(mode, app) {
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
        let named = match self.args.target_app.as_deref() {
            Some(n) => Some(wiring::target_app(Some(n))?),
            None => None,
        };
        self.yes(Mode::Background, named.as_ref(), host).await?;
        let target = match named {
            Some(t) => t,
            None => {
                self.countdown().await?;
                wiring::target_app(None)?
            }
        };
        focus::check_target(&target, host, self.args.allow_terminal_focus)?;
        Ok(target)
    }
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
        let plan = wiring::plan_session(
            mode,
            args.live,
            PlanOptions {
                no_confirm: args.no_confirm,
                coords: args.coords.map(crate::args::CoordsArg::space),
            },
        )?;
        let clock = SessionClock::new();
        let printer = Printer::new(clock);
        let stop = StopFlag::new();
        let interrupt = InterruptFlag::new();
        let input = SharedInput::new().with_fallback(Arc::new(|| {
            vsa_macos::CgEventBackend::new()
                .ok()
                .map(|b| Box::new(b) as Box<dyn InputBackend>)
        }));
        let mut teardown = Teardown {
            input: input.clone(),
            tasks: Vec::new(),
        };
        killswitch::install_panic_hook(stop.clone(), input.clone());
        teardown.tasks.push(killswitch::watch_signals(
            stop.clone(),
            input.clone(),
            printer,
            overlay.clone(),
        ));
        printer.line(&format!(
            "vsa {} | {}",
            env!("CARGO_PKG_VERSION"),
            mode_line(&plan)
        ));
        if args.mode.deprecated_dry_run {
            printer.line(DRY_RUN_NOTICE);
        }

        let models = build_models(&args, &source, &plan, &printer)?;
        if plan.acts() && cfg!(target_os = "macos") {
            // ScreenCaptureKit, not the preflight, decides Screen Recording:
            // a probe grabber (the run's own is made after the countdown, on
            // the display under the pointer then).
            let sck = (args.capture == CaptureKind::Sck)
                .then(|| wiring::grabber(&args.frames, args.capture).is_ok());
            let missing = wiring::screen_recording_by_capture(
                vsa_macos::request_missing(&permission_needs(&source)),
                sck,
            );
            if !missing.is_empty() {
                return Err(missing_text(&missing));
            }
        }

        // Kill switch and user takeover.
        let arbiter = Arc::new(InputArbiter::new(
            stop.clone(),
            interrupt.clone(),
            plan.takeover,
        ));
        let tap = start_kill_switch(&plan, &arbiter, &stop, &printer)?;

        // The start of a live run, the target app, the terminal that runs vsa.
        let mut host = HostTerminal::detect();
        let lines = plan.acts().then(|| Arc::new(StdinLines::spawn()));
        let target = match &lines {
            Some(lines) => {
                let start = Start {
                    args: &args,
                    printer: &printer,
                    stop: &stop,
                    lines,
                };
                match mode {
                    Mode::Background => Some(start.background(&mut host).await?),
                    _ => {
                        start.drive(&mut host).await?;
                        None
                    }
                }
            }
            None if mode == Mode::Background => {
                Some(wiring::target_app(args.target_app.as_deref())?)
            }
            None => None,
        };
        if mode == Mode::Background && !vsa_macos_ax::is_trusted(!plan.acts()) {
            printer.line(
                "Accessibility is off for this terminal: the agent cannot read or press the \
                 app's controls. Turn it on in System Settings > Privacy & Security > \
                 Accessibility, then reopen the terminal.",
            );
        }

        // Log, presenters, frames, sink, gate.
        let log_dir = args::log_dir(args.log_dir.as_deref());
        let file_log = JsonlLog::in_dir(&log_dir, clock)
            .map_err(|e| format!("cannot write a log in {}: {e}", log_dir.display()))?;
        let log_path = file_log.path().to_path_buf();
        let log: Arc<dyn EventLog> = Arc::new(file_log);

        let mute = MuteGate::new();
        let presenter = presenters(
            &args,
            &plan,
            &source,
            overlay,
            &printer,
            &mute,
            &mut teardown,
        );

        let grab = wiring::grabber(&args.frames, args.capture)?;
        slot.set(grab.invalidator);
        let display = grab.grabber.display();
        let grabber_name = grab.grabber.name().to_owned();
        let (ring, capturer) = wiring::start_capture(grab.grabber, clock);
        let frames = match &args.save_frames {
            Some(dir) => {
                let saving = FrameSaving::new(Saver::new(dir)?, Arc::clone(&ring));
                printer.line(&format!(
                    "saving the frames the planner can see in {} (owner-only)",
                    shown(&dir.display().to_string())
                ));
                teardown.tasks.push(saving.spawn_watch());
                Some((saving, dir.clone()))
            }
            None => None,
        };
        printer.line(&format!(
            "capture: {grabber_name}, {:.0}x{:.0} pt @{}x",
            display.width_pt, display.height_pt, display.scale
        ));

        let parts = wiring::sink(
            &plan,
            SinkDeps {
                target: target.as_ref(),
                clock,
                stop: &stop,
                interrupt: &interrupt,
                input: &input,
            },
        )?;
        if let Some(t) = &target {
            printer.line(&format!("target app: {} (pid {})", shown(&t.name), t.pid));
        }
        let refocus = (mode == Mode::Drive).then(|| Return { host: host.clone() });
        let confirmer: Option<Arc<dyn Confirmer>> = lines.map(|lines| {
            Arc::new(TtyConfirmer::new(
                lines,
                Arc::clone(&arbiter),
                printer,
                stop.clone(),
                refocus,
            )) as Arc<dyn Confirmer>
        });
        let own_terminal = if plan.acts() {
            host.own_pids(args.allow_terminal_focus)
        } else {
            Vec::new()
        };
        let receiver = wiring::receiver(&plan, target.as_ref());
        let gate = wiring::gate(
            &plan,
            Arc::clone(&models.decider),
            confirmer,
            own_terminal,
            receiver.is_some(),
        );

        // The capturer's ring is the feed, so capture errors reach the brain.
        let feed: Arc<dyn FrameFeed> = ring;
        let mut deps = BrainDeps::new(Arc::clone(&models.provider), feed, parts.sink, gate);
        deps.decider = Some(Arc::clone(&models.decider));
        deps.clock = clock;
        deps.stop = stop.clone();
        deps.interrupt = interrupt;
        deps.presenter = presenter;
        deps.log = log;
        deps.elements = parts.elements.map(|e| e as Arc<dyn ElementSource>);
        deps.activity = Some(Arc::clone(&arbiter) as Arc<dyn Activity>);
        deps.cursor = Some(Arc::new(vsa_macos::cursor_position));
        deps.frontmost_app = Some(Arc::new(|| vsa_macos::frontmost_app().map(|a| a.name)));
        deps.receiver = receiver;
        if let (true, Some(tap)) = (plan.acts(), &tap) {
            deps.can_act = Some(killswitch::can_act_now(Arc::clone(tap)));
            teardown.tasks.push(killswitch::watch_health(
                Arc::clone(tap),
                stop.clone(),
                printer,
            ));
        }
        let brain = Brain::new(deps, plan.brain.clone());

        Ok(Self {
            source,
            printer,
            stop,
            brain,
            capturer,
            tap,
            teardown,
            log_path,
            models,
            mute,
            frames,
        })
    }

    /// Run the task, report, tear down in order; the exit code.
    pub async fn run(self) -> Result<u8, String> {
        let Self {
            source,
            printer,
            stop,
            mut brain,
            capturer,
            tap,
            teardown,
            log_path,
            models,
            mute,
            frames,
        } = self;
        let status = match source {
            InputSource::Text(text) => {
                Some(run::text_once(&mut brain, &capturer, &printer, &text).await)
            }
            InputSource::Microphone => {
                let audio = tokio::task::spawn_blocking(|| {
                    vsa_macos::MicSource::new()
                        .and_then(|m| Box::new(m).start())
                        .map_err(|e| format!("microphone: {e}"))
                })
                .await
                .map_err(|e| format!("microphone: {e}"))??;
                let voice = run::Voice {
                    stt: models.stt,
                    decider: models.decider,
                    mute,
                    microphone: Some(stop.clone()),
                };
                run::voice(&mut brain, &capturer, &printer, audio, "microphone", voice).await?
            }
            InputSource::WavFile(path) => {
                let src = Box::new(WavFileSource::new(path));
                let name = src.name().to_owned();
                let audio = src.start().map_err(|e| format!("audio: {e}"))?;
                let voice = run::Voice {
                    stt: models.stt,
                    decider: models.decider,
                    mute,
                    microphone: None,
                };
                run::voice(&mut brain, &capturer, &printer, audio, &name, voice).await?
            }
        };
        let stopped = stop.is_stopped();
        if let (true, Some(why)) = (stopped, stop.reason()) {
            printer.line(&format!("stopped: {}", shown(&why)));
        }

        // Shutdown: the brain (and its sink) first, then the live backend
        // (Teardown), then capture and the tap.
        drop(brain);
        drop(teardown);
        // Dropping the live backend gives the input source back last.
        killswitch::report_restore_failure(&printer);
        let stats = capturer.stats();
        let mut cap = format!(
            "capture: {} grabs, {} kept by the change gate, last grab {:.0} ms",
            stats.grabs, stats.kept, stats.last_grab_ms
        );
        if stats.errors > 0 {
            cap.push_str(&format!(
                ", {} errors ({})",
                stats.errors,
                capturer.last_failure().unwrap_or_default()
            ));
        }
        printer.block(&format!("\n{cap}"));
        printer.block(&format!(
            "log: {} (holds what the agent read and typed)",
            log_path.display()
        ));
        if let Some((saving, dir)) = frames {
            match saving.save_now() {
                Ok(n) => printer.block(&format!("frames: {n} saved in {}", dir.display())),
                Err(e) => printer.block(&format!("frames: {e}")),
            }
        }
        drop(capturer);
        drop(tap);
        Ok(exit_code(status, stopped))
    }
}

/// Planner, decider and speech to text, with the lines that describe them.
fn build_models(
    args: &RunArgs,
    source: &InputSource,
    plan: &SessionPlan,
    printer: &Printer,
) -> Result<Models, String> {
    let mcfg = wiring::model_config(&args.models)?;
    let provider = wiring::planner(&args.models.provider, &mcfg, &args.fake_reply)?;
    let (decider_spec, notice) = wiring::decider_choice(&args.models, &mcfg, &wiring::env_is_set);
    if let Some(n) = notice {
        printer.line(&n);
    }
    wiring::check_live_decider(plan.acts(), &decider_spec)?;
    let decider = wiring::decider(&decider_spec, &mcfg)?;
    let stt: Option<Arc<dyn Stt>> = match (source, &args.models.stt) {
        (InputSource::Text(_), _) => None,
        (_, Some(spec)) => Some(wiring::stt(spec, &mcfg)?),
        (_, None) => return Err("voice input needs --stt SPEC".to_owned()),
    };
    printer.line(&format!(
        "planner {} | decider {}{}",
        provider.name(),
        shown(&decider_spec),
        args.models
            .stt
            .as_deref()
            .filter(|_| stt.is_some())
            .map(|s| format!(" | stt {}", shown(s)))
            .unwrap_or_default()
    ));
    if plan.acts() && !decider.sees_screen() {
        printer.line(&wiring::blind_decider_warning(
            &decider_spec,
            args.no_confirm,
        ));
    }
    if plan.acts() && args.no_confirm {
        printer.line(wiring::NO_CONFIRM_LINE);
    }
    Ok(Models {
        provider,
        decider,
        stt,
    })
}

/// The input tap behind Esc twice. A run that acts refuses to start without
/// it; a dry run starts it only when Input Monitoring is already granted.
fn start_kill_switch(
    plan: &SessionPlan,
    arbiter: &Arc<InputArbiter>,
    stop: &StopFlag,
    printer: &Printer,
) -> Result<Option<Arc<InputTap>>, String> {
    if !killswitch::wants_tap(plan.acts(), vsa_macos::permissions().input_monitoring) {
        let why = if cfg!(target_os = "macos") {
            "Input Monitoring is not granted"
        } else {
            "there is no input tap on this system"
        };
        printer.line(&format!(
            "kill switch off in this dry run ({why}; nothing is posted)"
        ));
        return Ok(None);
    }
    let on_input = {
        let a = Arc::clone(arbiter);
        Box::new(move |i| a.handle(i))
    };
    match killswitch::start_tap(on_input, stop) {
        Ok(tap) => {
            printer.line("kill switch on: Esc twice within 1 s stops everything");
            Ok(Some(Arc::new(tap)))
        }
        Err(e) if plan.acts() => Err(format!(
            "refusing to act without the kill switch: the input tap could not start ({e}). \
             Grant Input Monitoring (see vsa doctor)."
        )),
        Err(e) => {
            printer.line(&format!(
                "kill switch off ({e}): Esc twice will not stop the agent (nothing is posted)"
            ));
            Ok(None)
        }
    }
}

/// The terminal, the overlay and speech, as one presenter.
fn presenters(
    args: &RunArgs,
    plan: &SessionPlan,
    source: &InputSource,
    overlay: Option<OverlayHandle>,
    printer: &Printer,
    mute: &MuteGate,
    teardown: &mut Teardown,
) -> Arc<dyn Presenter> {
    let mut all = Presenters::new().with(Arc::new(TerminalPresenter::new(
        *printer,
        plan.show_targets(),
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
                teardown.tasks.push(spoken.watch());
                all = all.with(Arc::new(spoken));
            }
        } else {
            printer.line("--speak needs macOS; say lines are only printed");
        }
    }
    if plan.brain.mode == Mode::Guide && !has_overlay {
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
        let missing = missing_permissions(&have, &permission_needs(&InputSource::Text("x".into())));
        let text = missing_text(&missing);
        for name in ["Screen Recording", "Accessibility", "Input Monitoring"] {
            assert!(text.contains(name), "{name}: {text}");
        }
        assert!(text.contains("reopen the terminal"), "{text}");
        assert!(!missing.iter().any(|m| m.kind == PermissionKind::Microphone));
        let voice = permission_needs(&InputSource::Microphone);
        assert!(voice.microphone);
    }
}
