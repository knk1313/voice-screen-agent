//! An input backend that posts nothing and remembers everything.

use std::sync::{Arc, Mutex, MutexGuard};

use vsa_types::{InputBackend, InputError, OsEvent, PostTarget};

#[derive(Default)]
struct State {
    posted: Vec<(OsEvent, PostTarget)>,
    /// `(posted count at which to fail, message)`; fires once.
    fail: Option<(usize, String)>,
    /// How many times [`InputBackend::settle`] was called.
    settles: usize,
}

/// Records the events it is asked to post. Clones share one log, so a test
/// can hand a clone to an executor and keep one to look at.
#[derive(Clone, Default)]
pub struct RecordingBackend {
    state: Arc<Mutex<State>>,
}

impl RecordingBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Make the post that would be number `n` (0-based, counting recorded
    /// events) fail once with `InputError::Failed(message)`; later posts
    /// succeed again, so tests can see what an executor does afterwards.
    pub fn fail_at(self, n: usize, message: &str) -> Self {
        self.lock().fail = Some((n, message.to_owned()));
        self
    }

    /// Every event posted so far, in order.
    pub fn posted(&self) -> Vec<OsEvent> {
        self.lock().posted.iter().map(|(e, _)| e.clone()).collect()
    }

    /// Every event with the target it was posted to.
    pub fn posted_with_targets(&self) -> Vec<(OsEvent, PostTarget)> {
        self.lock().posted.clone()
    }

    /// How many times the backend was settled (end of a command).
    pub fn settles(&self) -> usize {
        self.lock().settles
    }

    /// Forget what was recorded.
    pub fn clear(&self) {
        self.lock().posted.clear();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl InputBackend for RecordingBackend {
    fn name(&self) -> &str {
        "recording"
    }

    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
        let mut state = self.lock();
        let due = state
            .fail
            .as_ref()
            .is_some_and(|(n, _)| *n == state.posted.len());
        if due && let Some((_, message)) = state.fail.take() {
            return Err(InputError::Failed(message));
        }
        state.posted.push((event.clone(), target));
        Ok(())
    }

    fn settle(&mut self) {
        self.lock().settles += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_the_log() {
        let mut a = RecordingBackend::new();
        let b = a.clone();
        assert!(a.post(&OsEvent::Sleep { ms: 1 }, PostTarget::Hid).is_ok());
        assert_eq!(b.posted(), vec![OsEvent::Sleep { ms: 1 }]);
        assert_eq!(
            b.posted_with_targets(),
            vec![(OsEvent::Sleep { ms: 1 }, PostTarget::Hid)]
        );
        b.clear();
        assert!(a.posted().is_empty());
    }

    #[test]
    fn injected_failure_fires_once() {
        let mut a = RecordingBackend::new().fail_at(1, "boom");
        let ev = OsEvent::Sleep { ms: 1 };
        assert!(a.post(&ev, PostTarget::Hid).is_ok());
        assert!(matches!(
            a.post(&ev, PostTarget::Hid),
            Err(InputError::Failed(m)) if m == "boom"
        ));
        assert!(a.post(&ev, PostTarget::Hid).is_ok());
        assert_eq!(a.posted().len(), 2);
    }
}
