//! Stop, interrupt and user-activity signals shared across threads.
//!
//! These are plain atomics: the input monitor runs on its own OS thread and
//! must be able to stop the agent without an async runtime.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::SeqCst)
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
    set: Arc<AtomicBool>,
}

impl InterruptFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self) {
        self.set.store(true, Ordering::SeqCst);
    }

    pub fn clear(&self) {
        self.set.store(false, Ordering::SeqCst);
    }

    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::SeqCst)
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

    #[test]
    fn interrupt_flag_is_reusable() {
        let i = InterruptFlag::new();
        i.set();
        assert!(i.clone().is_set());
        i.clear();
        assert!(!i.is_set());
    }
}
