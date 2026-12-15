//! The kill-switch pattern: Escape pressed twice within a short window.

/// Seconds within which the second Escape must follow the first.
const WINDOW_SECS: f64 = 1.0;

/// Detects Esc twice within one second. Pure logic: the caller supplies time.
#[derive(Clone, Debug, Default)]
pub struct EscDetector {
    last: Option<f64>,
}

impl EscDetector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed an Escape key-down at time `t` (seconds, monotonic). Returns true
    /// when this is the second Esc within one second (inclusive). A trigger
    /// resets the detector, so a third quick Esc starts a new pair.
    pub fn on_escape(&mut self, t: f64) -> bool {
        match self.last {
            Some(prev) if t >= prev && t - prev <= WINDOW_SECS => {
                self.last = None;
                true
            }
            _ => {
                self.last = Some(t);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_esc_within_window_triggers() {
        let mut d = EscDetector::new();
        assert!(!d.on_escape(10.0));
        assert!(d.on_escape(10.4));
    }

    #[test]
    fn exactly_one_second_still_triggers() {
        let mut d = EscDetector::new();
        assert!(!d.on_escape(5.0));
        assert!(d.on_escape(6.0));
    }

    #[test]
    fn too_slow_starts_a_new_window() {
        let mut d = EscDetector::new();
        assert!(!d.on_escape(5.0));
        assert!(!d.on_escape(6.01));
        assert!(d.on_escape(6.5));
    }

    #[test]
    fn trigger_resets_so_third_press_does_not_fire() {
        let mut d = EscDetector::new();
        assert!(!d.on_escape(1.0));
        assert!(d.on_escape(1.2));
        assert!(!d.on_escape(1.4));
        assert!(d.on_escape(1.6));
    }

    #[test]
    fn time_going_backwards_does_not_trigger() {
        let mut d = EscDetector::new();
        assert!(!d.on_escape(5.0));
        assert!(!d.on_escape(4.5));
    }
}
