//! kill switch のパターン: 短い時間内に Escape を2回押す。

/// 1回目の Escape に続いて2回目が来なければならない秒数。
const WINDOW_SECS: f64 = 1.0;

/// 1秒以内の Esc 2回押しを検出する。純粋なロジックで、時刻は呼び出し側が渡す。
#[derive(Clone, Debug, Default)]
pub(crate) struct EscDetector {
    last: Option<f64>,
}

impl EscDetector {
    /// 時刻 `t`(秒、単調増加)の Escape キーダウンを渡す。1秒以内(境界を含む)に
    /// 2回目の Esc が来たとき true を返す。発火すると検出器をリセットするので、
    /// 続けて3回押したときは3回目から新しい組が始まる。
    pub(crate) fn on_escape(&mut self, t: f64) -> bool {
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
        let mut d = EscDetector::default();
        assert!(!d.on_escape(10.0));
        assert!(d.on_escape(10.4));
    }

    #[test]
    fn exactly_one_second_still_triggers() {
        let mut d = EscDetector::default();
        assert!(!d.on_escape(5.0));
        assert!(d.on_escape(6.0));
    }

    #[test]
    fn too_slow_starts_a_new_window() {
        let mut d = EscDetector::default();
        assert!(!d.on_escape(5.0));
        assert!(!d.on_escape(6.01));
        assert!(d.on_escape(6.5));
    }

    #[test]
    fn trigger_resets_so_third_press_does_not_fire() {
        let mut d = EscDetector::default();
        assert!(!d.on_escape(1.0));
        assert!(d.on_escape(1.2));
        assert!(!d.on_escape(1.4));
        assert!(d.on_escape(1.6));
    }

    #[test]
    fn time_going_backwards_does_not_trigger() {
        let mut d = EscDetector::default();
        assert!(!d.on_escape(5.0));
        assert!(!d.on_escape(4.5));
    }
}
