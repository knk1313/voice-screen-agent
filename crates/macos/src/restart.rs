//! オーディオ構成の変更の後、マイクのエンジンがいつ再起動し、いつ諦めるか。
//! プラットフォーム非依存。
//!
//! 以前は `AVAudioEngineConfigurationChangeNotification` が来るたびに、ストリームが
//! 完全に終了していた。Bluetooth のヘッドホンでエンジンを起動すると、ヘッドセットの
//! プロファイルが切り替わり、最初の1秒以内にその通知が post されることがある。
//! ヘッドホンを挿したときにも post される。そのため代わりにエンジンを再起動し、
//! ストリームは失敗が繰り返された後でだけ終了する。

use std::collections::VecDeque;

/// 失敗と再起動を数える期間(秒)。
pub const WINDOW_S: f64 = 10.0;
/// ストリームを終了させる、[`WINDOW_S`] 内の再起動の失敗回数。
pub const MAX_FAILURES: usize = 3;
/// ストリームを終了させる、[`WINDOW_S`] 内の再起動回数(失敗したかどうかを問わない)。
/// 起動のたびに構成を変えるデバイスがあると、そうでなければ再起動が永遠に続くため。
pub const MAX_RESTARTS: usize = 8;

#[derive(Debug, Default)]
pub struct RestartPolicy {
    failures: VecDeque<f64>,
    restarts: VecDeque<f64>,
}

fn prune(q: &mut VecDeque<f64>, now: f64) {
    while q.front().is_some_and(|t| now - *t > WINDOW_S) {
        q.pop_front();
    }
}

impl RestartPolicy {
    /// `now`(秒、単調増加)での再起動を1回記録し、成功したかどうかも記録する。
    /// ストリームを終了すべきときは true を返す。
    pub fn record(&mut self, now: f64, ok: bool) -> bool {
        prune(&mut self.failures, now);
        prune(&mut self.restarts, now);
        self.restarts.push_back(now);
        if !ok {
            self.failures.push_back(now);
        }
        self.failures.len() >= MAX_FAILURES || self.restarts.len() >= MAX_RESTARTS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_restarts_instead_of_ending() {
        let mut p = RestartPolicy::default();
        assert!(!p.record(0.5, true));
        assert!(!p.record(30.0, true));
    }

    #[test]
    fn three_failures_within_ten_seconds_end_the_stream() {
        let mut p = RestartPolicy::default();
        assert!(!p.record(0.0, false));
        assert!(!p.record(4.0, false));
        assert!(p.record(9.0, false));
        let mut spread = RestartPolicy::default();
        assert!(!spread.record(0.0, false));
        assert!(!spread.record(6.0, false));
        // 最初の失敗は、この時点で10秒以上前になっている。
        assert!(!spread.record(12.0, false));
    }

    #[test]
    fn endless_successful_restarts_also_end() {
        let mut p = RestartPolicy::default();
        let ends: Vec<bool> = (0..MAX_RESTARTS)
            .map(|i| p.record(i as f64 * 0.5, true))
            .collect();
        assert_eq!(ends.iter().filter(|e| **e).count(), 1);
        assert_eq!(ends.last(), Some(&true));
    }
}
