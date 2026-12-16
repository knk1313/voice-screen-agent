//! 実行の外からエージェントを止めるものすべて: シグナル、panic、入力 tap の消失、
//! Secure Input。
//!
//! Ctrl-C、SIGTERM、SIGHUP は [`StopFlag`] を立て、実行に巻き戻すための猶予
//! [`GRACE`] を与える(押さえている入力は、実行自身が離す)。それまでに終わらない
//! 場合、または2回目のシグナルが来た場合は、共有の入力ハンドルが release を送り、
//! プロセスはコード 3 で終了する。SIGQUIT と Ctrl-Z(SIGTSTP)は、実行を止めて、
//! 押さえている入力をすぐに離したうえで、デフォルトの動作(終了、一時停止)をとる。
//! プロセスは、キーやボタンを押したままで終了したり眠ったりすることはない。
//!
//! 入力 tap、Secure Input のルール、ヘルスウォッチは、`vsa_runtime::killswitch` にある。

use std::time::Duration;

use crate::run::EXIT_STOPPED;
use crate::term::Printer;
use tokio::task::JoinHandle;
use vsa_overlay::OverlayHandle;
use vsa_runtime::{SharedInput, StopHandle};

/// シグナルを受けた実行が、入力を離して終わるまでにかかってよい時間。
pub const GRACE: Duration = Duration::from_secs(2);
/// release が、バックエンドが空くまで待てる時間。それを過ぎたら、新しい
/// バックエンド経由で送る。メインスレッドを1回待つ分(入力ソースの切り替えは
/// 最大 500 ms 待つ)を見込む。
const RELEASE_WAIT: Duration = Duration::from_millis(800);

/// kill switch が扱うシグナル。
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

    /// 実行に猶予を与えず、すぐに release して、そのシグナルのデフォルトの動作をとる。
    pub fn acts_at_once(self) -> bool {
        matches!(self, Self::Quit | Self::Suspend)
    }
}

/// 次に扱うシグナルを待つ。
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

/// `sig` のデフォルトの動作をすぐにとる(SIGQUIT なら終了、SIGTSTP なら一時停止)。
/// デフォルトの動作が戻ってきたら返る(一時停止のあとは、プロセスが再開されたとき)。
#[cfg(unix)]
fn default_action(sig: Sig) {
    let raw = match sig {
        Sig::Quit => libc::SIGQUIT,
        Sig::Suspend => libc::SIGTSTP,
        _ => return,
    };
    // SAFETY: `signal` と `raise` は整数しか受け取らない。disposition を SIG_DFL に
    // 戻すと、このシグナル1つについて tokio のハンドラが置き換わるが、プロセスは
    // もうそれを必要としない(実行は止まり、入力は離してある)。そのあと `raise` が、
    // このスレッドにシグナルを配送する。
    unsafe {
        libc::signal(raw, libc::SIG_DFL);
        libc::raise(raw);
    }
}

#[cfg(not(unix))]
fn default_action(_sig: Sig) {}

/// Ctrl-Z でプロセスが一時停止するまでに、overlay がウィンドウを閉じるのを待つ時間
/// (一時停止したプロセスは、ウィンドウを閉じられない)。
const OVERLAY_CLOSE: Duration = Duration::from_millis(150);

/// 返されたタスクが abort されるまで(実行が正常に終わったとき)、シグナルを監視する。
/// `overlay` は、表示されていれば、一時停止の前に閉じる。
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
                // 終了: バックエンドを drop する。これはキーボードの入力ソースも元に戻す
                // (`type` が切り替えていることがある)。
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
                // 一時停止した overlay は、凍ったまま画面に残る。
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

/// typed テキストのあとで、キーボードの入力ソースを元に戻せなかったときに出す行。
pub const RESTORE_FAILED_LINE: &str = "could not give your input source back after typing: \
     check the input menu (it may still be on ABC)";

/// 復元に失敗した最初のとき(プロセスごとに1回)、[`RESTORE_FAILED_LINE`] を出す。
pub fn report_restore_failure(printer: &Printer) {
    static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if vsa_macos::take_restore_failure()
        && !REPORTED.swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        printer.line(RESTORE_FAILED_LINE);
    }
}

/// どこかで panic したとき: 停止フラグを立て、押さえている入力を離してから、
/// panic を通常どおり表示する。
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
