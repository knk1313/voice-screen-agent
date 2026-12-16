//! macOS の実装。FFI の呼び出しはすべて小さな関数に収め、`// SAFETY:` の注記を付ける。
//! OS なしで判断できることはすべて、クレートのプラットフォーム非依存のモジュールに
//! ある。

mod apps;
mod displays;
mod input;
mod layout;
mod mic;
mod sck;
mod tap;

pub use apps::{
    activate_app, find_app, frontmost_app, frontmost_app_excluding, frontmost_app_label,
    host_terminal, on_screen_windows, permissions, request_accessibility, request_input_monitoring,
    request_microphone, request_screen_recording, running_app_bundle, screen_recording_allowed,
    secure_input_active,
};
pub use displays::{cursor_position, displays};
pub use input::CgEventBackend;
pub use layout::warm_keyboard_layout;
pub use mic::MicSource;
pub use sck::ScreenshotGrabber;
pub use tap::InputTap;

use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFRunLoop, CFRunLoopRunResult, kCFRunLoopDefaultMode};

use crate::handoff::Handoff;

/// [`run_main_queue`] でメインの run loop を回す1スライス。`until` を確認する頻度。
const MAIN_SLICE_S: f64 = 0.1;

/// このプロセスでの最初の呼び出しからの、単調増加する秒数。
pub(crate) fn mono_now() -> f64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// プロセスのメインスレッドなら true。
pub(crate) fn is_main_thread() -> bool {
    unsafe extern "C" {
        fn pthread_main_np() -> std::ffi::c_int;
    }
    // SAFETY: pthread_main_np は引数を取らず、スレッドの状態を読むだけである。
    unsafe { pthread_main_np() == 1 }
}

/// `f` をメインスレッドで実行し、その結果を返す。すでにメインスレッドなら直接、
/// そうでなければメインの dispatch queue を通し、最大 `timeout` だけ待つ。メイン
/// スレッドが時間内に処理しなかった場合(それが [`run_main_queue`] やオーバーレイの
/// ループを回していない)は `None`。遅れた `f` は後で実行されるが、その結果は
/// 捨てられる。
pub(crate) fn on_main<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if is_main_thread() {
        return Some(f());
    }
    let (tx, rx) = mpsc::sync_channel::<T>(1);
    DispatchQueue::main().exec_async(move || {
        let _ = tx.send(autoreleasepool(|_| f()));
    });
    rx.recv_timeout(timeout).ok()
}

/// [`on_main`] と同じだが、遅れた `f` は決して実行されない。待ちがタイムアウトした時点で
/// ジョブは取り消される。入力ソースの切り替えのように、効果を誰かが元に戻さなければ
/// ならないジョブ向け。
pub(crate) fn on_main_unless_late<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if is_main_thread() {
        return Some(f());
    }
    let handoff = Arc::new(Handoff::<T>::default());
    let job = Arc::clone(&handoff);
    // ジョブの中に panic するものはない。dispatch は `extern "C"` の trampoline を
    // 通して呼ぶため。
    DispatchQueue::main().exec_async(move || {
        autoreleasepool(|_| job.run(f));
    });
    handoff.wait(timeout)
}

/// [`crate::run_main_queue`] を参照。
pub fn run_main_queue(until: impl Fn() -> bool) {
    if !is_main_thread() {
        while !until() {
            std::thread::sleep(Duration::from_millis(50));
        }
        return;
    }
    layout::warm_keyboard_layout();
    // SAFETY: kCFRunLoopDefaultMode は CoreFoundation がエクスポートする定数の CFString で、
    // プロセスが生きている間ずっと有効である。
    let mode = unsafe { kCFRunLoopDefaultMode };
    while !until() {
        // メインの run loop の default モードは、常にメインの dispatch queue を含む。
        // そのため、これで `DispatchQueue::main()` の処理と、run loop の source
        // (通知)を1スライス分サービスする。
        let result = autoreleasepool(|_| CFRunLoop::run_in_mode(mode, MAIN_SLICE_S, false));
        if result == CFRunLoopRunResult::Finished {
            // このモードで実行するものがない(メインスレッドでは起きないはず)。
            // 空回りしないようにする。
            std::thread::sleep(Duration::from_secs_f64(MAIN_SLICE_S));
        }
    }
}
