//! Everything that stops the agent from outside the run: Ctrl-C, SIGTERM
//! and SIGHUP, a panic, a lost input tap, and the Secure Input warning.
//!
//! A signal triggers the [`StopFlag`] and gives the run [`GRACE`] to unwind
//! (it releases held input itself). If it has not finished by then, or on a
//! second signal, the shared input handle posts the releases and the process
//! exits with code 3. It never exits with keys or a button down.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use vsa_macos::InputTap;
use vsa_types::StopFlag;

use crate::input::SharedInput;
use crate::run::EXIT_STOPPED;
use crate::term::Printer;

/// How long a signalled run may take to release its input and end.
pub const GRACE: Duration = Duration::from_secs(2);
/// How long the releases may wait for the backend to be free.
const RELEASE_WAIT: Duration = Duration::from_millis(200);

/// Wait for the next Ctrl-C, SIGTERM or SIGHUP; its name.
#[cfg(unix)]
struct Signals {
    term: Option<tokio::signal::unix::Signal>,
    hup: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl Signals {
    fn new() -> Self {
        use tokio::signal::unix::{SignalKind, signal};
        Self {
            term: signal(SignalKind::terminate()).ok(),
            hup: signal(SignalKind::hangup()).ok(),
        }
    }

    async fn next(&mut self) -> &'static str {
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
                Ok(()) => "Ctrl-C",
                Err(_) => std::future::pending().await,
            },
            () = recv(&mut self.term) => "SIGTERM",
            () = recv(&mut self.hup) => "SIGHUP",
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

    async fn next(&mut self) -> &'static str {
        match tokio::signal::ctrl_c().await {
            Ok(()) => "Ctrl-C",
            Err(_) => std::future::pending().await,
        }
    }
}

/// Watch for signals until the returned task is aborted (when the run has
/// ended normally).
pub fn watch_signals(stop: StopFlag, input: SharedInput, printer: Printer) -> JoinHandle<()> {
    let mut signals = Signals::new();
    tokio::spawn(async move {
        let first = signals.next().await;
        stop.trigger(first);
        printer.line(&format!(
            "stopping ({first}); releasing held input. Ctrl-C again quits at once."
        ));
        tokio::select! {
            () = tokio::time::sleep(GRACE) => {}
            _ = signals.next() => {}
        }
        input.shutdown(RELEASE_WAIT);
        printer.line("released held input; exiting");
        std::process::exit(i32::from(EXIT_STOPPED));
    })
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
/// from the tap, and stop when the tap is gone.
pub fn watch_health(tap: Arc<InputTap>, stop: StopFlag, printer: Printer) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut secure = false;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let now_secure = vsa_macos::secure_input_active();
            match health_change(secure, now_secure, tap.is_alive()) {
                Health::TapDead => {
                    stop.trigger("the input tap stopped: no kill switch");
                    printer.line("the input tap stopped: stopping (no kill switch, no acting)");
                    return;
                }
                Health::SecureInputOn => printer.line(
                    "Secure Input is on (a password field or Secure Keyboard Entry): macOS hides \
                     keys from the kill switch, so Esc twice cannot stop the agent now. Ctrl-C \
                     in this terminal still can.",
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
    fn s_h4_health_changes() {
        assert_eq!(health_change(false, false, true), Health::Same);
        assert_eq!(health_change(false, true, true), Health::SecureInputOn);
        assert_eq!(health_change(true, true, true), Health::Same);
        assert_eq!(health_change(true, false, true), Health::SecureInputOff);
        assert_eq!(health_change(false, false, false), Health::TapDead);
        assert_eq!(health_change(true, true, false), Health::TapDead);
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
