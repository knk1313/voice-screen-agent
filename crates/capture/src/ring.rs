//! Bounded history of kept frames with async waiting.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;
use vsa_types::{Frame, FrameFeed, SharedFrame};

struct State {
    frames: VecDeque<SharedFrame>,
    capacity: usize,
    last_seq: u64,
    verified_t: Option<f64>,
    last_error: Option<String>,
}

/// The newest kept frames, shared between the capture thread (writer) and the
/// planner (reader). Waiters sleep on a `watch` channel carrying the last
/// sequence number: a waiter subscribes *before* checking the frames, so a
/// push between its check and its sleep still wakes it.
pub struct FrameRing {
    state: Mutex<State>,
    pushed: watch::Sender<u64>,
}

impl FrameRing {
    /// A ring holding at most `size` frames (at least one).
    pub fn new(size: usize) -> Self {
        let capacity = size.max(1);
        Self {
            state: Mutex::new(State {
                frames: VecDeque::with_capacity(capacity),
                capacity,
                last_seq: 0,
                verified_t: None,
                last_error: None,
            }),
            pushed: watch::Sender::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Store a frame, assigning the next sequence number (1, 2, ...), evicting
    /// the oldest when full. The frame's own `seq` is overwritten.
    pub fn push(&self, mut frame: Frame) -> SharedFrame {
        let shared = {
            let mut st = self.lock();
            st.last_seq += 1;
            frame.seq = st.last_seq;
            // A fresh frame is also proof the screen looked like this at `t`.
            st.verified_t = Some(st.verified_t.map_or(frame.t, |v| v.max(frame.t)));
            let shared = Arc::new(frame);
            if st.frames.len() >= st.capacity {
                st.frames.pop_front();
            }
            st.frames.push_back(Arc::clone(&shared));
            shared
        };
        self.pushed.send_replace(shared.seq);
        shared
    }

    /// Record that at session time `t` the screen still matched the newest
    /// frame (the gate dropped a grab). Ignored while the ring is empty and
    /// never moves the time backwards.
    pub fn mark_verified(&self, t: f64) {
        let mut st = self.lock();
        if st.frames.is_empty() {
            return;
        }
        st.verified_t = Some(st.verified_t.map_or(t, |v| v.max(t)));
    }

    /// Record that capture is failing (`Some`) or working again (`None`).
    /// Surfaces through [`FrameFeed::last_error`].
    pub fn set_error(&self, error: Option<String>) {
        self.lock().last_error = error;
    }

    fn find(&self, pred: &impl Fn(&Frame) -> bool) -> Option<SharedFrame> {
        self.lock().frames.iter().find(|f| pred(f)).cloned()
    }

    async fn wait_for(
        &self,
        timeout: Duration,
        pred: impl Fn(&Frame) -> bool,
    ) -> Option<SharedFrame> {
        let mut rx = self.pushed.subscribe();
        let wait = async {
            loop {
                if let Some(f) = self.find(&pred) {
                    return Some(f);
                }
                if rx.changed().await.is_err() {
                    return None;
                }
            }
        };
        tokio::time::timeout(timeout, wait).await.unwrap_or(None)
    }
}

impl Default for FrameRing {
    fn default() -> Self {
        Self::new(8)
    }
}

#[async_trait]
impl FrameFeed for FrameRing {
    fn newest(&self) -> Option<SharedFrame> {
        self.lock().frames.back().cloned()
    }

    fn latest(&self, n: usize) -> Vec<SharedFrame> {
        let st = self.lock();
        let skip = st.frames.len().saturating_sub(n);
        st.frames.iter().skip(skip).cloned().collect()
    }

    fn verified_t(&self) -> Option<f64> {
        self.lock().verified_t
    }

    /// Returns the *newest* frame once any exists: a caller starting up wants
    /// the current screen, not the oldest one the ring still holds.
    async fn wait_first(&self, timeout: Duration) -> Option<SharedFrame> {
        let mut rx = self.pushed.subscribe();
        let wait = async {
            loop {
                if let Some(f) = self.newest() {
                    return Some(f);
                }
                if rx.changed().await.is_err() {
                    return None;
                }
            }
        };
        tokio::time::timeout(timeout, wait).await.unwrap_or(None)
    }

    async fn wait_change_after(&self, t: f64, timeout: Duration) -> Option<SharedFrame> {
        self.wait_for(timeout, move |f| f.changed && f.t > t).await
    }

    fn last_error(&self) -> Option<String> {
        self.lock().last_error.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn frame(t: f64, changed: bool) -> Frame {
        Frame {
            jpeg: Bytes::new(),
            width: 10,
            height: 10,
            t,
            seq: 999,
            display: None,
            changed,
            diff: 0.0,
            changed_rect: None,
            label: String::new(),
        }
    }

    #[test]
    fn m8_last_error_is_set_and_cleared() {
        let ring = FrameRing::new(2);
        assert_eq!(FrameFeed::last_error(&ring), None);
        ring.set_error(Some("capture failed: x".into()));
        assert_eq!(
            FrameFeed::last_error(&ring).as_deref(),
            Some("capture failed: x")
        );
        ring.set_error(None);
        assert_eq!(FrameFeed::last_error(&ring), None);
    }

    #[test]
    fn push_assigns_increasing_seq_and_ignores_input_seq() {
        let ring = FrameRing::new(4);
        let a = ring.push(frame(0.0, true));
        let b = ring.push(frame(0.1, true));
        assert_eq!((a.seq, b.seq), (1, 2));
    }

    #[test]
    fn latest_is_oldest_first_and_bounded() {
        let ring = FrameRing::new(8);
        for i in 0..5 {
            ring.push(frame(f64::from(i), true));
        }
        let seqs = |n| ring.latest(n).iter().map(|f| f.seq).collect::<Vec<_>>();
        assert_eq!(seqs(3), vec![3, 4, 5]);
        assert_eq!(seqs(0), Vec::<u64>::new());
        assert_eq!(seqs(100), vec![1, 2, 3, 4, 5]);
        assert_eq!(ring.newest().map(|f| f.seq), Some(5));
    }

    #[test]
    fn capacity_evicts_oldest_and_seq_keeps_counting() {
        let ring = FrameRing::new(3);
        for i in 0..7 {
            ring.push(frame(f64::from(i), true));
        }
        let seqs: Vec<_> = ring.latest(10).iter().map(|f| f.seq).collect();
        assert_eq!(seqs, vec![5, 6, 7]);
        assert_eq!(FrameRing::new(0).push(frame(0.0, true)).seq, 1);
    }

    #[test]
    fn empty_ring_has_nothing() {
        let ring = FrameRing::new(2);
        assert!(ring.newest().is_none());
        assert!(ring.latest(3).is_empty());
        assert_eq!(ring.verified_t(), None);
        ring.mark_verified(5.0);
        assert_eq!(ring.verified_t(), None);
    }

    #[test]
    fn verified_t_follows_pushes_and_marks_monotonically() {
        let ring = FrameRing::new(2);
        ring.push(frame(1.0, true));
        assert_eq!(ring.verified_t(), Some(1.0));
        ring.mark_verified(2.5);
        assert_eq!(ring.verified_t(), Some(2.5));
        ring.mark_verified(2.0);
        assert_eq!(ring.verified_t(), Some(2.5));
        ring.push(frame(3.0, false));
        assert_eq!(ring.verified_t(), Some(3.0));
    }

    #[tokio::test]
    async fn wait_first_returns_existing_and_times_out_when_empty() {
        let ring = FrameRing::new(2);
        assert!(ring.wait_first(Duration::from_millis(30)).await.is_none());
        ring.push(frame(0.0, true));
        ring.push(frame(0.1, true));
        let f = ring.wait_first(Duration::from_millis(30)).await.unwrap();
        assert_eq!(f.seq, 2);
    }

    #[tokio::test]
    async fn wait_first_wakes_on_push() {
        let ring = Arc::new(FrameRing::new(2));
        let r2 = Arc::clone(&ring);
        let h = tokio::spawn(async move { r2.wait_first(Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        ring.push(frame(0.0, true));
        assert_eq!(h.await.unwrap().unwrap().seq, 1);
    }

    #[tokio::test]
    async fn wait_change_after_filters_on_changed_and_time() {
        let ring = FrameRing::new(8);
        ring.push(frame(1.0, true));
        ring.push(frame(2.0, false));
        ring.push(frame(3.0, true));
        let f = ring
            .wait_change_after(1.0, Duration::from_millis(30))
            .await
            .unwrap();
        assert_eq!(
            f.t, 3.0,
            "unchanged frame at 2.0 and frame at 1.0 do not qualify"
        );
        assert!(
            ring.wait_change_after(3.0, Duration::from_millis(30))
                .await
                .is_none()
        );
        let first = ring
            .wait_change_after(0.0, Duration::from_millis(30))
            .await
            .unwrap();
        assert_eq!(first.t, 1.0, "earliest qualifying frame");
    }

    #[tokio::test]
    async fn wait_change_after_times_out_and_ignores_unchanged_pushes() {
        let ring = Arc::new(FrameRing::new(4));
        let r2 = Arc::clone(&ring);
        let h =
            tokio::spawn(async move { r2.wait_change_after(0.0, Duration::from_millis(80)).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        ring.push(frame(1.0, false));
        assert!(h.await.unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn wait_change_after_never_misses_a_concurrent_push() {
        for i in 0..300u64 {
            let ring = Arc::new(FrameRing::new(4));
            let r2 = Arc::clone(&ring);
            let pusher = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_micros(i % 50 * 20));
                r2.push(frame(5.0, true));
            });
            let got = ring.wait_change_after(1.0, Duration::from_secs(5)).await;
            assert_eq!(got.map(|f| f.seq), Some(1), "iteration {i}");
            pusher.join().unwrap();
        }
    }
}
