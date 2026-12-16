//! オーバーレイのスレッドセーフな側。上限つきのメッセージキューと起床通知を持つ。
//!
//! [`OverlayHandle`] はキューに積んでから、メインスレッドが設定した waker を通じて
//! メインスレッドを起こす(macOS ではアプリにアプリケーション定義イベントを post する)。
//! 自身が AppKit の状態に触れることはない。起床は集約される。1回起こした後は、
//! メインスレッドがキューを drain するまで、さらに push しても再度は起こさない。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use vsa_types::{AgentState, GlobalPoint, Ink, Presenter};

use crate::scene::{MAX_LABEL_CHARS, MAX_SAY_CHARS, MAX_STATE_CHARS, Message, clean_line};

/// 同時に待たせるメッセージの上限。満杯のときは最古のものを捨てる。シーンが気にするのは
/// 最新の状態だけであり、メインスレッドが止まってもキューが無制限に伸びてはならない
/// ため。
pub(crate) const QUEUE_CAP: usize = 512;

/// メインスレッドを起こす。メッセージを push したスレッドから呼ばれる。
pub(crate) type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Shared {
    queue: Mutex<VecDeque<Message>>,
    quit: AtomicBool,
    /// メインスレッドが前回 drain した後の最初の push が立てる。これを立てた push だけが
    /// waker を呼ぶ。
    wake_pending: AtomicBool,
    /// メインスレッドがループを回している間だけ設定される。その前後は `None`
    /// (その場合、push はキューに積むだけ)。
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
        // このロックを保持したまま panic しても、キューが壊れた状態にはならない
        // (操作は push/pop だけ)ので、poison されたロックもそのまま使える。
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn waker(&self) -> MutexGuard<'_, Option<Waker>> {
        self.waker.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// オーバーレイに更新を送る。clone は軽く、どのスレッドからでも呼べる。
#[derive(Clone, Debug)]
pub struct OverlayHandle {
    shared: Arc<Shared>,
}

/// キューのメインスレッド側。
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
    /// オーバーレイのイベントループにウィンドウを閉じさせ、`OverlayApp::run` から
    /// 戻らせる。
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

    /// 起床がすでに保留中でなければ、メインスレッドを起こす。メッセージをキューに積んだ後、
    /// かつキューのロックの外で実行するので、メインスレッドは起きたときに必ず
    /// そのメッセージを見つける。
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
    /// 待っているメッセージをすべて、古い順に取り出す。
    ///
    /// 最初に保留中の起床をクリアする。そのため、この時点より後に入った push は
    /// メインスレッドをもう一度起こす。クリアと drain の間に入った push は、余分な起床を
    /// 最大1回招くだけで、メッセージを失うことはない。
    pub(crate) fn drain(&self) -> Vec<Message> {
        self.shared.wake_pending.store(false, Ordering::SeqCst);
        self.shared.lock().drain(..).collect()
    }

    /// メインスレッドの waker を設定する(`None` なら取り外す)。設定する前にキューに
    /// 積まれたメッセージは、次の [`drain`] で見つかる。
    ///
    /// [`drain`]: Receiver::drain
    pub(crate) fn set_waker(&self, waker: Option<Waker>) {
        *self.shared.waker() = waker;
    }

    /// [`OverlayHandle::quit`] が呼ばれていれば true。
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

    /// 呼び出し回数を数える waker。
    fn counting_waker(rx: &Receiver) -> Arc<std::sync::atomic::AtomicUsize> {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = Arc::clone(&count);
        rx.set_waker(Some(Arc::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        })));
        count
    }

    #[test]
    fn pushes_wake_the_main_thread_once_until_it_drains() {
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
        // 空のキューを drain してから再度 push しても、起床は行われる。
        assert!(rx.drain().is_empty());
        h.quit();
        assert_eq!(wakes.load(Ordering::SeqCst), 3, "quit wakes too");
    }

    #[test]
    fn messages_queued_before_the_waker_are_not_lost() {
        let (h, rx) = channel();
        h.say("early");
        let wakes = counting_waker(&rx);
        // 先に入った push は、waker がない状態で起床を保留にしたままにした。ループの最初の
        // drain がそのメッセージを見つけ、起床を再び有効にする。
        assert_eq!(rx.drain(), vec![Message::Say("early".into())]);
        h.say("later");
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        rx.set_waker(None);
        assert_eq!(rx.drain().len(), 1);
        h.say("after the loop");
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "no waker, no call");
    }

    #[test]
    fn wakes_from_many_threads_never_lose_a_message() {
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
