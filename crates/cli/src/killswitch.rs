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
//! The input tap, the Secure Input rule and the health watch live in
//! `vsa_runtime::killswitch`.

use std::time::Duration;

use crate::run::EXIT_STOPPED;
use crate::term::Printer;
use tokio::task::JoinHandle;
use vsa_overlay::OverlayHandle;
use vsa_runtime::{SharedInput, StopHandle};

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
    stop: StopHandle,
    input: SharedInput,
    printer: Printer,
    overlay: Option<OverlayHandle>,
) -> JoinHandle<()> {
    let mut signals = Signals::new();
    tokio::spawn(async move {
        let first = signals.next().await;
        stop.stop(first.name());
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
pub fn install_panic_hook(stop: StopHandle, input: SharedInput) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        stop.stop("internal error (panic)");
        input.release_all(RELEASE_WAIT);
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
