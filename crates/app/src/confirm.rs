//! The rules of a confirmation in the app (Ask mode). The alert itself is
//! AppKit (`imp/alert.rs`); what an answer means is decided here.
//!
//! The alert takes focus from the app the agent works in. After the answer
//! that app must be in front again before the agent goes on, or the
//! approved command would land in the wrong window. So a yes counts only
//! when the app came back (the same rule as the terminal's confirmer).

use std::time::Duration;

/// Alert buttons, in the order they are added. The first is the default
/// (Return), so the default is no.
pub const NO_BUTTON: &str = "Don't Run";
pub const YES_BUTTON: &str = "Run It";
pub const TITLE: &str = "Run this step?";

/// How long a returned app gets before the approved command runs.
pub const SETTLE_AFTER_RETURN: Duration = Duration::from_millis(150);

/// The answer the agent gets: `yes` only when the app the task works in
/// (`return_to`) came back to the front. The app is brought back after a
/// no too, so the agent's next frame shows it.
pub fn settle_answer(yes: bool, return_to: Option<i32>, activate: &dyn Fn(i32) -> bool) -> bool {
    let back = match return_to {
        Some(pid) => activate(pid),
        None => false,
    };
    if back && yes {
        std::thread::sleep(SETTLE_AFTER_RETURN);
    }
    yes && back
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn yes_counts_only_when_the_app_came_back() {
        assert!(settle_answer(true, Some(1), &|_| true));
        assert!(!settle_answer(true, Some(1), &|_| false));
        assert!(!settle_answer(true, None, &|_| true));
    }

    #[test]
    fn no_is_no_but_still_returns_focus() {
        let called = Cell::new(false);
        assert!(!settle_answer(false, Some(7), &|pid| {
            called.set(pid == 7);
            true
        }));
        assert!(called.get());
    }
}
