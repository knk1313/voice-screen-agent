//! The thread-safe side of the overlay: a bounded message queue and a
//! wake-up.
//!
//! [`OverlayHandle`] pushes onto the queue and then wakes the main thread
//! through a waker that the main thread installed (on macOS it posts an
//! application-defined event to the app); it never touches AppKit state
//! itself. Wake-ups are coalesced: after one wake, further pushes do not wake
//! again until the main thread has drained the queue.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use vsa_types::{AgentState, GlobalPoint, Ink, Presenter};

use crate::scene::{MAX_LABEL_CHARS, MAX_SAY_CHARS, MAX_STATE_CHARS, Message, clean_line};

/// Most messages waiting at once. When full, the oldest is dropped: the
/// scene only cares about the latest state, and a stalled main thread must
/// not let the queue grow without bound.
pub(crate) const QUEUE_CAP: usize = 512;

/// Wakes the main thread. Called from whichever thread pushed a message.
pub(crate) type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Shared {
    queue: Mutex<VecDeque<Message>>,
    quit: AtomicBool,
    /// Set by the first push after the main thread last drained; only the
    /// push that sets it calls the waker.
    wake_pending: AtomicBool,
    /// Installed by the main thread while its loop runs; `None` before and
    /// after (pushes then only queue).
    waker: Mutex<Option<Waker>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("queued", &self.lock().len())
            .field("quit", &self.quit.load(Ordering::SeqCst))
            .field("wake_pending", &self.wake_pending.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, VecDeque<Message>> {
        // A panic while holding this lock cannot leave the queue in a broken
        // state (push/pop only), so a poisoned lock is still usable.
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn waker(&self) -> MutexGuard<'_, Option<Waker>> {
        self.waker.lock().unwrap_or_else(|e| e.into_inner())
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
        {
            let mut q = self.shared.lock();
            while q.len() >= QUEUE_CAP {
                q.pop_front();
            }
            q.push_back(msg);
        }
        self.wake();
    }

    /// Wake the main thread unless a wake-up is already pending. Runs after
    /// the message is queued and outside the queue lock, so the main thread
    /// always finds the message when it wakes.
    fn wake(&self) {
        if self.shared.wake_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let waker = self.shared.waker().clone();
        if let Some(wake) = waker {
            wake();
        }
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
    ///
    /// Clears the pending wake-up first, so a push that lands after this
    /// point wakes the main thread again; a push between the clear and the
    /// drain costs at most one spare wake-up, never a lost message.
    pub(crate) fn drain(&self) -> Vec<Message> {
        self.shared.wake_pending.store(false, Ordering::SeqCst);
        self.shared.lock().drain(..).collect()
    }

    /// Install (or with `None`, remove) the main thread's waker. Messages
    /// queued before it was installed are found by the next [`drain`].
    ///
    /// [`drain`]: Receiver::drain
    pub(crate) fn set_waker(&self, waker: Option<Waker>) {
        *self.shared.waker() = waker;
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

    /// A waker that counts its calls.
    fn counting_waker(rx: &Receiver) -> Arc<std::sync::atomic::AtomicUsize> {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = Arc::clone(&count);
        rx.set_waker(Some(Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        })));
        count
    }

    #[test]
    fn h3_pushes_wake_the_main_thread_once_until_it_drains() {
        let (h, rx) = channel();
        let wakes = counting_waker(&rx);
        h.say("one");
        h.say("two");
        h.clear();
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "coalesced to one wake");
        assert_eq!(rx.drain().len(), 3);
        h.say("three");
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            2,
            "a push after a drain wakes"
        );
        assert_eq!(rx.drain().len(), 1);
        // Draining an empty queue and pushing again still wakes.
        assert!(rx.drain().is_empty());
        h.quit();
        assert_eq!(wakes.load(Ordering::SeqCst), 3, "quit wakes too");
    }

    #[test]
    fn h3_messages_queued_before_the_waker_are_not_lost() {
        let (h, rx) = channel();
        h.say("early");
        let wakes = counting_waker(&rx);
        // The early push left a wake pending with no waker; the loop's first
        // drain finds the message and re-arms waking.
        assert_eq!(rx.drain(), vec![Message::Say("early".into())]);
        h.say("later");
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        rx.set_waker(None);
        assert_eq!(rx.drain().len(), 1);
        h.say("after the loop");
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "no waker, no call");
    }

    #[test]
    fn h3_wakes_from_many_threads_never_lose_a_message() {
        let (h, rx) = channel();
        let wakes = counting_waker(&rx);
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let h = h.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        h.say(&format!("{t}-{i}"));
                    }
                })
            })
            .collect();
        for t in threads {
            assert!(t.join().is_ok());
        }
        assert_eq!(rx.drain().len(), 200);
        let w = wakes.load(Ordering::SeqCst);
        assert!((1..=200).contains(&w), "{w} wakes");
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
