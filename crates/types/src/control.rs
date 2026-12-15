//! Stop, interrupt and user-activity signals shared across threads.
//!
//! Setting and reading are plain atomics: the input monitor runs on its own
//! OS thread and must be able to stop the agent without an async runtime.
//! Async code can also wait for a flag ([`StopFlag::stopped`],
//! [`InterruptFlag::wait_set`]) instead of polling it.

use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

/// Wait until `is_set` returns true, woken by `notify.notify_waiters()`.
/// The waiter registers before it checks, so a wake-up between the check
/// and the wait is never missed.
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

/// The kill switch. Once triggered it stays triggered for the session:
/// nothing runs after it, and held keys are released.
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

    /// Stop everything. The first reason wins.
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

    /// Resolves once the flag is triggered (at once if it already is).
    /// Cancel-safe: drop it to stop waiting.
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

/// "The user took over" (or the plan went stale): the current turn stops,
/// the loop waits for the user to be idle, then re-plans. Unlike
/// [`StopFlag`] it is cleared and reused.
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

    /// Resolves once the flag is set (at once if it already is). A `clear`
    /// before the waiter runs can hide a short-lived set: waiters only see
    /// the state when they check. Cancel-safe.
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

/// One input event seen by the listen-only monitor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ObservedInput {
    pub kind: InputKind,
    /// True for a key-down of Escape.
    pub is_escape: bool,
    /// True when the event carries the agent's tag (the agent posted it).
    pub tagged: bool,
    /// Monotonic seconds; only differences matter.
    pub t: f64,
}

/// How long the user has left the mouse and keyboard alone.
pub trait Activity: Send + Sync {
    /// `Duration::MAX` when no user input has been seen.
    fn idle_for(&self) -> Duration;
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
