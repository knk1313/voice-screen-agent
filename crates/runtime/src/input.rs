//! A process-wide handle on the live input backend, so the kill switch can
//! release held keys and buttons even when the run is stuck or the process
//! is about to exit (second Ctrl-C, SIGTERM, SIGHUP, SIGQUIT, Ctrl-Z, a
//! panic).
//!
//! The executor posts through [`SharedInput::install`]'s handle; every
//! posted event updates what is held per target ([`HeldState::apply`]).
//! What is held lives under its own lock, which is only ever taken to copy
//! or update it, never while posting. So [`SharedInput::release_all`] can
//! always see it: when the backend is busy (a post may wait on the main
//! thread) or its holder panicked, the releases go out through a fresh
//! backend from the fallback factory instead.
//!
//! [`SharedInput::shutdown`] also drops the backend, which on macOS must
//! happen while the main thread still services its queue.

use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use vsa_act::release_all_events;
use vsa_types::{HeldState, InputBackend, InputError, OsEvent, PostTarget};

/// Makes a fresh backend for releases when the installed one is busy.
pub type FallbackBackend = Arc<dyn Fn() -> Option<Box<dyn InputBackend>> + Send + Sync>;

/// What each target holds, from the events that were posted.
type Held = Vec<(PostTarget, HeldState)>;

/// Clone freely: all clones share one backend.
#[derive(Clone, Default)]
pub struct SharedInput {
    backend: Arc<Mutex<Option<Box<dyn InputBackend>>>>,
    held: Arc<Mutex<Held>>,
    fallback: Option<FallbackBackend>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The releases for everything in `held`, per target.
fn releases(held: &Held) -> Vec<(OsEvent, PostTarget)> {
    held.iter()
        .flat_map(|(target, state)| {
            release_all_events(&mut state.clone())
                .into_iter()
                .map(move |e| (e, *target))
        })
        .collect()
}

/// Post `events`, then settle the backend. The number that went out.
fn post_all(backend: &mut dyn InputBackend, events: &[(OsEvent, PostTarget)]) -> usize {
    let posted = events
        .iter()
        .filter(|(e, t)| backend.post(e, *t).is_ok())
        .count();
    backend.settle();
    posted
}

impl SharedInput {
    pub fn new() -> Self {
        Self::default()
    }

    /// Use `fallback` to post releases when the installed backend is busy
    /// (the runtime passes a fresh `CgEventBackend`).
    pub fn with_fallback(mut self, fallback: FallbackBackend) -> Self {
        self.fallback = Some(fallback);
        self
    }

    /// Hold `backend` and return the handle the executor posts through.
    pub fn install(&self, backend: Box<dyn InputBackend>) -> Box<dyn InputBackend> {
        let name = backend.name().to_owned();
        *lock(&self.backend) = Some(backend);
        Box::new(Handle {
            backend: Arc::clone(&self.backend),
            held: Arc::clone(&self.held),
            name,
        })
    }

    /// Another handle on the installed backend (a new task's executor).
    /// Posts fail while nothing is installed.
    pub fn handle(&self) -> Box<dyn InputBackend> {
        let name = lock(&self.backend)
            .as_ref()
            .map_or_else(|| "shared".to_owned(), |b| b.name().to_owned());
        Box::new(Handle {
            backend: Arc::clone(&self.backend),
            held: Arc::clone(&self.held),
            name,
        })
    }

    /// True when a backend is installed (a live session).
    pub fn is_installed(&self) -> bool {
        lock(&self.backend).is_some()
    }

    /// What is held now, per target (a copy).
    pub fn held(&self) -> Vec<(PostTarget, HeldState)> {
        lock(&self.held).clone()
    }

    /// Post the release of everything held, on every target, then settle
    /// the backend. Waits at most `wait` for the backend (it may be
    /// posting); when it stays busy, posts through the fallback backend.
    /// Never blocks longer, so it is safe from a panic hook. Returns the
    /// number of events posted. With nothing held the backend is still
    /// settled: a `type` cut short holds no key but may have switched the
    /// keyboard input source, which settling gives back.
    pub fn release_all(&self, wait: Duration) -> usize {
        let events = releases(&lock(&self.held));
        if events.is_empty() {
            if let Some(mut slot) = try_lock_for(&self.backend, wait)
                && let Some(backend) = slot.as_mut()
            {
                backend.settle();
            }
            return 0;
        }
        let posted = match try_lock_for(&self.backend, wait) {
            Some(mut slot) => match slot.as_mut() {
                Some(backend) => post_all(backend.as_mut(), &events),
                None => 0,
            },
            None => match self.fallback.as_ref().and_then(|make| make()) {
                Some(mut backend) => post_all(backend.as_mut(), &events),
                // Nothing could post: keep the record for a later try.
                None => return 0,
            },
        };
        lock(&self.held).clear();
        posted
    }

    /// Release everything and drop the backend. Later posts fail.
    pub fn shutdown(&self, wait: Duration) {
        self.release_all(wait);
        let backend = try_lock_for(&self.backend, wait).and_then(|mut b| b.take());
        drop(backend);
    }
}

fn try_lock_for<T>(m: &Mutex<T>, wait: Duration) -> Option<MutexGuard<'_, T>> {
    let end = Instant::now() + wait;
    loop {
        match m.try_lock() {
            Ok(g) => return Some(g),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// What the executor holds: posts through the shared backend.
struct Handle {
    backend: Arc<Mutex<Option<Box<dyn InputBackend>>>>,
    held: Arc<Mutex<Held>>,
    name: String,
}

impl InputBackend for Handle {
    fn name(&self) -> &str {
        &self.name
    }

    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
        let mut slot = lock(&self.backend);
        let backend = slot
            .as_mut()
            .ok_or_else(|| InputError::Failed("input is shut down".to_owned()))?;
        backend.post(event, target)?;
        let mut held = lock(&self.held);
        match held.iter_mut().find(|(t, _)| *t == target) {
            Some((_, state)) => state.apply(event),
            None => {
                let mut state = HeldState::default();
                state.apply(event);
                held.push((target, state));
            }
        }
        Ok(())
    }

    fn settle(&mut self) {
        if let Some(backend) = lock(&self.backend).as_mut() {
            backend.settle();
        }
    }
}

#[cfg(test)]
mod tests {
    use vsa_act::RecordingBackend;
    use vsa_types::{GlobalPoint, Key, Modifiers, MouseButton};

    use super::*;

    fn key(name: &str) -> Key {
        Key::canonical(name).expect("key")
    }

    fn down(k: &str) -> OsEvent {
        OsEvent::KeyDown {
            key: key(k),
            flags: Modifiers::empty(),
        }
    }

    fn mouse_down(button: MouseButton) -> OsEvent {
        OsEvent::MouseDown {
            at: Some(GlobalPoint::new(1.0, 1.0)),
            button,
            click_state: 1,
            flags: Modifiers::empty(),
        }
    }

    #[test]
    fn held_input_follows_posted_events_per_target() {
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(RecordingBackend::new()));
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        handle
            .post(&mouse_down(MouseButton::Right), PostTarget::Process(7))
            .expect("post");
        let held = shared.held();
        assert_eq!(held.len(), 2);
        assert_eq!(held[0].1.keys, vec![key("cmd")]);
        assert_eq!(held[1].1.button, Some(MouseButton::Right));
    }

    #[test]
    fn release_all_posts_the_releases_per_target_from_outside_and_settles() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(rec.clone()));
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        handle
            .post(&mouse_down(MouseButton::Left), PostTarget::Process(7))
            .expect("post");
        rec.clear();
        let n = shared.clone().release_all(Duration::from_millis(50));
        assert_eq!(n, 2);
        let posted = rec.posted_with_targets();
        assert!(
            posted
                .iter()
                .any(|(e, t)| matches!(e, OsEvent::KeyUp { .. }) && *t == PostTarget::Hid)
        );
        assert!(
            posted
                .iter()
                .any(|(e, t)| matches!(e, OsEvent::MouseUp { .. }) && *t == PostTarget::Process(7))
        );
        assert_eq!(rec.settles(), 1, "the release path settles the backend");
        // Nothing is held any more.
        assert_eq!(shared.release_all(Duration::ZERO), 0);
    }

    #[test]
    fn release_all_settles_even_when_nothing_is_held() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let _handle = shared.install(Box::new(rec.clone()));
        assert_eq!(shared.release_all(Duration::from_millis(50)), 0);
        assert!(rec.posted().is_empty());
        assert_eq!(rec.settles(), 1, "the input source is given back");
    }

    #[test]
    fn the_handle_passes_settle_on_to_the_backend() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(rec.clone()));
        handle.settle();
        assert_eq!(rec.settles(), 1);
    }

    #[test]
    fn a_second_handle_posts_through_the_same_backend_and_held_state() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut first = shared.install(Box::new(rec.clone()));
        first.post(&down("cmd"), PostTarget::Hid).expect("post");
        drop(first);
        let mut second = shared.handle();
        second.post(&down("shift"), PostTarget::Hid).expect("post");
        assert_eq!(rec.posted().len(), 2);
        assert_eq!(shared.held()[0].1.keys.len(), 2);
        assert!(shared.is_installed());
        assert!(
            SharedInput::new()
                .handle()
                .post(&down("a"), PostTarget::Hid)
                .is_err()
        );
    }

    #[test]
    fn shutdown_drops_the_backend_and_later_posts_fail() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(rec.clone()));
        handle.post(&down("option"), PostTarget::Hid).expect("post");
        shared.shutdown(Duration::from_millis(50));
        assert!(matches!(rec.posted().last(), Some(OsEvent::KeyUp { .. })));
        assert!(handle.post(&down("a"), PostTarget::Hid).is_err());
        assert_eq!(shared.release_all(Duration::ZERO), 0);
    }

    #[test]
    fn a_busy_backend_is_bypassed_through_the_fallback() {
        let fresh = RecordingBackend::new();
        let made = fresh.clone();
        let shared = SharedInput::new().with_fallback(Arc::new(move || {
            Some(Box::new(made.clone()) as Box<dyn InputBackend>)
        }));
        let mut handle = shared.install(Box::new(RecordingBackend::new()));
        handle.post(&down("shift"), PostTarget::Hid).expect("post");
        // The executor is stuck inside a post: the backend lock is taken.
        let busy = lock(&shared.backend);
        let t = Instant::now();
        assert_eq!(shared.release_all(Duration::from_millis(30)), 1);
        assert!(t.elapsed() < Duration::from_secs(1));
        drop(busy);
        assert!(matches!(fresh.posted().as_slice(), [OsEvent::KeyUp { .. }]));
        assert_eq!(fresh.settles(), 1);
        assert!(shared.held().is_empty());
    }

    #[test]
    fn without_a_fallback_a_busy_backend_releases_nothing_and_does_not_block() {
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(RecordingBackend::new()));
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        let busy = lock(&shared.backend);
        let t = Instant::now();
        assert_eq!(shared.release_all(Duration::from_millis(30)), 0);
        assert!(t.elapsed() < Duration::from_secs(1));
        drop(busy);
    }
}
