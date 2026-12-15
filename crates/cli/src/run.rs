//! `vsa run`: build a session from the flags, run the task (typed or spoken)
//! through the brain, and report.

use std::future::Future;
use std::io::BufRead;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use vsa_brain::{
    Brain, BrainConfig, BrainDeps, Inbox, JsonlLog, RunResult, RunStatus, timing_table,
};
use vsa_grammar::instant::{self, LastScroll};
use vsa_macos::SpeechPresenter;
use vsa_overlay::OverlayHandle;
use vsa_safety::InputArbiter;
use vsa_types::{
    AudioSource, Decider, ElementSource, EventLog, FrameFeed, InterruptFlag, Mapping, Mode,
    Presenter, SessionClock, StopFlag, Stt,
};
use vsa_voice::{VoiceConfig, VoiceEvent, VoicePipeline, WavFileSource};

use crate::args::{InputSource, RunArgs};
use crate::presenters::{Presenters, Printer, TerminalLog, TerminalPresenter};
use crate::wiring;

/// Exit codes.
pub const EXIT_DONE: u8 = 0;
pub const EXIT_ERROR: u8 = 1;
pub const EXIT_UNFINISHED: u8 = 2;
pub const EXIT_STOPPED: u8 = 3;

/// 0 done, 2 asked or unverified, 3 stopped, 1 anything else.
pub fn exit_code(status: RunStatus) -> u8 {
    match status {
        RunStatus::Done => EXIT_DONE,
        RunStatus::Asked | RunStatus::Unverified => EXIT_UNFINISHED,
        RunStatus::Stopped => EXIT_STOPPED,
        RunStatus::MaxTurns | RunStatus::Timeout | RunStatus::Error => EXIT_ERROR,
    }
}

/// What to say before a live acting mode starts; the user must answer "yes".
pub fn acting_warning(mode: Mode, live: bool, app: Option<&str>) -> Option<String> {
    if !live {
        return None;
    }
    match mode {
        Mode::Drive => Some(
            "LIVE drive mode: the agent will move your real pointer and type on your keyboard. \
             Press Esc twice (or Ctrl-C) to stop it."
                .to_owned(),
        ),
        Mode::Background => Some(format!(
            "LIVE background mode: the agent will press, type and post input inside {} \
             without moving your pointer. Press Esc twice (or Ctrl-C) to stop it.",
            app.unwrap_or("the target app")
        )),
        Mode::Guide => None,
    }
}

pub fn is_yes(answer: &str) -> bool {
    answer.trim().eq_ignore_ascii_case("yes")
}

/// What the voice loop does with one pipeline event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VoiceAction {
    /// Start a task; `from_partial` when its final transcript is still coming.
    Start { text: String, from_partial: bool },
    /// Give the running task this transcript.
    Inbox(String),
    /// Only show it.
    Show,
}

/// The voice loop's memory between events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoiceState {
    /// A task was started from a partial; its final transcript is due.
    pub awaiting_final: bool,
}

/// One task at a time: an early intent starts a task when idle; a final
/// transcript completes the task it started (through the inbox), starts a
/// task when idle, and otherwise goes to the running task's inbox.
pub fn voice_action(ev: &VoiceEvent, running: bool, st: &mut VoiceState) -> VoiceAction {
    match ev {
        VoiceEvent::Partial { .. } | VoiceEvent::Ignored { .. } => VoiceAction::Show,
        VoiceEvent::Intent { text, .. } => {
            // Instant commands wait for the whole utterance.
            if running || instant::match_intent(text, None, 0.0).is_some() {
                VoiceAction::Show
            } else {
                st.awaiting_final = true;
                VoiceAction::Start {
                    text: text.clone(),
                    from_partial: true,
                }
            }
        }
        VoiceEvent::Final { text } => {
            let was_awaiting = std::mem::take(&mut st.awaiting_final);
            if running {
                VoiceAction::Inbox(text.clone())
            } else if was_awaiting {
                // The task this utterance started has already finished.
                VoiceAction::Show
            } else {
                VoiceAction::Start {
                    text: text.clone(),
                    from_partial: false,
                }
            }
        }
    }
}

fn voice_line(ev: &VoiceEvent) -> String {
    match ev {
        VoiceEvent::Partial { text } => format!("heard (so far): {text}"),
        VoiceEvent::Intent { text, probability } => {
            format!("heard a request (p={probability:.2}): {text}")
        }
        VoiceEvent::Final { text } => format!("heard: {text}"),
        VoiceEvent::Ignored { text, reason } => format!("ignored {text:?}: {reason}"),
    }
}

/// Everything the task loop needs once the session is built.
struct Session {
    brain: Brain,
    feed: Arc<dyn FrameFeed>,
    printer: Printer,
    clock: SessionClock,
    stop: StopFlag,
    last_scroll: Option<LastScroll>,
}

type RunFuture<'a> = Pin<Box<dyn Future<Output = RunResult> + 'a>>;

impl Session {
    /// Instant command lines for `text`, or `None` when it is a task for the
    /// model. `Err` is a message for the user (e.g. no pointer to click at).
    async fn instant_lines(&mut self, text: &str) -> Option<Result<Vec<String>, String>> {
        let now = self.clock.now();
        let intent = instant::match_intent(text, self.last_scroll, now)?;
        let frame = match self.feed.newest() {
            Some(f) => f,
            None => match self.feed.wait_first(Duration::from_secs(5)).await {
                Some(f) => f,
                None => return Some(Err("no screen frame yet".to_owned())),
            },
        };
        let pointer =
            vsa_macos::cursor_position().and_then(|g| Mapping::for_frame(&frame).to_shot(g));
        let lines = match instant::plan(&intent, frame.width, frame.height, pointer) {
            Ok(l) => l,
            Err(e) => return Some(Err(e.to_string())),
        };
        if let instant::Intent::Scroll { dx, dy } = intent {
            self.last_scroll = Some(LastScroll { t: now, dx, dy });
        } else if let (instant::Intent::Repeat { .. }, Some(last)) = (&intent, self.last_scroll) {
            self.last_scroll = Some(LastScroll { t: now, ..last });
        }
        Some(Ok(lines))
    }

    /// The future that runs one request: instant lines, or a planner task.
    async fn start<'a>(
        &'a mut self,
        text: &str,
        from_partial: bool,
    ) -> Result<RunFuture<'a>, String> {
        self.printer.line(&format!("task: {text}"));
        if !from_partial {
            match self.instant_lines(text).await {
                Some(Ok(lines)) => {
                    return Ok(Box::pin(async move { self.brain.run_lines(&lines).await }));
                }
                Some(Err(msg)) => return Err(msg),
                None => {}
            }
        }
        let task = text.to_owned();
        Ok(if from_partial {
            Box::pin(async move { self.brain.run_from_partial(&task).await })
        } else {
            Box::pin(async move { self.brain.run(&task).await })
        })
    }
}

fn report(printer: &Printer, r: &RunResult) {
    let mut line = format!(
        "result: {} after {} turn(s), {} command(s)",
        r.status, r.turns, r.commands
    );
    if !r.summary.is_empty() {
        line.push_str(&format!(": {}", r.summary));
    }
    printer.line(&line);
    if let Some(e) = &r.error {
        printer.line(&format!("  why: {e}"));
    }
    if !r.timings.is_empty() {
        println!(
            "\nPer-action clocks (ms): obs=observation ttft=first token line=writing the line \
             disp=dispatch app=app response"
        );
        println!("{}", timing_table(&r.timings));
    }
}

/// Ctrl-C: the first press stops the agent, the second exits at once.
fn spawn_ctrl_c(stop: StopFlag, printer: Printer) {
    tokio::spawn(async move {
        let mut presses = 0u32;
        while tokio::signal::ctrl_c().await.is_ok() {
            presses += 1;
            if presses == 1 {
                stop.trigger("Ctrl-C");
                printer.line("stopping (Ctrl-C again to quit at once)");
            } else {
                std::process::exit(i32::from(EXIT_STOPPED));
            }
        }
    });
}

/// Ask on the terminal; only "yes" goes on.
async fn ask_yes(prompt: String) -> bool {
    let answer = tokio::task::spawn_blocking(move || {
        print!("{prompt}\nType yes to start: ");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .ok()
            .map(|_| line)
    })
    .await
    .ok()
    .flatten();
    answer.is_some_and(|a| is_yes(&a))
}

/// `vsa run`. `overlay` is set when the caller runs the overlay on the main
/// thread.
pub async fn run(args: RunArgs, source: InputSource, overlay: Option<OverlayHandle>) -> u8 {
    match run_inner(args, source, overlay).await {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("vsa: {msg}");
            EXIT_ERROR
        }
    }
}

async fn run_inner(
    args: RunArgs,
    source: InputSource,
    overlay: Option<OverlayHandle>,
) -> Result<u8, String> {
    let mode = args.mode.mode();
    let live = args.live;
    let acts = live && mode != Mode::Guide;
    let clock = SessionClock::new();
    let printer = Printer::new(clock);
    let stop = StopFlag::new();
    let interrupt = InterruptFlag::new();

    printer.line(&format!(
        "vsa {} | mode {}{}",
        env!("CARGO_PKG_VERSION"),
        args.mode,
        if acts {
            " (LIVE)"
        } else {
            " (nothing is posted)"
        }
    ));

    // Models.
    let mcfg = wiring::model_config(&args.models)?;
    let provider = wiring::planner(&args.models.provider, &mcfg)?;
    let (decider, decider_spec) =
        wiring::decider(&args.models.decider, &mcfg, &|n| printer.line(n))?;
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

    // Kill switch and user takeover.
    let arbiter = Arc::new(InputArbiter::new(
        stop.clone(),
        interrupt.clone(),
        wiring::takeover(mode, live),
    ));
    // Kept alive for the whole session: dropping it stops the tap.
    let _tap = match wiring::input_tap(&arbiter) {
        Ok(tap) => {
            printer.line("input tap on: Esc twice within 1 s stops everything");
            Some(tap)
        }
        Err(e) if acts => {
            return Err(format!(
                "refusing to act without the kill switch: the input tap could not start ({e})"
            ));
        }
        Err(e) => {
            printer.line(&format!(
                "input tap off ({e}): Esc twice will not stop the agent"
            ));
            None
        }
    };

    // Target app (background) and the user's yes (acting modes).
    let target = if mode == Mode::Background {
        let app = wiring::target_app(args.target_app.as_deref())?;
        if !vsa_macos_ax::is_trusted(true) {
            printer.line(
                "Accessibility is off for this terminal: the agent can only post events, not \
                 press controls. Turn it on in System Settings > Privacy & Security > Accessibility.",
            );
        }
        Some(app)
    } else {
        None
    };
    if let Some(warning) = acting_warning(mode, live, target.as_ref().map(|t| t.name.as_str()))
        && !ask_yes(warning).await
    {
        return Err("not started (answer was not yes)".to_owned());
    }

    // Log, presenters, frames, sink, gate.
    let file_log = JsonlLog::in_dir(&args.log_dir, clock)
        .map_err(|e| format!("cannot write a log in {}: {e}", args.log_dir.display()))?;
    let log_path = file_log.path().to_path_buf();
    let log: Arc<dyn EventLog> = Arc::new(TerminalLog::new(Arc::new(file_log), printer));

    let mut presenters = Presenters::new().with(Arc::new(TerminalPresenter::new(
        printer,
        mode == Mode::Guide,
    )));
    let has_overlay = overlay.is_some();
    if let Some(h) = overlay {
        presenters = presenters.with(Arc::new(h));
    }
    if args.speak {
        if cfg!(target_os = "macos") {
            presenters = presenters.with(Arc::new(SpeechPresenter::new()));
        } else {
            printer.line("--speak needs macOS; say lines are only printed");
        }
    }
    if mode == Mode::Guide && !has_overlay {
        printer.line("guide mode without --overlay: pointing and drawing will only be printed");
    }
    let presenter: Arc<dyn Presenter> = Arc::new(presenters);

    let grabber = wiring::grabber(&args.frames, args.capture)?;
    let display = grabber.display();
    let grabber_name = grabber.name().to_owned();
    let (ring, capturer) = wiring::start_capture(grabber, clock);
    printer.line(&format!(
        "capture: {grabber_name}, {:.0}x{:.0} pt @{}x",
        display.width_pt, display.height_pt, display.scale
    ));

    let parts = wiring::sink(mode, live, target.as_ref(), clock, &stop)?;
    if let Some(t) = &target {
        printer.line(&format!("target app: {} (pid {})", t.name, t.pid));
    }
    let gate = wiring::gate(mode, live, args.no_confirm, Arc::clone(&decider));

    let feed: Arc<dyn FrameFeed> = ring;
    let mut deps = BrainDeps::new(provider, Arc::clone(&feed), parts.sink, gate);
    deps.decider = Some(Arc::clone(&decider));
    deps.clock = clock;
    deps.stop = stop.clone();
    deps.interrupt = interrupt;
    deps.presenter = presenter;
    deps.log = log;
    deps.elements = parts.elements.map(|e| e as Arc<dyn ElementSource>);
    deps.activity = Some(arbiter as Arc<dyn vsa_types::Activity>);
    deps.cursor = Some(Arc::new(vsa_macos::cursor_position));
    deps.frontmost_app = Some(Arc::new(|| vsa_macos::frontmost_app().map(|a| a.name)));
    let cfg = BrainConfig {
        mode,
        live,
        ..BrainConfig::default()
    };
    let mut session = Session {
        brain: Brain::new(deps, cfg),
        feed,
        printer,
        clock,
        stop: stop.clone(),
        last_scroll: None,
    };

    spawn_ctrl_c(stop.clone(), printer);

    let code = match source {
        InputSource::Text(text) => text_once(&mut session, &text).await,
        InputSource::Microphone => {
            let mic = vsa_macos::MicSource::new().map_err(|e| format!("microphone: {e}"))?;
            voice_session(&mut session, Box::new(mic), stt, decider).await?
        }
        InputSource::WavFile(path) => {
            let wav = WavFileSource::new(path);
            voice_session(&mut session, Box::new(wav), stt, decider).await?
        }
    };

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
    println!("\n{cap}");
    println!("log: {}", log_path.display());
    drop(capturer);
    Ok(code)
}

async fn text_once(session: &mut Session, text: &str) -> u8 {
    let printer = session.printer;
    let fut = match session.start(text, false).await {
        Ok(f) => f,
        Err(msg) => {
            printer.line(&format!("cannot run that now: {msg}"));
            return EXIT_ERROR;
        }
    };
    let result = fut.await;
    report(&printer, &result);
    exit_code(result.status)
}

/// Wait until the stop flag is triggered.
async fn stopped(stop: &StopFlag) {
    while !stop.is_stopped() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn voice_session(
    session: &mut Session,
    source: Box<dyn AudioSource>,
    stt: Option<Arc<dyn Stt>>,
    decider: Arc<dyn Decider>,
) -> Result<u8, String> {
    let stt = stt.ok_or("voice input needs --stt SPEC")?;
    let name = source.name().to_owned();
    let audio = source.start().map_err(|e| format!("audio: {e}"))?;
    let (tx, mut rx) = mpsc::channel(32);
    let pipeline = VoicePipeline::new(Arc::clone(&stt), Some(decider), VoiceConfig::default());
    let task = tokio::spawn(pipeline.run(audio, tx));
    let printer = session.printer;
    printer.line(&format!("listening: {name} -> {}", stt.name()));

    let stop = session.stop.clone();
    let inbox: Inbox = session.brain.inbox();
    let mut st = VoiceState::default();
    let mut last: Option<u8> = None;
    loop {
        let ev = tokio::select! {
            ev = rx.recv() => ev,
            () = stopped(&stop) => break,
        };
        let Some(ev) = ev else { break };
        printer.line(&voice_line(&ev));
        let VoiceAction::Start { text, from_partial } = voice_action(&ev, false, &mut st) else {
            continue;
        };
        let mut fut = match session.start(&text, from_partial).await {
            Ok(f) => f,
            Err(msg) => {
                printer.line(&format!("cannot run that now: {msg}"));
                last = Some(EXIT_ERROR);
                continue;
            }
        };
        let mut open = true;
        let result = loop {
            tokio::select! {
                r = &mut fut => break r,
                ev = rx.recv(), if open => match ev {
                    Some(ev) => {
                        printer.line(&voice_line(&ev));
                        if let VoiceAction::Inbox(t) = voice_action(&ev, true, &mut st) {
                            inbox.push(t);
                        }
                    }
                    None => open = false,
                },
            }
        };
        drop(fut);
        report(&printer, &result);
        last = Some(exit_code(result.status));
        if !open || result.status == RunStatus::Stopped {
            break;
        }
    }
    task.abort();
    if session.stop.is_stopped() {
        return Ok(EXIT_STOPPED);
    }
    Ok(last.unwrap_or_else(|| {
        printer.line("no request addressed to the agent was heard");
        EXIT_ERROR
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes() {
        let table = [
            (RunStatus::Done, 0),
            (RunStatus::Asked, 2),
            (RunStatus::Unverified, 2),
            (RunStatus::Stopped, 3),
            (RunStatus::Error, 1),
            (RunStatus::MaxTurns, 1),
            (RunStatus::Timeout, 1),
        ];
        for (status, code) in table {
            assert_eq!(exit_code(status), code, "{status}");
        }
    }

    #[test]
    fn acting_modes_warn_and_need_yes() {
        assert!(
            acting_warning(Mode::Drive, true, None)
                .expect("drive warns")
                .contains("real pointer")
        );
        assert!(
            acting_warning(Mode::Background, true, Some("Notes"))
                .expect("background warns")
                .contains("Notes")
        );
        assert!(acting_warning(Mode::Drive, false, None).is_none());
        assert!(acting_warning(Mode::Background, false, Some("Notes")).is_none());
        assert!(acting_warning(Mode::Guide, true, None).is_none());
        assert!(is_yes("yes\n"));
        assert!(is_yes(" YES "));
        for no in ["y", "", "no", "yes please"] {
            assert!(!is_yes(no), "{no}");
        }
    }

    fn intent(t: &str) -> VoiceEvent {
        VoiceEvent::Intent {
            text: t.into(),
            probability: 0.9,
        }
    }
    fn fin(t: &str) -> VoiceEvent {
        VoiceEvent::Final { text: t.into() }
    }

    #[test]
    fn intent_starts_a_task_and_its_final_goes_to_the_inbox() {
        let mut st = VoiceState::default();
        assert_eq!(
            voice_action(&intent("open the downloads folder and"), false, &mut st),
            VoiceAction::Start {
                text: "open the downloads folder and".into(),
                from_partial: true
            }
        );
        assert!(st.awaiting_final);
        assert_eq!(
            voice_action(&fin("open the downloads folder and sort it"), true, &mut st),
            VoiceAction::Inbox("open the downloads folder and sort it".into())
        );
        assert!(!st.awaiting_final);
    }

    #[test]
    fn a_late_final_for_a_finished_task_is_not_run_twice() {
        let mut st = VoiceState::default();
        let _ = voice_action(
            &intent("please write an email to Anna about lunch"),
            false,
            &mut st,
        );
        assert_eq!(
            voice_action(
                &fin("please write an email to Anna about lunch"),
                false,
                &mut st
            ),
            VoiceAction::Show
        );
        // The next utterance starts normally.
        assert_eq!(
            voice_action(&fin("scroll down"), false, &mut st),
            VoiceAction::Start {
                text: "scroll down".into(),
                from_partial: false
            }
        );
    }

    #[test]
    fn while_running_new_speech_goes_to_the_inbox() {
        let mut st = VoiceState::default();
        assert_eq!(
            voice_action(&intent("and also check my calendar today"), true, &mut st),
            VoiceAction::Show
        );
        assert_eq!(
            voice_action(&fin("and also check my calendar today"), true, &mut st),
            VoiceAction::Inbox("and also check my calendar today".into())
        );
    }

    #[test]
    fn instant_commands_wait_for_the_final() {
        let mut st = VoiceState::default();
        assert_eq!(
            voice_action(&intent("scroll down a lot"), false, &mut st),
            VoiceAction::Show
        );
        assert!(!st.awaiting_final);
        assert_eq!(
            voice_action(
                &VoiceEvent::Partial {
                    text: "scroll".into()
                },
                false,
                &mut st
            ),
            VoiceAction::Show
        );
        assert_eq!(
            voice_action(
                &VoiceEvent::Ignored {
                    text: "hmm".into(),
                    reason: "not addressed".into()
                },
                false,
                &mut st
            ),
            VoiceAction::Show
        );
    }
}
