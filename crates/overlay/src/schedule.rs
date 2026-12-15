//! When the main loop must look again, without polling.
//!
//! Messages wake the loop themselves (see [`crate::handle`]). Apart from
//! them, only two things are time-based: re-reading the screen layout
//! (displays added, moved, removed) and expiring timed parts of the scene
//! (the said text, a `done`/`error` state line). The loop sleeps until the
//! earlier of the two. Times are scene seconds since the loop started.

/// How often the screen layout is re-read, in seconds.
pub const SCREEN_CHECK_SECONDS: f64 = 1.0;

/// How long the loop may sleep at time `now`: until the scene's next
/// expiry or the next screen check, whichever comes first. Zero when one is
/// already due; never negative or NaN.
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
    fn h3_idle_loop_sleeps_until_the_screen_check_not_a_tick() {
        // Nothing scheduled in the scene: the only wake-up is the 1 s
        // screen check (before: a 33 ms tick forever).
        assert_eq!(wait_seconds(10.0, None, 11.0), 1.0);
        assert_eq!(wait_seconds(10.25, None, 11.0), 0.75);
    }

    #[test]
    fn wait_table() {
        let cases: &[(f64, Option<f64>, f64, f64)] = &[
            // An expiry before the screen check wins.
            (10.0, Some(10.4), 11.0, 0.4),
            // An expiry after the screen check waits for the check first.
            (10.0, Some(14.0), 11.0, 1.0),
            // Something already due: do not sleep.
            (10.0, Some(9.0), 11.0, 0.0),
            (12.0, None, 11.0, 0.0),
            // Never longer than one screen check, even with a far check.
            (0.0, None, 1e9, SCREEN_CHECK_SECONDS),
            // Bad clock values never produce a negative or NaN wait.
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
