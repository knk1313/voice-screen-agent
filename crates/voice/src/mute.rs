//! A shared switch that keeps the agent from hearing itself.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Debug, Default)]
struct Inner {
    muted: AtomicBool,
    /// Counts every call to `mute`, so a mute that starts and ends between
    /// two audio chunks is still noticed and the open utterance is dropped.
    epoch: AtomicU64,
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
