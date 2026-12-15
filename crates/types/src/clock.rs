//! Monotonic session clock: seconds since the session started.

use std::time::Instant;

#[derive(Clone, Copy, Debug)]
pub struct SessionClock {
    t0: Instant,
}

impl SessionClock {
    pub fn new() -> Self {
        Self { t0: Instant::now() }
    }

    pub fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// Session seconds for an `Instant` taken elsewhere.
    pub fn at(&self, instant: Instant) -> f64 {
        instant.saturating_duration_since(self.t0).as_secs_f64()
    }
}

impl Default for SessionClock {
    fn default() -> Self {
        Self::new()
    }
}
