//! エージェントが自分の声を聞いてしまわないようにする、共有のスイッチ。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::{Instant, sleep};

/// ゲートがミュートされている間に、音声出力を確認する間隔。音声出力には待てる
/// 「終了」の合図がない。ミュートされていない間は何も確認しない。
const SPEECH_CHECK: Duration = Duration::from_millis(50);

#[derive(Debug, Default)]
struct Inner {
    muted: AtomicBool,
    /// `mute` の呼び出しをすべて数える。2つの音声チャンクの間にミュートが始まって
    /// 終わっても気づけるようにし、開いている発話を捨てるためのもの。
    epoch: AtomicU64,
    /// `mute` が起こす。[`MuteGate::unmute_after`] 用。
    muted_now: Notify,
}

/// [`crate::VoicePipeline`] 用の、clone できるミュートスイッチ。
///
/// ゲートがミュートされている間、パイプラインは音声を VAD の前で捨て、ミュートの
/// 開始時点で聞いていた発話も捨てる。CLI はエージェントが話している間(`say`)
/// ミュートにして、マイクがエージェント自身の声を依頼として拾わないようにする。
///
/// すべての clone が1つの状態を共有する。clone は軽い。
#[derive(Clone, Debug, Default)]
pub struct MuteGate {
    inner: Arc<Inner>,
}

impl MuteGate {
    /// ミュートされていない、新しいゲート。
    pub fn new() -> Self {
        Self::default()
    }

    /// 音声を捨て始める。
    pub fn mute(&self) {
        self.inner.epoch.fetch_add(1, Ordering::SeqCst);
        self.inner.muted.store(true, Ordering::SeqCst);
        self.inner.muted_now.notify_waiters();
    }

    /// 音声をふたたび通す。捨てた分は捨てたままになる。
    pub fn unmute(&self) {
        self.inner.muted.store(false, Ordering::SeqCst);
    }

    pub fn is_muted(&self) -> bool {
        self.inner.muted.load(Ordering::SeqCst)
    }

    /// これまでにゲートがミュートされた回数。
    pub(crate) fn epoch(&self) -> u64 {
        self.inner.epoch.load(Ordering::SeqCst)
    }

    /// ミュートのたびに、`is_speaking` が `tail` の間 false であり続けたらゲートを
    /// ふたたび開く(`tail` は、部屋に残るエージェント自身の声の反響を待つ時間)。
    /// tail の間に新たなミュートや発話があれば、tail を最初からやり直す。ゲートが
    /// 開いている間は次の `mute` まで眠り、ミュート中は 50 ms ごとに発話を確認する。
    /// drop されるまで動き続けるので、音声セッションの開始時に spawn し、終了時に
    /// abort すること。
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
    async fn unmutes_after_speech_ends_and_the_tail_passes() {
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
        // 次のミュートはすぐに検知される: 新しい say、新しい tail。
        gate.mute();
        sleep(Duration::from_millis(200)).await;
        assert!(gate.is_muted());
        sleep(Duration::from_millis(200)).await;
        assert!(!gate.is_muted());
        watcher.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn no_wake_ups_while_unmuted() {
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
