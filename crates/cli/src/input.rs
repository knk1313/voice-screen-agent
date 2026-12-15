//! A process-wide handle on the live input backend, so the kill switch can
//! release held keys and buttons even when the run is stuck or the process
//! is about to exit (second Ctrl-C, SIGTERM, SIGHUP, a panic).
//!
//! The executor posts through [`SharedInput::install`]'s handle; every
//! posted event updates what is held per target. [`SharedInput::release_all`]
//! posts the releases (`vsa_act::release_all_events`) from any thread, and
//! [`SharedInput::shutdown`] also drops the backend, which on macOS must
//! happen while the main thread still services its queue.

use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use vsa_act::release_all_events;
use vsa_types::{HeldState, InputBackend, InputError, OsEvent, PostTarget};

#[derive(Default)]
struct Inner {
    backend: Option<Box<dyn InputBackend>>,
    /// What each target holds, from the events that were posted.
    held: Vec<(PostTarget, HeldState)>,
}

/// Clone freely: all clones share one backend.
#[derive(Clone, Default)]
pub struct SharedInput {
    inner: Arc<Mutex<Inner>>,
}

/// Update `held` from one event that was posted.
pub fn track(held: &mut HeldState, ev: &OsEvent) {
    match ev {
        OsEvent::KeyDown { key, .. } => {
            if !held.keys.contains(key) {
                held.keys.push(key.clone());
            }
        }
        OsEvent::KeyUp { key, .. } => held.keys.retain(|k| k != key),
        OsEvent::MouseDown { button, .. } => held.button = Some(*button),
        OsEvent::MouseUp { button, .. } if held.button == Some(*button) => held.button = None,
        _ => {}
    }
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl SharedInput {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hold `backend` and return the handle the executor posts through.
    pub fn install(&self, backend: Box<dyn InputBackend>) -> Box<dyn InputBackend> {
        let name = backend.name().to_owned();
        lock(&self.inner).backend = Some(backend);
        Box::new(Handle {
            inner: Arc::clone(&self.inner),
            name,
        })
    }

    /// Post the release of everything held, on every target. Waits at most
    /// `wait` for the backend (it may be posting); never blocks longer, so
    /// it is safe from a panic hook. Returns the number of events posted.
    pub fn release_all(&self, wait: Duration) -> usize {
        let Some(mut inner) = try_lock_for(&self.inner, wait) else {
            return 0;
        };
        let Inner { backend, held } = &mut *inner;
        let Some(backend) = backend.as_mut() else {
            held.clear();
            return 0;
        };
        let mut posted = 0;
        for (target, state) in held.iter_mut() {
            for ev in release_all_events(state) {
                if backend.post(&ev, *target).is_ok() {
                    posted += 1;
                }
            }
        }
        held.clear();
        posted
    }

    /// Release everything and drop the backend. Later posts fail.
    pub fn shutdown(&self, wait: Duration) {
        self.release_all(wait);
        let backend = try_lock_for(&self.inner, wait).and_then(|mut i| i.backend.take());
        drop(backend);
    }
}

fn try_lock_for(m: &Mutex<Inner>, wait: Duration) -> Option<MutexGuard<'_, Inner>> {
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
    inner: Arc<Mutex<Inner>>,
    name: String,
}

impl InputBackend for Handle {
    fn name(&self) -> &str {
        &self.name
    }

    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
        let mut inner = lock(&self.inner);
        let Inner { backend, held } = &mut *inner;
        let backend = backend
            .as_mut()
            .ok_or_else(|| InputError::Failed("input is shut down".to_owned()))?;
        backend.post(event, target)?;
        match held.iter_mut().find(|(t, _)| *t == target) {
            Some((_, state)) => track(state, event),
            None => {
                let mut state = HeldState::default();
                track(&mut state, event);
                held.push((target, state));
            }
        }
        Ok(())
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

    fn mouse(down: bool, button: MouseButton) -> OsEvent {
        let at = Some(GlobalPoint::new(1.0, 1.0));
        let flags = Modifiers::empty();
        if down {
            OsEvent::MouseDown {
                at,
                button,
                click_state: 1,
                flags,
            }
        } else {
            OsEvent::MouseUp {
                at,
                button,
                click_state: 1,
                flags,
            }
        }
    }

    #[test]
    fn tracking_follows_posted_events() {
        let mut h = HeldState::default();
        track(&mut h, &down("cmd"));
        track(&mut h, &down("shift"));
        track(&mut h, &down("cmd"));
        track(&mut h, &mouse(true, MouseButton::Right));
        assert_eq!(h.keys, vec![key("cmd"), key("shift")]);
        // A left up does not release the held right button.
        track(&mut h, &mouse(false, MouseButton::Left));
        assert_eq!(h.button, Some(MouseButton::Right));
        track(
            &mut h,
            &OsEvent::KeyUp {
                key: key("cmd"),
                flags: Modifiers::empty(),
            },
        );
        track(&mut h, &mouse(false, MouseButton::Right));
        assert_eq!(h.keys, vec![key("shift")]);
        assert_eq!(h.button, None);
    }

    #[test]
    fn h3_release_all_posts_the_releases_per_target_from_outside() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(rec.clone()));
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        handle
            .post(&mouse(true, MouseButton::Left), PostTarget::Process(7))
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
        // Nothing is held any more.
        assert_eq!(shared.release_all(Duration::ZERO), 0);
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
    fn release_gives_up_when_the_backend_is_busy() {
        let shared = SharedInput::new();
        let _h = shared.install(Box::new(RecordingBackend::new()));
        let guard = lock(&shared.inner);
        let t = Instant::now();
        assert_eq!(shared.release_all(Duration::from_millis(30)), 0);
        assert!(t.elapsed() < Duration::from_secs(1));
        drop(guard);
    }
}
