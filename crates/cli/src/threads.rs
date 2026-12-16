//! `vsa run` と `vsa capture` に共通のスレッドのモデル: 非同期の処理は、必ず専用の
//! tokio ランタイムを持つワーカースレッドで動く。メインスレッドは、overlay の
//! AppKit ループ(`--overlay`)か、キーボードレイアウトの表と実行中のアプリの一覧を
//! 最新に保つ `vsa_macos::run_main_queue` を動かす。ワーカーは、完了を報告する前に、
//! すべての入力バックエンドを drop する。そのため、drop されるときもメインスレッドは
//! まだキューを処理している。
//!
//! ワーカーは、panic を含めどんな終わり方でも完了を報告する。そのため、panic で
//! メインループ(と overlay)が動き続けたままになることはない。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::runtime::Runtime;
use vsa_overlay::OverlayApp;

use crate::run::EXIT_ERROR;
use crate::term::errln;

/// shutdown がブロッキングタスクを待つ時間。
const SHUTDOWN_WAIT: Duration = Duration::from_millis(200);

/// ランタイムを作って `f` を実行し、固まった読み取りを待たずに shutdown する。
pub fn with_runtime(f: impl FnOnce(&Runtime) -> u8) -> u8 {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => {
            let code = f(&rt);
            rt.shutdown_timeout(SHUTDOWN_WAIT);
            code
        }
        Err(e) => {
            errln!("vsa: cannot start the async runtime: {e}");
            EXIT_ERROR
        }
    }
}

/// drop されたときに、完了フラグを立て、「作業が終わった」コールバックを実行する。
/// 作業が正常に終わったときと、panic の巻き戻しがそこを通るときの両方。
struct Done<F: FnOnce()> {
    flag: Arc<AtomicBool>,
    on_done: Option<F>,
}

impl<F: FnOnce()> Drop for Done<F> {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::SeqCst);
        if let Some(f) = self.on_done.take() {
            f();
        }
    }
}

/// ワーカースレッドで `work` を実行し、作業が終わるまで、メインスレッドで `app`
/// (またはメインキュー)を動かす。`on_done` は、作業の直後にワーカー上で実行され、
/// panic したときも実行される(overlay の終了)。panic したワーカーは、エラーとして
/// 扱う。
pub fn on_worker(
    app: Option<OverlayApp>,
    work: impl FnOnce() -> u8 + Send + 'static,
    on_done: impl FnOnce() + Send + 'static,
) -> u8 {
    vsa_macos::warm_keyboard_layout();
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let worker = std::thread::Builder::new()
        .name("vsa-agent".into())
        .spawn(move || {
            let _done = Done {
                flag,
                on_done: Some(on_done),
            };
            work()
        });
    let worker = match worker {
        Ok(w) => w,
        Err(e) => {
            errln!("vsa: cannot start the agent thread: {e}");
            return EXIT_ERROR;
        }
    };
    let until = || done.load(Ordering::SeqCst);
    if let Some(app) = app
        && let Err(e) = app.run()
    {
        errln!("vsa: overlay stopped: {e}");
    }
    // overlay がない場合(または早く止まった場合)は、作業が終わるまでメインキューを
    // 処理する。
    vsa_macos::run_main_queue(until);
    worker.join().unwrap_or(EXIT_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_that_returns_reports_its_code_and_runs_on_done() {
        let called = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&called);
        let code = on_worker(None, || 2, move || c.store(true, Ordering::SeqCst));
        assert_eq!(code, 2);
        assert!(called.load(Ordering::SeqCst));
    }

    #[test]
    fn a_panicking_worker_ends_the_main_loop_and_runs_on_done() {
        let called = Arc::new(AtomicBool::new(false));
        let c = Arc::clone(&called);
        // そもそも返ってくるのは、panic しても完了が報告されるからである。
        let code = on_worker(
            None,
            || std::panic::panic_any("worker failed"),
            move || c.store(true, Ordering::SeqCst),
        );
        assert_eq!(code, EXIT_ERROR);
        assert!(called.load(Ordering::SeqCst));
    }
}
