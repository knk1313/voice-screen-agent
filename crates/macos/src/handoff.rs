//! メインスレッドからワーカーへ渡す結果。ワーカーはタイムアウトつきで待ち、
//! 遅れたジョブはまったく実行してはならない。
//!
//! 入力ソースの切り替えは、ワーカーが待っている間にメインキューで実行される。
//! 待ちがタイムアウトした後にもジョブが遅れて実行されると、ユーザーのキーボードが
//! ASCII のソースに切り替わり、何に戻せばよいかを誰も持っていなかった。[`Handoff`] を
//! 使えば、ジョブと、待つ側の「諦めた」は互いに排他になる。ジョブが実行されて結果が
//! 届くか、待つ側が先に諦めてジョブは実行されないか、のどちらかである。
//! プラットフォーム非依存。メインキュー側は `imp::on_main_unless_late` にある。

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

enum Slot<T> {
    Waiting,
    Done(T),
    Abandoned,
    Taken,
}

/// 1回の受け渡し。ジョブと待つ側の間で `Arc` に入れて共有する。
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

    /// ジョブの側。待つ側がすでに諦めていなければ `f` を実行し、その結果を渡す。
    /// `f` の実行中はロックを保持するので、その間に時間切れになる待つ側も、結果は
    /// 受け取れる。`f` が実行されたかを返す。
    pub fn run(&self, f: impl FnOnce() -> T) -> bool {
        let mut slot = self.lock();
        if !matches!(*slot, Slot::Waiting) {
            return false;
        }
        *slot = Slot::Done(f());
        self.ready.notify_all();
        true
    }

    /// 待つ側。結果を返すか、`timeout` の後は `None` を返す。それ以降、ジョブは
    /// 実行されない。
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
    fn a_job_that_comes_too_late_never_runs() {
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
    fn a_job_in_time_is_delivered_once() {
        let h = Handoff::<u32>::default();
        assert!(h.run(|| 7));
        assert!(!h.run(|| 8));
        assert_eq!(h.wait(Duration::ZERO), Some(7));
        assert_eq!(h.wait(Duration::ZERO), None);
    }

    #[test]
    fn a_job_that_started_before_the_timeout_is_still_delivered() {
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
        // 待ち時間はジョブより短いが、ジョブがスロットを保持している。
        assert_eq!(h.wait(Duration::from_millis(1)), Some(9));
        assert!(t.join().unwrap_or(false));
    }
}
