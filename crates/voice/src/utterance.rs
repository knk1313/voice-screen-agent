//! The utterance buffer shared between the VAD and its consumers.

use std::sync::{Arc, PoisonError, RwLock};

/// A read-only view of the audio of one utterance, as it was when the view
/// was taken.
///
/// The VAD appends every chunk to one growing buffer per utterance. A view is
/// that buffer plus the length at the time of the event, so producing a
/// `Speech` event costs an `Arc` clone instead of a copy of everything said so
/// far. The samples a view covers never change (the buffer is append-only and
/// a new utterance starts a new buffer), so views stay valid and cheap to
/// clone and send between tasks. Copy out with [`Utterance::to_vec`] only when
/// a consumer really needs the samples, such as when calling speech-to-text.
#[derive(Clone, Debug, Default)]
pub struct Utterance {
    buf: Arc<RwLock<Vec<i16>>>,
    len: usize,
}

impl Utterance {
    pub(crate) fn from_shared(buf: Arc<RwLock<Vec<i16>>>, len: usize) -> Self {
        Self { buf, len }
    }

    /// Build a standalone utterance from samples (mainly for tests and tools).
    pub fn from_samples(samples: Vec<i16>) -> Self {
        let len = samples.len();
        Self {
            buf: Arc::new(RwLock::new(samples)),
            len,
        }
    }

    /// Number of samples in this view.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Copy the samples of this view out.
    pub fn to_vec(&self) -> Vec<i16> {
        let guard = self.buf.read().unwrap_or_else(PoisonError::into_inner);
        guard
            .get(..self.len)
            .map(<[i16]>::to_vec)
            .unwrap_or_default()
    }

    /// Run `f` on the samples without copying them. The buffer is read-locked
    /// while `f` runs, so keep it short.
    pub fn with_samples<R>(&self, f: impl FnOnce(&[i16]) -> R) -> R {
        let guard = self.buf.read().unwrap_or_else(PoisonError::into_inner);
        f(guard.get(..self.len).unwrap_or(&[]))
    }

    /// True when both views read from the same underlying buffer.
    pub fn shares_buffer_with(&self, other: &Utterance) -> bool {
        Arc::ptr_eq(&self.buf, &other.buf)
    }
}
