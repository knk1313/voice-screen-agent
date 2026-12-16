//! メインループがいつ再確認すべきか。ポーリングはしない。
//!
//! メッセージはループ自身を起こす([`crate::handle`] を参照)。それ以外で時間に
//! 基づくものは2つだけである。画面レイアウトの再読み込み(ディスプレイの追加、移動、
//! 取り外し)と、シーンの時限つきの部分の失効(`say` のテキスト、`done`/`error` の
//! 状態行)。ループは2つのうち早いほうまで sleep する。時刻はループ開始からの
//! シーン秒数。

/// 画面レイアウトを再読み込みする間隔(秒)。
pub const SCREEN_CHECK_SECONDS: f64 = 1.0;

/// 時刻 `now` にループが sleep してよい長さ。シーンの次の失効か次の画面チェックの
/// うち早いほうまで。すでに期限が来ているものがあれば0。負の値や NaN にはならない。
pub fn wait_seconds(now: f64, next_expiry: Option<f64>, next_screen_check: f64) -> f64 {
    let deadline = match next_expiry {
        Some(t) if t < next_screen_check => t,
        _ => next_screen_check,
    };
    let wait = deadline - now;
    if wait.is_finite() && wait > 0.0 {
        wait.min(SCREEN_CHECK_SECONDS)
    } else if wait.is_nan() {
        0.0
    } else {
        wait.clamp(0.0, SCREEN_CHECK_SECONDS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_loop_sleeps_until_the_screen_check_not_a_tick() {
        // シーンに予定がない場合、起きる契機は1秒ごとの画面チェックだけになる
        // (以前は33ms の tick が延々と続いていた)。
        assert_eq!(wait_seconds(10.0, None, 11.0), 1.0);
        assert_eq!(wait_seconds(10.25, None, 11.0), 0.75);
    }

    #[test]
    fn wait_table() {
        let cases: &[(f64, Option<f64>, f64, f64)] = &[
            // 画面チェックより前の失効が優先される。
            (10.0, Some(10.4), 11.0, 0.4),
            // 画面チェックより後の失効は、先に画面チェックを待つ。
            (10.0, Some(14.0), 11.0, 1.0),
            // すでに期限が来ているものがあれば sleep しない。
            (10.0, Some(9.0), 11.0, 0.0),
            (12.0, None, 11.0, 0.0),
            // 画面チェックが遠くても、画面チェック1回分より長くはならない。
            (0.0, None, 1e9, SCREEN_CHECK_SECONDS),
            // 不正な時刻の値でも、負の待ち時間や NaN の待ち時間にはならない。
            (f64::NAN, None, 11.0, 0.0),
            (0.0, Some(f64::NAN), 0.5, 0.5),
            (0.0, None, f64::INFINITY, SCREEN_CHECK_SECONDS),
        ];
        for &(now, expiry, check, want) in cases {
            let got = wait_seconds(now, expiry, check);
            assert!(
                (got - want).abs() < 1e-9,
                "now {now} expiry {expiry:?} check {check}: got {got}, want {want}"
            );
        }
    }
}
