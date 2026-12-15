//! A shared switch that keeps the agent from hearing itself.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::{Instant, sleep};

/// How often speech output is checked while the gate is muted: speech has
/// no "ended" signal to wait for. Nothing is checked while unmuted.
const SPEECH_CHECK: Duration = Duration::from_millis(50);

#[derive(Debug, Default)]
struct Inner {
    muted: AtomicBool,
    /// Counts every call to `mute`, so a mute that starts and ends between
    /// two audio chunks is still noticed and the open utterance is dropped.
    epoch: AtomicU64,
    /// Woken by `mute`, for [`MuteGate::unmute_after`].
    muted_now: Notify,
}

/// A cloneable mute switch for [`crate::VoicePipeline`].
///
/// While the gate is muted the pipeline drops audio before the voice
/// detector, and an utterance that was being heard when the mute began is
/// thrown away. The CLI mutes it while the agent speaks (`say`), so the
/// microphone does not pick the agent's own voice up as a request.
///
/// All clones share one state. Cloning is cheap.
#[derive(Clone, Debug, Default)]
pub struct MuteGate {
    inner: Arc<Inner>,
}

impl MuteGate {
    /// A new gate, not muted.
    pub fn new() -> Self {
        Self::default()
    }

    /// Start dropping audio.
    pub fn mute(&self) {
        self.inner.epoch.fetch_add(1, Ordering::SeqCst);
        self.inner.muted.store(true, Ordering::SeqCst);
        self.inner.muted_now.notify_waiters();
    }

    /// Let audio through again. Whatever was dropped stays dropped.
    pub fn unmute(&self) {
        self.inner.muted.store(false, Ordering::SeqCst);
    }

    pub fn is_muted(&self) -> bool {
        self.inner.muted.load(Ordering::SeqCst)
    }

    /// How many times the gate has been muted so far.
    pub(crate) fn epoch(&self) -> u64 {
        self.inner.epoch.load(Ordering::SeqCst)
    }

    /// Open the gate again after each mute, once `is_speaking` has been
    /// false for `tail` (the room's echo of the agent's own voice). A new
    /// mute or speech during the tail starts it again. Sleeps until the
    /// next `mute` while the gate is open; while muted it checks speech
    /// every 50 ms. Runs until dropped: spawn it for the voice session and
    /// abort it at the end.
    pub async fn unmute_after(&self, is_speaking: impl Fn() -> bool, tail: Duration) {
        loop {
            let muted = self.inner.muted_now.notified();
            tokio::pin!(muted);
            muted.as_mut().enable();
            if !self.is_muted() {
                muted.await;
                continue;
            }
            let mut epoch = self.epoch();
            let mut quiet_since: Option<Instant> = None;
            while self.is_muted() {
                let now = Instant::now();
                if is_speaking() || self.epoch() != epoch {
                    epoch = self.epoch();
                    quiet_since = None;
                } else if now.saturating_duration_since(*quiet_since.get_or_insert(now)) >= tail {
                    self.unmute();
                    break;
                }
                sleep(SPEECH_CHECK).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_unmuted_and_clones_share_state() {
        let gate = MuteGate::new();
        let other = gate.clone();
        assert!(!gate.is_muted());
        other.mute();
        assert!(gate.is_muted());
        assert!(other.is_muted());
        gate.unmute();
        assert!(!other.is_muted());
    }

    #[tokio::test(start_paused = true)]
    async fn r2_f20_unmutes_after_speech_ends_and_the_tail_passes() {
        let gate = MuteGate::new();
        let speaking = Arc::new(AtomicBool::new(false));
        let watcher = {
            let gate = gate.clone();
            let speaking = Arc::clone(&speaking);
            tokio::spawn(async move {
                gate.unmute_after(
                    || speaking.load(Ordering::SeqCst),
                    Duration::from_millis(300),
                )
                .await;
            })
        };
        let t0 = Instant::now();
        gate.mute();
        speaking.store(true, Ordering::SeqCst);
        sleep(Duration::from_millis(500)).await;
        assert!(gate.is_muted(), "muted while speaking");
        speaking.store(false, Ordering::SeqCst);
        sleep(Duration::from_millis(200)).await;
        assert!(gate.is_muted(), "muted during the tail");
        sleep(Duration::from_millis(200)).await;
        assert!(!gate.is_muted(), "open after the tail");
        assert!(t0.elapsed() < Duration::from_millis(1000));
        // The next mute is noticed at once: a new say, a new tail.
        gate.mute();
        sleep(Duration::from_millis(200)).await;
        assert!(gate.is_muted());
        sleep(Duration::from_millis(200)).await;
        assert!(!gate.is_muted());
        watcher.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn r2_f21_no_wake_ups_while_unmuted() {
        let gate = MuteGate::new();
        let checks = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&checks);
        let watcher = {
            let gate = gate.clone();
            tokio::spawn(async move {
                gate.unmute_after(
                    || {
                        counted.fetch_add(1, Ordering::SeqCst);
                        false
                    },
                    Duration::from_millis(100),
                )
                .await;
            })
        };
        sleep(Duration::from_secs(60)).await;
        assert_eq!(checks.load(Ordering::SeqCst), 0);
        gate.mute();
        sleep(Duration::from_millis(500)).await;
        assert!(!gate.is_muted());
        let after = checks.load(Ordering::SeqCst);
        assert!((2..=5).contains(&after), "{after}");
        sleep(Duration::from_secs(60)).await;
        assert_eq!(checks.load(Ordering::SeqCst), after);
        watcher.abort();
    }

    #[test]
    fn epoch_counts_mutes() {
        let gate = MuteGate::new();
        assert_eq!(gate.epoch(), 0);
        gate.mute();
        gate.mute();
        gate.unmute();
        assert_eq!(gate.epoch(), 2);
    }
}
