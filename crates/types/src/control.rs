//! スレッド間で共有する、stop、interrupt、ユーザー操作のシグナル。
//!
//! 設定も読み取りも、単純なアトミック操作で行う。入力モニターは専用の
//! OS スレッドで動き、async ランタイムなしでエージェントを止められなければ
//! ならない。async のコードは、ポーリングする代わりに、フラグを待つことも
//! できる（[`StopFlag::stopped`]、[`InterruptFlag::wait_set`]）。

use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

/// `is_set` が true を返すまで待つ。`notify.notify_waiters()` で起こされる。
/// 待つ側は、検査する前に登録しておくので、検査と待機の間に起きた
/// 起床を取りこぼすことはない。
async fn wait_until(notify: &Notify, is_set: impl Fn() -> bool) {
    loop {
        let mut notified = pin!(notify.notified());
        notified.as_mut().enable();
        if is_set() {
            return;
        }
        notified.await;
    }
}

/// kill switch。一度作動すると、セッションの間は作動したままになる。
/// そのあとは何も実行せず、押されているキーは離す。
#[derive(Clone, Debug, Default)]
pub struct StopFlag {
    inner: Arc<StopInner>,
}

#[derive(Debug, Default)]
struct StopInner {
    stopped: AtomicBool,
    reason: Mutex<Option<String>>,
    notify: Notify,
}

impl StopFlag {
    pub fn new() -> Self {
        Self::default()
    }

    /// すべてを止める。最初の理由が優先される。
    pub fn trigger(&self, reason: &str) {
        let mut slot = self.inner.reason.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(reason.to_owned());
        }
        self.inner.stopped.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::SeqCst)
    }

    /// フラグが作動すると解決する（すでに作動していれば即座に解決する）。
    /// キャンセルしても安全。待つのをやめるには drop する。
    pub async fn stopped(&self) {
        wait_until(&self.inner.notify, || self.is_stopped()).await;
    }

    pub fn reason(&self) -> Option<String> {
        self.inner
            .reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// 「ユーザーが操作を取り戻した」（または計画が古くなった）。現在のターンは
/// 止まり、ループはユーザーが操作をやめるのを待ってから、計画し直す。
/// [`StopFlag`] と違い、クリアして再利用する。
#[derive(Clone, Debug, Default)]
pub struct InterruptFlag {
    inner: Arc<InterruptInner>,
}

#[derive(Debug, Default)]
struct InterruptInner {
    set: AtomicBool,
    notify: Notify,
}

impl InterruptFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self) {
        self.inner.set.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn clear(&self) {
        self.inner.set.store(false, Ordering::SeqCst);
    }

    pub fn is_set(&self) -> bool {
        self.inner.set.load(Ordering::SeqCst)
    }

    /// フラグが立つと解決する（すでに立っていれば即座に解決する）。待つ側が
    /// 動き出す前に `clear` されると、短時間だけ立ったフラグを見逃すことがある。
    /// 待つ側が見るのは、検査した時点の状態だけだからである。キャンセルしても安全。
    pub async fn wait_set(&self) {
        wait_until(&self.inner.notify, || self.is_set()).await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    KeyDown,
    MouseDown,
    MouseMove,
    MouseDrag,
    Scroll,
}

/// 受信専用のモニターが見た、入力イベント 1 つ。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ObservedInput {
    pub kind: InputKind,
    /// Escape の key-down なら true。
    pub is_escape: bool,
    /// イベントがエージェントのタグを持つ（エージェントが投稿した）なら true。
    pub tagged: bool,
    /// 単調増加の秒数。意味があるのは差だけ。
    pub t: f64,
    /// 割り込みの原因をログに残すための、イベントの出どころ。
    pub detail: InputDetail,
}

/// 入力イベントの出どころ。割り込みの原因を、次の実際の実行のログで確かめるために
/// 記録する。打った文字はわからないようにする(文字のキーのキーコードは持たない)。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputDetail {
    /// イベントの型(`CGEventType` の値)。
    pub event_type: u32,
    /// 文字でないキー(Return、Tab、Esc、矢印、修飾キーなど)のキーコード。
    /// 文字のキーと、キー以外のイベントでは `None`。
    pub named_key: Option<u16>,
    /// 送ったプロセス(`kCGEventSourceUnixProcessID`)。ハードウェアの入力は 0。
    pub source_pid: i64,
    /// イベントソースの状態(`kCGEventSourceStateID`)。
    pub source_state: i64,
    /// ポインターの移動量(`kCGMouseEventDeltaX`、`DeltaY`)。
    pub dx: i64,
    pub dy: i64,
}

impl std::fmt::Display for InputDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "event_type={}", self.event_type)?;
        if let Some(k) = self.named_key {
            write!(f, " keycode={k}")?;
        }
        write!(
            f,
            " src_pid={} src_state={} dx={} dy={}",
            self.source_pid, self.source_state, self.dx, self.dy
        )
    }
}

/// ユーザーがマウスとキーボードに触れていない時間。
pub trait Activity: Send + Sync {
    /// ユーザーの入力をまだ見ていないときは `Duration::MAX`。
    fn idle_for(&self) -> Duration;
    /// 最後に割り込みを立てた入力の説明(ログ用)。読むと消える。打った文字は含まない。
    fn take_takeover_cause(&self) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_flag_keeps_the_first_reason() {
        let s = StopFlag::new();
        assert!(!s.is_stopped());
        s.trigger("Esc pressed twice");
        s.clone().trigger("later");
        assert!(s.is_stopped());
        assert_eq!(s.reason().as_deref(), Some("Esc pressed twice"));
    }

    async fn within<F: std::future::Future<Output = ()>>(f: F) -> bool {
        tokio::time::timeout(Duration::from_secs(5), f)
            .await
            .is_ok()
    }

    #[tokio::test]
    async fn stopped_resolves_when_already_triggered() {
        let s = StopFlag::new();
        s.trigger("before");
        assert!(within(s.stopped()).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stopped_wakes_on_a_trigger_from_another_thread() {
        let s = StopFlag::new();
        let remote = s.clone();
        let waiter = tokio::spawn(async move { within(remote.stopped()).await });
        let t = std::thread::spawn({
            let s = s.clone();
            move || {
                std::thread::sleep(Duration::from_millis(20));
                s.trigger("from a thread");
            }
        });
        assert!(waiter.await.unwrap());
        t.join().unwrap();
    }

    #[tokio::test]
    async fn stopped_stays_pending_while_not_triggered() {
        let s = StopFlag::new();
        let r = tokio::time::timeout(Duration::from_millis(20), s.stopped()).await;
        assert!(r.is_err());
    }

    #[tokio::test]
    async fn wait_set_resolves_when_already_set() {
        let i = InterruptFlag::new();
        i.set();
        assert!(within(i.wait_set()).await);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wait_set_wakes_on_a_set_from_another_thread() {
        let i = InterruptFlag::new();
        let remote = i.clone();
        let waiter = tokio::spawn(async move { within(remote.wait_set()).await });
        let t = std::thread::spawn({
            let i = i.clone();
            move || {
                std::thread::sleep(Duration::from_millis(20));
                i.set();
            }
        });
        assert!(waiter.await.unwrap());
        t.join().unwrap();
    }

    #[tokio::test]
    async fn wait_set_waits_again_after_clear() {
        let i = InterruptFlag::new();
        i.set();
        i.clear();
        let r = tokio::time::timeout(Duration::from_millis(20), i.wait_set()).await;
        assert!(r.is_err());
    }

    #[test]
    fn interrupt_flag_is_reusable() {
        let i = InterruptFlag::new();
        i.set();
        assert!(i.clone().is_set());
        i.clear();
        assert!(!i.is_set());
    }
}
