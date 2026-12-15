//! A result handed from the main thread to a worker that waits for it with
//! a timeout, where a late job must not run at all.
//!
//! Review round 2, H2.5: switching the input source runs on the main queue
//! while a worker waits. When the wait timed out, the job still ran later,
//! switched the user's keyboard to an ASCII source, and nobody held what
//! to switch back to. With a [`Handoff`] the job and the waiter's "I gave
//! up" exclude each other: either the job runs and its result is
//! delivered, or the waiter gave up first and the job never runs.
//! Platform-free; the main-queue part is in `imp::on_main_unless_late`.

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

enum Slot<T> {
    Waiting,
    Done(T),
    Abandoned,
    Taken,
}

/// One hand-off. Share it in an `Arc` between the job and the waiter.
pub struct Handoff<T> {
    slot: Mutex<Slot<T>>,
    ready: Condvar,
}

impl<T> Default for Handoff<T> {
    fn default() -> Self {
        Self {
            slot: Mutex::new(Slot::Waiting),
            ready: Condvar::new(),
        }
    }
}

impl<T> Handoff<T> {
    fn lock(&self) -> MutexGuard<'_, Slot<T>> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The job's side: run `f` unless the waiter already gave up, and
    /// deliver its result. The lock is held while `f` runs, so a waiter
    /// whose time runs out meanwhile still receives the result. Returns
    /// whether `f` ran.
    pub fn run(&self, f: impl FnOnce() -> T) -> bool {
        let mut slot = self.lock();
        if !matches!(*slot, Slot::Waiting) {
            return false;
        }
        *slot = Slot::Done(f());
        self.ready.notify_all();
        true
    }

    /// The waiter's side: the result, or `None` after `timeout`. From then
    /// on the job will not run.
    pub fn wait(&self, timeout: Duration) -> Option<T> {
        let slot = self.lock();
        let (mut slot, _) = self
            .ready
            .wait_timeout_while(slot, timeout, |s| matches!(s, Slot::Waiting))
            .unwrap_or_else(|e| e.into_inner());
        match std::mem::replace(&mut *slot, Slot::Taken) {
            Slot::Done(v) => Some(v),
            Slot::Waiting | Slot::Abandoned => {
                *slot = Slot::Abandoned;
                None
            }
            Slot::Taken => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn r2_h2_a_job_that_comes_too_late_never_runs() {
        let h = Handoff::<u32>::default();
        assert_eq!(h.wait(Duration::from_millis(1)), None);
        let ran = AtomicBool::new(false);
        assert!(!h.run(|| {
            ran.store(true, Ordering::SeqCst);
            7
        }));
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[test]
    fn r2_h2_a_job_in_time_is_delivered_once() {
        let h = Handoff::<u32>::default();
        assert!(h.run(|| 7));
        assert!(!h.run(|| 8));
        assert_eq!(h.wait(Duration::ZERO), Some(7));
        assert_eq!(h.wait(Duration::ZERO), None);
    }

    #[test]
    fn r2_h2_a_job_that_started_before_the_timeout_is_still_delivered() {
        let h = Arc::new(Handoff::<u32>::default());
        let job = Arc::clone(&h);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || {
            job.run(|| {
                let _ = started_tx.send(());
                std::thread::sleep(Duration::from_millis(50));
                9
            })
        });
        let _ = started_rx.recv();
        // The wait is shorter than the job, but the job holds the slot.
        assert_eq!(h.wait(Duration::from_millis(1)), Some(9));
        assert!(t.join().unwrap_or(false));
    }
}
