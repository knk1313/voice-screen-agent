//! 単調増加のセッション時計。セッション開始からの秒数。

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

    /// 別の場所で取った `Instant` に対するセッション秒。
    pub fn at(&self, instant: Instant) -> f64 {
        instant.saturating_duration_since(self.t0).as_secs_f64()
    }
}

impl Default for SessionClock {
    fn default() -> Self {
        Self::new()
    }
}
