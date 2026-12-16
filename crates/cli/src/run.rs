//! `vsa run`: the exit codes and terminal lines of a run, the typed and
//! spoken ways to run a task, and the entry point that builds a
//! [`Session`] and runs it. Runs on the worker thread (see `threads.rs`);
//! the main thread services macOS meanwhile.

use vsa_overlay::OverlayHandle;
use vsa_runtime::{InvalidatorSlot, RunResult, RunStatus, Runtime, VoiceNotice, timing_table};
use vsa_types::{Autonomy, Mode, StopKey, VoiceEvent};
use vsa_voice::MuteGate;

use crate::args::{InputSource, RunArgs};
use crate::session::Session;
use crate::term::{Printer, errln, shown};

/// Exit codes.
pub const EXIT_DONE: u8 = 0;
pub const EXIT_ERROR: u8 = 1;
pub const EXIT_UNFINISHED: u8 = 2;
pub const EXIT_STOPPED: u8 = 3;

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

/// How the stop key reads in a sentence.
pub fn stop_words(key: StopKey) -> &'static str {
    match key {
        StopKey::EscTwice => "Esc twice",
        StopKey::Esc => "Esc",
    }
}

/// What to say before a live run starts; the user must answer "yes".
pub fn live_warning(
    mode: Mode,
    app: Option<&str>,
    autonomy: Autonomy,
    key: StopKey,
) -> Option<String> {
    let stop = format!(
        "{} stops it (Ctrl-C here too). While a password field or Secure Keyboard Entry hides \
         keys from the {} watch, the agent posts nothing.",
        stop_words(key),
        stop_words(key)
    );
    let how = match autonomy {
        Autonomy::Auto => {
            " It acts without asking (--autonomy auto); your own mouse or keyboard input takes \
             over."
        }
        Autonomy::Ask => " It asks here before risky actions (--autonomy ask).",
    };
    match mode {
        Mode::Drive => Some(format!(
            "LIVE drive mode: the agent will move your real pointer and type on your \
             keyboard into whatever app is in front.{how} {stop}"
        )),
        Mode::Background => Some(format!(
            "LIVE background mode: the agent will press, type and post input inside {} \
             without moving your pointer.{how} {stop}",
            app.map_or_else(
                || "the app in front after the countdown (never this terminal)".to_owned(),
                shown
            )
        )),
        Mode::Guide => None,
    }
}

/// The header's description of what reaches the OS.
pub fn mode_line(mode: Mode, live: bool, autonomy: Autonomy) -> String {
    if live && mode != Mode::Guide {
        format!("mode {mode}, LIVE (input reaches your apps), autonomy {autonomy}")
    } else if mode == Mode::Guide {
        "mode guide (only points and draws; never acts)".to_owned()
    } else {
        format!(
            "mode {mode}, dry run (nothing reaches the OS; add --live to act), autonomy {autonomy}"
        )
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
    let session = match Session::build(args, source, overlay, slot).await {
        Ok(s) => s,
        Err(msg) => {
            errln!("vsa: {}", shown(&msg));
            return EXIT_ERROR;
        }
    };
    match session.run().await {
        Ok(code) => code,
        Err(msg) => {
            errln!("vsa: {}", shown(&msg));
            EXIT_ERROR
        }
    }
}

/// One typed task.
pub async fn text_once(rt: &Runtime, printer: &Printer, text: &str) -> RunStatus {
    printer.line(&format!("task: {}", shown(text)));
    if rt.is_instant(text) {
        printer.line("instant command: runs without the model");
    }
    let result = rt.run(text).await;
    report(printer, &result);
    result.status
}

/// What to print when the audio stream ended: the microphone ends only on
/// a stop, so an end without one means it failed (the input device went
/// away, or restarting after a device change kept failing).
pub fn audio_end_line(microphone: bool, stopped: bool) -> Option<&'static str> {
    (microphone && !stopped).then_some(
        "the microphone stopped: the input device went away or could not be restarted after \
         a change (check the input device in System Settings > Sound)",
    )
}

/// A voice session: route what is heard to the runtime until the audio
/// ends.
pub async fn voice(
    rt: &Runtime,
    printer: &Printer,
    audio: vsa_types::AudioStream,
    name: &str,
    mute: MuteGate,
    microphone: bool,
) -> Result<Option<RunStatus>, String> {
    printer.line(&format!("listening: {name}"));
    let last = rt
        .run_voice(audio, mute, |n| match n {
            VoiceNotice::Heard(ev) => printer.line(&voice_line(ev)),
            VoiceNotice::Started { text, from_partial } => {
                let early = if from_partial { " (early)" } else { "" };
                printer.line(&format!("task{early}: {}", shown(text)));
            }
            VoiceNotice::Finished(r) => report(printer, r),
        })
        .await
        .map_err(|e| e.to_string())?;
    let stopped = rt.stop_handle().flag().is_stopped();
    if let Some(line) = audio_end_line(microphone, stopped) {
        printer.line(line);
    }
    if last.is_none() {
        printer.line("no request addressed to the agent was heard");
    }
    Ok(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_microphone_that_ends_without_a_stop_is_reported() {
        assert!(audio_end_line(true, false).is_some_and(|l| l.contains("microphone stopped")));
        assert_eq!(audio_end_line(true, true), None);
        assert_eq!(audio_end_line(false, false), None, "a WAV file just ends");
    }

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
    fn live_runs_warn_and_say_the_default_target_is_never_this_terminal() {
        let (auto, twice) = (Autonomy::Auto, StopKey::EscTwice);
        let drive = live_warning(Mode::Drive, None, auto, twice).expect("drive warns");
        assert!(drive.contains("real pointer"), "{drive}");
        assert!(drive.contains("without asking") && drive.contains("takes over"));
        assert!(drive.contains("Esc twice stops it"), "{drive}");
        let bg = live_warning(Mode::Background, Some("No\u{1b}tes"), auto, twice).expect("warns");
        assert!(bg.contains("No\\u{1b}tes"), "{bg}");
        let default =
            live_warning(Mode::Background, None, Autonomy::Ask, StopKey::Esc).expect("warns");
        assert!(default.contains("never this terminal"), "{default}");
        assert!(default.contains("posts nothing"), "{default}");
        assert!(default.contains("asks here") && default.contains("Esc stops it"));
        assert!(live_warning(Mode::Guide, None, auto, twice).is_none());
    }

    #[test]
    fn header_says_what_reaches_the_os() {
        let a = Autonomy::Auto;
        assert!(mode_line(Mode::Drive, false, a).contains("dry run"));
        assert!(mode_line(Mode::Background, false, a).contains("mode background, dry run"));
        assert!(mode_line(Mode::Drive, true, a).contains("LIVE"));
        assert!(mode_line(Mode::Drive, true, Autonomy::Ask).contains("autonomy ask"));
        assert!(mode_line(Mode::Guide, false, a).contains("never acts"));
        assert!(mode_line(Mode::Guide, true, a).contains("never acts"));
    }
}
