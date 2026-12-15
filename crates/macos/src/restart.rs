//! When the microphone engine restarts after an audio configuration change
//! and when it gives up. Platform-free.
//!
//! Review round 2, M4: any `AVAudioEngineConfigurationChangeNotification`
//! ended the stream for good. Starting the engine with Bluetooth
//! headphones can switch the headset profile and post that notification
//! within the first second, and plugging in headphones posts it too. The
//! engine is restarted instead; the stream ends only after repeated
//! failures.

use std::collections::VecDeque;

/// The window in which failures and restarts are counted, seconds.
pub const WINDOW_S: f64 = 10.0;
/// Failed restarts within [`WINDOW_S`] that end the stream.
pub const MAX_FAILURES: usize = 3;
/// Restarts (failed or not) within [`WINDOW_S`] that end the stream: a
/// device that changes its configuration on every start would otherwise
/// restart for ever.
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
    /// Record one restart at `now` (seconds, monotonic) and whether it
    /// worked. Returns true when the stream should end.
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
    fn r2_m4_a_change_restarts_instead_of_ending() {
        let mut p = RestartPolicy::default();
        assert!(!p.record(0.5, true));
        assert!(!p.record(30.0, true));
    }

    #[test]
    fn r2_m4_three_failures_within_ten_seconds_end_the_stream() {
        let mut p = RestartPolicy::default();
        assert!(!p.record(0.0, false));
        assert!(!p.record(4.0, false));
        assert!(p.record(9.0, false));
        let mut spread = RestartPolicy::default();
        assert!(!spread.record(0.0, false));
        assert!(!spread.record(6.0, false));
        // The first failure is more than 10 s old by now.
        assert!(!spread.record(12.0, false));
    }

    #[test]
    fn r2_m4_endless_successful_restarts_also_end() {
        let mut p = RestartPolicy::default();
        let ends: Vec<bool> = (0..MAX_RESTARTS)
            .map(|i| p.record(i as f64 * 0.5, true))
            .collect();
        assert_eq!(ends.iter().filter(|e| **e).count(), 1);
        assert_eq!(ends.last(), Some(&true));
    }
}
