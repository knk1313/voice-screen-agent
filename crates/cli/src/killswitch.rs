//! Everything that stops the agent from outside the run: signals, a panic,
//! a lost input tap, and Secure Input.
//!
//! Ctrl-C, SIGTERM and SIGHUP trigger the [`StopFlag`] and give the run
//! [`GRACE`] to unwind (it releases held input itself). If it has not
//! finished by then, or on a second signal, the shared input handle posts
//! the releases and the process exits with code 3. SIGQUIT and Ctrl-Z
//! (SIGTSTP) stop the run and release held input at once, then take their
//! default action (quit, suspend): the process never quits or sleeps with
//! keys or a button down.
//!
//! While a live run acts, [`can_act`] refuses input whenever the kill
//! switch cannot see the keyboard (Secure Input, a dead tap).

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use vsa_macos::InputTap;
use vsa_overlay::OverlayHandle;
use vsa_types::StopFlag;

use crate::input::SharedInput;
use crate::run::EXIT_STOPPED;
use crate::term::Printer;

/// How long a signalled run may take to release its input and end.
pub const GRACE: Duration = Duration::from_secs(2);
/// How long the releases may wait for the backend to be free before they
/// go out through a fresh one. Covers one wait for the main thread (an
/// input-source switch waits up to 500 ms).
const RELEASE_WAIT: Duration = Duration::from_millis(800);

/// The signals the kill switch handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sig {
    Interrupt,
    Terminate,
    Hangup,
    Quit,
    Suspend,
}

impl Sig {
    pub fn name(self) -> &'static str {
        match self {
            Self::Interrupt => "Ctrl-C",
            Self::Terminate => "SIGTERM",
            Self::Hangup => "SIGHUP",
            Self::Quit => "SIGQUIT",
            Self::Suspend => "Ctrl-Z",
        }
    }

    /// Release at once and then take the signal's default action, instead
    /// of giving the run its grace period.
    pub fn acts_at_once(self) -> bool {
        matches!(self, Self::Quit | Self::Suspend)
    }
}

/// Wait for the next handled signal.
#[cfg(unix)]
struct Signals {
    term: Option<tokio::signal::unix::Signal>,
    hup: Option<tokio::signal::unix::Signal>,
    quit: Option<tokio::signal::unix::Signal>,
    tstp: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl Signals {
    fn new() -> Self {
        use tokio::signal::unix::{SignalKind, signal};
        Self {
            term: signal(SignalKind::terminate()).ok(),
            hup: signal(SignalKind::hangup()).ok(),
            quit: signal(SignalKind::quit()).ok(),
            tstp: signal(SignalKind::from_raw(libc::SIGTSTP)).ok(),
        }
    }

    async fn next(&mut self) -> Sig {
        async fn recv(s: &mut Option<tokio::signal::unix::Signal>) {
            match s {
                Some(s) => {
                    s.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        }
        tokio::select! {
            r = tokio::signal::ctrl_c() => match r {
                Ok(()) => Sig::Interrupt,
                Err(_) => std::future::pending().await,
            },
            () = recv(&mut self.term) => Sig::Terminate,
            () = recv(&mut self.hup) => Sig::Hangup,
            () = recv(&mut self.quit) => Sig::Quit,
            () = recv(&mut self.tstp) => Sig::Suspend,
        }
    }
}

#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    fn new() -> Self {
        Self
    }

    async fn next(&mut self) -> Sig {
        match tokio::signal::ctrl_c().await {
            Ok(()) => Sig::Interrupt,
            Err(_) => std::future::pending().await,
        }
    }
}

/// Take the default action of `sig` now (quit for SIGQUIT, suspend for
/// SIGTSTP). Returns when the default action returns (after a suspend,
/// when the process is continued).
#[cfg(unix)]
fn default_action(sig: Sig) {
    let raw = match sig {
        Sig::Quit => libc::SIGQUIT,
        Sig::Suspend => libc::SIGTSTP,
        _ => return,
    };
    // SAFETY: `signal` and `raise` only take integers. Resetting the
    // disposition to SIG_DFL replaces tokio's handler for this one signal,
    // which the process does not need any more (the run is stopped and the
    // input released); `raise` then delivers it to this thread.
    unsafe {
        libc::signal(raw, libc::SIG_DFL);
        libc::raise(raw);
    }
}

#[cfg(not(unix))]
fn default_action(_sig: Sig) {}

/// How long the overlay gets to close its windows before Ctrl-Z suspends
/// the process (a suspended process cannot take them down).
const OVERLAY_CLOSE: Duration = Duration::from_millis(150);

/// Watch for signals until the returned task is aborted (when the run has
/// ended normally). `overlay`, when shown, is closed before a suspend.
pub fn watch_signals(
    stop: StopFlag,
    input: SharedInput,
    printer: Printer,
    overlay: Option<OverlayHandle>,
) -> JoinHandle<()> {
    let mut signals = Signals::new();
    tokio::spawn(async move {
        let first = signals.next().await;
        stop.trigger(first.name());
        if first.acts_at_once() {
            match first {
                // Quitting: drop the backend, which also gives the keyboard
                // input source back (a `type` may have switched it).
                Sig::Quit => input.shutdown(RELEASE_WAIT),
                _ => {
                    input.release_all(RELEASE_WAIT);
                }
            }
            printer.line(&format!(
                "{}: the run is stopped and held input released",
                first.name()
            ));
            if let (Sig::Suspend, Some(o)) = (first, &overlay) {
                // A suspended overlay stays on screen, frozen.
                o.quit();
                tokio::time::sleep(OVERLAY_CLOSE).await;
            }
            default_action(first);
        } else {
            printer.line(&format!(
                "stopping ({}); releasing held input. Ctrl-C again quits at once.",
                first.name()
            ));
        }
        tokio::select! {
            () = tokio::time::sleep(GRACE) => {}
            _ = signals.next() => {}
        }
        input.shutdown(RELEASE_WAIT);
        printer.line("released held input; exiting");
        std::process::exit(i32::from(EXIT_STOPPED));
    })
}

/// Printed when the keyboard input source could not be given back after
/// typed text.
pub const RESTORE_FAILED_LINE: &str = "could not give your input source back after typing: \
     check the input menu (it may still be on ABC)";

/// Print [`RESTORE_FAILED_LINE`] the first time a restore failed (once per
/// process).
pub fn report_restore_failure(printer: &Printer) {
    static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if vsa_macos::take_restore_failure()
        && !REPORTED.swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        printer.line(RESTORE_FAILED_LINE);
    }
}

/// On a panic anywhere: trigger the stop flag and release held input, then
/// print the panic as usual.
pub fn install_panic_hook(stop: StopFlag, input: SharedInput) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        stop.trigger("internal error (panic)");
        input.release_all(RELEASE_WAIT);
        previous(info);
    }));
}

/// Start the input tap behind the kill switch. A tap that dies later
/// triggers the stop flag with the reason.
pub fn start_tap(
    on_input: Box<dyn Fn(vsa_types::ObservedInput) + Send>,
    stop: &StopFlag,
) -> Result<InputTap, String> {
    let stop = stop.clone();
    InputTap::start_with_lost(
        on_input,
        Box::new(move |why| stop.trigger(&format!("input tap lost ({why}): no kill switch"))),
    )
    .map_err(|e| e.to_string())
}

/// Whether a dry run starts the input tap: only when Input Monitoring is
/// already granted, so a first dry run does not make macOS ask for it. A
/// run that acts always starts it (and refuses to act without it).
pub fn wants_tap(acts: bool, input_monitoring: Option<bool>) -> bool {
    acts || input_monitoring == Some(true)
}

/// The rule behind `BrainDeps::can_act`: no kill switch, no acting.
pub fn can_act(secure_input: bool, tap_alive: bool) -> Result<(), String> {
    if !tap_alive {
        Err("the input tap stopped, so there is no kill switch".to_owned())
    } else if secure_input {
        Err(
            "Secure Input hides keys from the kill switch (a password field or Secure Keyboard \
             Entry has focus)"
                .to_owned(),
        )
    } else {
        Ok(())
    }
}

/// The check the brain runs before each command that posts input.
pub fn can_act_now(tap: Arc<InputTap>) -> vsa_brain::CanActFn {
    Arc::new(move || can_act(vsa_macos::secure_input_active(), tap.is_alive()))
}

/// What changed between two looks at the kill switch's health.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Same,
    SecureInputOn,
    SecureInputOff,
    TapDead,
}

/// Compare one look with the last. A dead tap wins.
pub fn health_change(was_secure: bool, secure: bool, tap_alive: bool) -> Health {
    match (tap_alive, was_secure, secure) {
        (false, _, _) => Health::TapDead,
        (true, false, true) => Health::SecureInputOn,
        (true, true, false) => Health::SecureInputOff,
        _ => Health::Same,
    }
}

/// While a live run acts: once a second, say when Secure Input hides keys
/// from the tap (the agent does not act meanwhile, see [`can_act`]), and
/// stop when the tap is gone.
pub fn watch_health(tap: Arc<InputTap>, stop: StopFlag, printer: Printer) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut secure = false;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            report_restore_failure(&printer);
            let now_secure = vsa_macos::secure_input_active();
            match health_change(secure, now_secure, tap.is_alive()) {
                Health::TapDead => {
                    stop.trigger("the input tap stopped: no kill switch");
                    printer.line("the input tap stopped: stopping (no kill switch, no acting)");
                    return;
                }
                Health::SecureInputOn => printer.line(
                    "Secure Input is on (a password field or Secure Keyboard Entry): macOS hides \
                     keys from the kill switch, so the agent will not post input until it is \
                     off. Ctrl-C in this terminal still stops it.",
                ),
                Health::SecureInputOff => {
                    printer.line("Secure Input is off again: Esc twice stops the agent.");
                }
                Health::Same => {}
            }
            secure = now_secure;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_changes() {
        assert_eq!(health_change(false, false, true), Health::Same);
        assert_eq!(health_change(false, true, true), Health::SecureInputOn);
        assert_eq!(health_change(true, true, true), Health::Same);
        assert_eq!(health_change(true, false, true), Health::SecureInputOff);
        assert_eq!(health_change(false, false, false), Health::TapDead);
        assert_eq!(health_change(true, true, false), Health::TapDead);
    }

    #[test]
    fn the_agent_may_not_act_under_secure_input_or_without_the_tap() {
        assert_eq!(can_act(false, true), Ok(()));
        let secure = can_act(true, true).unwrap_err();
        assert!(secure.contains("Secure Input"), "{secure}");
        let dead = can_act(false, false).unwrap_err();
        assert!(dead.contains("kill switch"), "{dead}");
        assert!(can_act(true, false).is_err());
    }

    #[test]
    fn quit_and_suspend_release_at_once_the_others_wait() {
        for s in [Sig::Quit, Sig::Suspend] {
            assert!(s.acts_at_once(), "{s:?}");
        }
        for s in [Sig::Interrupt, Sig::Terminate, Sig::Hangup] {
            assert!(!s.acts_at_once(), "{s:?}");
        }
        assert_eq!(Sig::Suspend.name(), "Ctrl-Z");
    }

    #[test]
    fn dry_runs_start_the_tap_only_when_input_monitoring_is_granted() {
        assert!(wants_tap(true, None));
        assert!(wants_tap(true, Some(false)));
        assert!(wants_tap(false, Some(true)));
        assert!(!wants_tap(false, None));
        assert!(!wants_tap(false, Some(false)));
    }

    #[test]
    fn tap_start_fails_clearly_off_macos() {
        if cfg!(target_os = "macos") {
            return;
        }
        let Err(err) = start_tap(Box::new(|_| {}), &StopFlag::new()) else {
            panic!("no tap here");
        };
        assert!(!err.is_empty());
    }
}
