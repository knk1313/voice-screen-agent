//! The thread-safe side of the overlay: a bounded message queue.
//!
//! [`OverlayHandle`] only pushes onto the queue; it never touches AppKit. The
//! main thread drains the queue on its own schedule (see the macOS `run`
//! loop), so no cross-thread wake-up into AppKit is needed.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use vsa_types::{AgentState, GlobalPoint, Ink, Presenter};

use crate::scene::{MAX_LABEL_CHARS, MAX_SAY_CHARS, MAX_STATE_CHARS, Message, clean_line};

/// Most messages waiting at once. When full, the oldest is dropped: the
/// scene only cares about the latest state, and a stalled main thread must
/// not let the queue grow without bound.
pub const QUEUE_CAP: usize = 512;

#[derive(Debug, Default)]
struct Shared {
    queue: Mutex<VecDeque<Message>>,
    quit: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, VecDeque<Message>> {
        // A panic while holding this lock cannot leave the queue in a broken
        // state (push/pop only), so a poisoned lock is still usable.
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Sends updates to the overlay. Cheap to clone; callable from any thread.
#[derive(Clone, Debug)]
pub struct OverlayHandle {
    shared: Arc<Shared>,
}

/// The main-thread end of the queue.
#[derive(Debug)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct Receiver {
    shared: Arc<Shared>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn channel() -> (OverlayHandle, Receiver) {
    let shared = Arc::new(Shared::default());
    (
        OverlayHandle {
            shared: Arc::clone(&shared),
        },
        Receiver { shared },
    )
}

impl OverlayHandle {
    /// Ask the overlay's event loop to close its windows and return from
    /// `OverlayApp::run`.
    pub fn quit(&self) {
        self.shared.quit.store(true, Ordering::SeqCst);
        self.push(Message::Quit);
    }

    fn push(&self, msg: Message) {
        let mut q = self.shared.lock();
        while q.len() >= QUEUE_CAP {
            q.pop_front();
        }
        q.push_back(msg);
    }
}

impl Presenter for OverlayHandle {
    fn state(&self, state: AgentState, detail: &str) {
        self.push(Message::State {
            state,
            detail: clean_line(detail, MAX_STATE_CHARS),
        });
    }

    fn say(&self, text: &str) {
        self.push(Message::Say(clean_line(text, MAX_SAY_CHARS)));
    }

    fn target(&self, at: GlobalPoint, label: &str) {
        self.push(Message::Target {
            at,
            label: clean_line(label, MAX_LABEL_CHARS),
        });
    }

    fn ink(&self, ink: Ink) {
        self.push(Message::Ink(ink));
    }

    fn clear(&self) {
        self.push(Message::Clear);
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Receiver {
    /// Take every waiting message, oldest first.
    pub(crate) fn drain(&self) -> Vec<Message> {
        self.shared.lock().drain(..).collect()
    }

    /// True once [`OverlayHandle::quit`] was called.
    pub(crate) fn quit_requested(&self) -> bool {
        self.shared.quit.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync + Clone>() {}

    #[test]
    fn handle_is_send_sync_clone() {
        assert_send_sync::<OverlayHandle>();
    }

    #[test]
    fn presenter_calls_become_cleaned_messages_in_order() {
        let (h, rx) = channel();
        h.state(AgentState::Working, "click\nthe button");
        h.target(GlobalPoint::new(1.0, 2.0), &"L".repeat(100));
        h.say("hi");
        h.ink(Ink::Circle {
            center: GlobalPoint::new(0.0, 0.0),
            radius: 5.0,
        });
        h.clear();
        let msgs = rx.drain();
        assert_eq!(msgs.len(), 5);
        assert_eq!(
            msgs[0],
            Message::State {
                state: AgentState::Working,
                detail: "click the button".into()
            }
        );
        match &msgs[1] {
            Message::Target { at, label } => {
                assert_eq!(*at, GlobalPoint::new(1.0, 2.0));
                assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(msgs[4], Message::Clear);
        assert!(rx.drain().is_empty());
        assert!(!rx.quit_requested());
    }

    #[test]
    fn queue_is_bounded_and_keeps_the_newest() {
        let (h, rx) = channel();
        for i in 0..(QUEUE_CAP + 50) {
            h.say(&i.to_string());
        }
        let msgs = rx.drain();
        assert_eq!(msgs.len(), QUEUE_CAP);
        assert_eq!(
            msgs.last(),
            Some(&Message::Say((QUEUE_CAP + 49).to_string()))
        );
    }

    #[test]
    fn quit_sets_the_flag_from_another_thread() {
        let (h, rx) = channel();
        let h2 = h.clone();
        let t = std::thread::spawn(move || h2.quit());
        assert!(t.join().is_ok());
        assert!(rx.quit_requested());
        assert_eq!(rx.drain(), vec![Message::Quit]);
    }
}
