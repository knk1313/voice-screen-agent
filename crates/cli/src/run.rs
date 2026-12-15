//! `vsa run`: build a session from the flags, run the task (typed or spoken)
//! through the brain, and report. Runs on the worker thread (see
//! `threads.rs`); the main thread services macOS meanwhile.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use vsa_brain::{
    Brain, BrainDeps, JsonlLog, RunResult, RunStatus, VoiceNotice, run_voice, timing_table,
};
use vsa_capture::Capturer;
use vsa_overlay::OverlayHandle;
use vsa_safety::InputArbiter;
use vsa_types::{
    Activity, AudioSource, Confirmer, ElementSource, EventLog, FrameFeed, InterruptFlag, Mode,
    Presenter, SessionClock, StopFlag, Stt, VoiceEvent,
};
use vsa_voice::{MuteGate, VoiceConfig, VoicePipeline, WavFileSource};

use crate::args::{DRY_RUN_NOTICE, InputSource, RunArgs};
use crate::confirm::{self, Focus, START_TIMEOUT, TtyConfirmer, is_yes};
use crate::input::SharedInput;
use crate::killswitch;
use crate::presenters::{Presenters, SpokenWithMute, TerminalPresenter};
use crate::term::{Printer, StdinLines, shown};
use crate::wiring::{self, InvalidatorSlot, PlanOptions, SessionPlan, SinkDeps, TargetApp};

/// Exit codes.
pub const EXIT_DONE: u8 = 0;
pub const EXIT_ERROR: u8 = 1;
pub const EXIT_UNFINISHED: u8 = 2;
pub const EXIT_STOPPED: u8 = 3;

/// Seconds a live drive run waits after the "yes", so the user can bring
/// the app to work in to the front.
const START_DELAY: Duration = Duration::from_secs(3);
/// How long releasing at the end may wait for the backend.
const RELEASE_WAIT: Duration = Duration::from_millis(500);

/// 3 whenever the kill switch fired, whatever the run reported; else 0 done,
/// 2 asked or unverified, 1 error, max turns, timeout or no run at all.
pub fn exit_code(status: Option<RunStatus>, stopped: bool) -> u8 {
    if stopped {
        return EXIT_STOPPED;
    }
    match status {
        Some(RunStatus::Done) => EXIT_DONE,
        Some(RunStatus::Asked | RunStatus::Unverified) => EXIT_UNFINISHED,
        Some(RunStatus::Stopped) => EXIT_STOPPED,
        Some(RunStatus::MaxTurns | RunStatus::Timeout | RunStatus::Error) | None => EXIT_ERROR,
    }
}

/// What to say before a live run starts; the user must answer "yes".
pub fn live_warning(mode: Mode, app: Option<&str>) -> Option<String> {
    let stop = "Esc twice stops it (Ctrl-C here too). Keys typed into a password field or \
                with Secure Keyboard Entry on are hidden from the Esc watch.";
    match mode {
        Mode::Drive => Some(format!(
            "LIVE drive mode: the agent will move your real pointer and type on your \
             keyboard into whatever app is in front. {stop}"
        )),
        Mode::Background => Some(format!(
            "LIVE background mode: the agent will press, type and post input inside {} \
             without moving your pointer. {stop}",
            shown(app.unwrap_or("the target app"))
        )),
        Mode::Guide => None,
    }
}

/// The header's description of what reaches the OS.
pub fn mode_line(plan: &SessionPlan) -> String {
    let mode = plan.brain.mode;
    if plan.acts() {
        format!("mode {mode}, LIVE (input reaches your apps)")
    } else if mode == Mode::Guide {
        "mode guide (only points and draws; never acts)".to_owned()
    } else {
        format!("mode {mode}, dry run (nothing reaches the OS; add --live to act)")
    }
}

fn report(printer: &Printer, r: &RunResult) {
    let mut line = format!(
        "result: {} after {} turn(s), {} command(s)",
        r.status, r.turns, r.commands
    );
    if !r.summary.is_empty() {
        line.push_str(&format!(": {}", shown(&r.summary)));
    }
    printer.line(&line);
    if let Some(e) = &r.error {
        printer.line(&format!("  why: {}", shown(e)));
    }
    if !r.timings.is_empty() {
        printer.block(
            "\nPer-action clocks (ms): obs=observation ttft=first token line=writing the line \
             disp=dispatch app=app response",
        );
        printer.block(&timing_table(&r.timings));
    }
}

fn voice_line(ev: &VoiceEvent) -> String {
    match ev {
        VoiceEvent::Partial { text } => format!("heard (so far): {}", shown(text)),
        VoiceEvent::Intent { text, probability } => {
            format!("heard a request (p={probability:.2}): {}", shown(text))
        }
        VoiceEvent::Final { text } => format!("heard: {}", shown(text)),
        VoiceEvent::Ignored { text, reason } => {
            format!("ignored \"{}\": {}", shown(text), shown(reason))
        }
    }
}

/// `vsa run`. `overlay` is set when the main thread runs the overlay.
pub async fn run(
    args: RunArgs,
    source: InputSource,
    overlay: Option<OverlayHandle>,
    slot: InvalidatorSlot,
) -> u8 {
    match run_inner(args, source, overlay, slot).await {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("vsa: {}", shown(&msg));
            EXIT_ERROR
        }
    }
}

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

async fn run_inner(
    args: RunArgs,
    source: InputSource,
    overlay: Option<OverlayHandle>,
    slot: InvalidatorSlot,
) -> Result<u8, String> {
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
    let input = SharedInput::new();
    let mut teardown = Teardown {
        input: input.clone(),
        tasks: Vec::new(),
    };
    killswitch::install_panic_hook(stop.clone(), input.clone());
    teardown.tasks.push(killswitch::watch_signals(
        stop.clone(),
        input.clone(),
        printer,
    ));

    printer.line(&format!(
        "vsa {} | {}",
        env!("CARGO_PKG_VERSION"),
        mode_line(&plan)
    ));
    if args.mode.deprecated_dry_run {
        printer.line(DRY_RUN_NOTICE);
    }

    // Models.
    let mcfg = wiring::model_config(&args.models)?;
    let provider = wiring::planner(&args.models.provider, &mcfg, &args.fake_reply)?;
    let (decider_spec, notice) = wiring::decider_choice(&args.models, &mcfg, &wiring::env_is_set);
    if let Some(n) = notice {
        printer.line(&n);
    }
    let decider = wiring::decider(&decider_spec, &mcfg)?;
    let stt: Option<Arc<dyn Stt>> = match (&source, &args.models.stt) {
        (InputSource::Text(_), _) => None,
        (_, Some(spec)) => Some(wiring::stt(spec, &mcfg)?),
        (_, None) => return Err("voice input needs --stt SPEC".to_owned()),
    };
    printer.line(&format!(
        "planner {} | decider {decider_spec}{}",
        provider.name(),
        args.models
            .stt
            .as_deref()
            .filter(|_| stt.is_some())
            .map(|s| format!(" | stt {s}"))
            .unwrap_or_default()
    ));
    if plan.acts() && decider_spec == wiring::LOCAL_DECIDER {
        printer.line(wiring::LOCAL_LIVE_WARNING);
    }

    // Kill switch and user takeover.
    let arbiter = Arc::new(InputArbiter::new(
        stop.clone(),
        interrupt.clone(),
        plan.takeover,
    ));
    let on_input = {
        let a = Arc::clone(&arbiter);
        Box::new(move |i| a.handle(i))
    };
    let tap = match killswitch::start_tap(on_input, &stop) {
        Ok(tap) => {
            printer.line("kill switch on: Esc twice within 1 s stops everything");
            Some(Arc::new(tap))
        }
        Err(e) if plan.acts() => {
            return Err(format!(
                "refusing to act without the kill switch: the input tap could not start ({e}). \
                 Grant Input Monitoring (see vsa doctor)."
            ));
        }
        Err(e) => {
            printer.line(&format!(
                "kill switch off ({e}): Esc twice will not stop the agent (nothing is posted)"
            ));
            None
        }
    };

    // Target app, permissions, and the user's yes.
    let target = if mode == Mode::Background {
        let app = wiring::target_app(args.target_app.as_deref())?;
        if !vsa_macos_ax::is_trusted(true) {
            printer.line(
                "Accessibility is off for this terminal: the agent cannot read or press the \
                 app's controls. Turn it on in System Settings > Privacy & Security > \
                 Accessibility, then reopen the terminal.",
            );
        }
        Some(app)
    } else {
        None
    };
    let lines = plan.acts().then(|| Arc::new(StdinLines::spawn()));
    if let Some(lines) = &lines {
        start_live(&args, &plan, target.as_ref(), lines, &printer, &stop).await?;
    }

    // Log, presenters, frames, sink, gate.
    let file_log = JsonlLog::in_dir(&args.log_dir, clock)
        .map_err(|e| format!("cannot write a log in {}: {e}", args.log_dir.display()))?;
    let log_path = file_log.path().to_path_buf();
    let log: Arc<dyn EventLog> = Arc::new(file_log);

    let mut presenters =
        Presenters::new().with(Arc::new(TerminalPresenter::new(printer, plan.show_targets)));
    let has_overlay = overlay.is_some();
    if let Some(h) = overlay {
        presenters = presenters.with(Arc::new(h));
    }
    let voice_input = !matches!(source, InputSource::Text(_));
    let mute = MuteGate::new();
    if args.speak {
        if cfg!(target_os = "macos") {
            let speech = Arc::new(vsa_macos::SpeechPresenter::new());
            if voice_input {
                let spoken = SpokenWithMute::new(speech, mute.clone());
                teardown.tasks.push(spoken.watch());
                presenters = presenters.with(Arc::new(spoken));
            } else {
                presenters = presenters.with(speech);
            }
        } else {
            printer.line("--speak needs macOS; say lines are only printed");
        }
    }
    if mode == Mode::Guide && !has_overlay {
        printer.line("guide mode without --overlay: pointing and drawing are only printed");
    }
    let presenter: Arc<dyn Presenter> = Arc::new(presenters);

    let grab = wiring::grabber(&args.frames, args.capture)?;
    slot.set(grab.invalidator);
    let display = grab.grabber.display();
    let grabber_name = grab.grabber.name().to_owned();
    let (ring, capturer) = wiring::start_capture(grab.grabber, clock);
    printer.line(&format!(
        "capture: {grabber_name}, {:.0}x{:.0} pt @{}x",
        display.width_pt, display.height_pt, display.scale
    ));

    if plan.acts() && !vsa_macos::request_accessibility() {
        return Err(
            "Accessibility is off for this terminal, so it cannot post input. Turn it \
             on in System Settings > Privacy & Security > Accessibility (the terminal is \
             listed now), then reopen the terminal."
                .to_owned(),
        );
    }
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
    let confirmer: Option<Arc<dyn Confirmer>> = lines.map(|lines| {
        Arc::new(TtyConfirmer::new(
            lines,
            Arc::clone(&arbiter),
            printer,
            stop.clone(),
            mode == Mode::Drive,
        )) as Arc<dyn Confirmer>
    });
    let gate = wiring::gate(&plan, Arc::clone(&decider), &decider_spec, confirmer);

    // The capturer's ring is the feed, so capture errors reach the brain.
    let feed: Arc<dyn FrameFeed> = ring;
    let mut deps = BrainDeps::new(provider, feed, parts.sink, gate);
    deps.decider = Some(Arc::clone(&decider));
    deps.clock = clock;
    deps.stop = stop.clone();
    deps.interrupt = interrupt;
    deps.presenter = presenter;
    deps.log = log;
    deps.elements = parts.elements.map(|e| e as Arc<dyn ElementSource>);
    deps.activity = Some(Arc::clone(&arbiter) as Arc<dyn Activity>);
    deps.cursor = Some(Arc::new(vsa_macos::cursor_position));
    deps.frontmost_app = Some(Arc::new(|| vsa_macos::frontmost_app().map(|a| a.name)));
    let mut brain = Brain::new(deps, plan.brain.clone());

    if let (true, Some(tap)) = (plan.acts(), &tap) {
        teardown.tasks.push(killswitch::watch_health(
            Arc::clone(tap),
            stop.clone(),
            printer,
        ));
    }

    let status = match source {
        InputSource::Text(text) => Some(text_once(&mut brain, &capturer, &printer, &text).await),
        InputSource::Microphone => {
            let audio = tokio::task::spawn_blocking(|| {
                vsa_macos::MicSource::new()
                    .and_then(|m| Box::new(m).start())
                    .map_err(|e| format!("microphone: {e}"))
            })
            .await
            .map_err(|e| format!("microphone: {e}"))??;
            let name = "microphone";
            voice(
                &mut brain, &capturer, &printer, audio, name, stt, decider, mute,
            )
            .await?
        }
        InputSource::WavFile(path) => {
            let src = Box::new(WavFileSource::new(path));
            let name = src.name().to_owned();
            let audio = src.start().map_err(|e| format!("audio: {e}"))?;
            voice(
                &mut brain, &capturer, &printer, audio, &name, stt, decider, mute,
            )
            .await?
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
    let stats = capturer.stats();
    let mut cap = format!(
        "capture: {} grabs, {} kept by the change gate, last grab {:.0} ms",
        stats.grabs, stats.kept, stats.last_grab_ms
    );
    if stats.errors > 0 {
        cap.push_str(&format!(
            ", {} errors ({})",
            stats.errors,
            capturer.last_error().unwrap_or_default()
        ));
    }
    printer.block(&format!("\n{cap}"));
    printer.block(&format!(
        "log: {} (holds what the agent read and typed)",
        log_path.display()
    ));
    drop(capturer);
    drop(tap);
    Ok(exit_code(status, stopped))
}

/// The start of a live run: warning, the typed "yes", and in drive mode a
/// short delay and the check that this terminal is not the frontmost app.
async fn start_live(
    args: &RunArgs,
    plan: &SessionPlan,
    target: Option<&TargetApp>,
    lines: &StdinLines,
    printer: &Printer,
    stop: &StopFlag,
) -> Result<(), String> {
    let mode = plan.brain.mode;
    if let Some(w) = live_warning(mode, target.map(|t| t.name.as_str())) {
        printer.line(&w);
    }
    if vsa_macos::secure_input_active() {
        printer
            .line("Secure Input is on right now: the Esc watch cannot see keys until it is off.");
    }
    let answer = lines
        .ask(printer, "Type yes to start: ", START_TIMEOUT)
        .await;
    if !answer.as_deref().is_some_and(is_yes) {
        return Err("not started (the answer was not yes)".to_owned());
    }
    if mode != Mode::Drive {
        return Ok(());
    }
    printer.line(&format!(
        "starting in {} s: bring the app to work in to the front",
        START_DELAY.as_secs()
    ));
    tokio::select! {
        () = tokio::time::sleep(START_DELAY) => {}
        () = stop.stopped() => return Err("stopped before the start".to_owned()),
    }
    match confirm::focus_now() {
        Focus::Clear => Ok(()),
        Focus::Terminal(name) if !args.allow_terminal_focus => Err(format!(
            "{} (the terminal that runs vsa) is in front, so the agent's keys would go into \
             your shell. Bring another app to the front during the countdown, or pass \
             --allow-terminal-focus.",
            shown(&name)
        )),
        Focus::Terminal(_) => {
            printer.line("warning: this terminal is in front and will receive the agent's keys");
            Ok(())
        }
        Focus::Unknown(why) => {
            printer.line(&format!(
                "warning: {why}. If it is this terminal, the agent's keys will reach your shell."
            ));
            Ok(())
        }
    }
}

async fn text_once(
    brain: &mut Brain,
    capturer: &Capturer,
    printer: &Printer,
    text: &str,
) -> RunStatus {
    printer.line(&format!("task: {}", shown(text)));
    if brain.is_instant(text) {
        printer.line("instant command: runs without the model");
    }
    capturer.set_active(true);
    let result = brain.run_request(text).await;
    capturer.set_active(false);
    report(printer, &result);
    result.status
}

#[allow(clippy::too_many_arguments)]
async fn voice(
    brain: &mut Brain,
    capturer: &Capturer,
    printer: &Printer,
    audio: vsa_types::AudioStream,
    name: &str,
    stt: Option<Arc<dyn Stt>>,
    decider: Arc<dyn vsa_types::Decider>,
    mute: MuteGate,
) -> Result<Option<RunStatus>, String> {
    let stt = stt.ok_or("voice input needs --stt SPEC")?;
    let (tx, rx) = mpsc::channel(32);
    let pipeline =
        VoicePipeline::new(Arc::clone(&stt), Some(decider), VoiceConfig::default()).with_mute(mute);
    let task = tokio::spawn(pipeline.run(audio, tx));
    printer.line(&format!("listening: {name} -> {}", stt.name()));
    let last = run_voice(brain, rx, |n| match n {
        VoiceNotice::Heard(ev) => printer.line(&voice_line(ev)),
        VoiceNotice::Started { text, from_partial } => {
            let early = if from_partial { " (early)" } else { "" };
            printer.line(&format!("task{early}: {}", shown(text)));
            capturer.set_active(true);
        }
        VoiceNotice::Finished(r) => {
            capturer.set_active(false);
            report(printer, r);
        }
    })
    .await;
    task.abort();
    if last.is_none() {
        printer.line("no request addressed to the agent was heard");
    }
    Ok(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_and_stop_always_wins() {
        let table = [
            (Some(RunStatus::Done), 0),
            (Some(RunStatus::Asked), 2),
            (Some(RunStatus::Unverified), 2),
            (Some(RunStatus::Stopped), 3),
            (Some(RunStatus::Error), 1),
            (Some(RunStatus::MaxTurns), 1),
            (Some(RunStatus::Timeout), 1),
            (None, 1),
        ];
        for (status, code) in table {
            assert_eq!(exit_code(status, false), code, "{status:?}");
            assert_eq!(exit_code(status, true), 3, "stopped {status:?}");
        }
    }

    #[test]
    fn live_runs_warn() {
        assert!(
            live_warning(Mode::Drive, None)
                .expect("drive warns")
                .contains("real pointer")
        );
        let bg = live_warning(Mode::Background, Some("No\u{1b}tes")).expect("warns");
        assert!(bg.contains("No\\u{1b}tes"), "{bg}");
        assert!(live_warning(Mode::Guide, None).is_none());
    }

    #[test]
    fn header_says_what_reaches_the_os() {
        let p = |m, live| wiring::plan_session(m, live, PlanOptions::default()).expect("plan");
        assert!(mode_line(&p(Mode::Drive, false)).contains("dry run"));
        assert!(mode_line(&p(Mode::Background, false)).contains("mode background, dry run"));
        assert!(mode_line(&p(Mode::Drive, true)).contains("LIVE"));
        assert!(mode_line(&p(Mode::Guide, false)).contains("never acts"));
    }
}
