//! Who is in control: the user or the agent.
//!
//! The arbiter sees every input event from the listen-only monitor. Events
//! the agent posted itself carry a tag and are ignored. Everything else is
//! the user: Esc twice stops the whole run, other input marks the user as
//! active and (in drive modes) interrupts the current turn.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vsa_types::{Activity, InputKind, InterruptFlag, ObservedInput, StopFlag};

use crate::esc::EscDetector;

/// Mouse-move events needed inside [`MOVE_WINDOW`] before motion counts as the
/// user. A bumped trackpad produces one or two; a hand on the mouse, many.
const MOVE_EVENTS: usize = 3;
/// Seconds within which those move events must fall.
const MOVE_WINDOW: f64 = 0.3;

/// What user input does to a running turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takeover {
    /// User input interrupts the turn (drive and dry-run modes).
    Interrupt,
    /// User input is only recorded; the agent keeps going (background and
    /// guide modes, where it does not share the pointer with the user).
    Ignore,
}

#[derive(Default)]
struct State {
    esc: EscDetector,
    moves: VecDeque<f64>,
    last_input: Option<Instant>,
}

/// Turns raw observed input into the stop flag, the interrupt flag and an
/// idle timer. Safe to call from any thread.
pub struct InputArbiter {
    stop: StopFlag,
    interrupt: InterruptFlag,
    takeover: Takeover,
    state: Mutex<State>,
}

impl InputArbiter {
    pub fn new(stop: StopFlag, interrupt: InterruptFlag, takeover: Takeover) -> Self {
        Self {
            stop,
            interrupt,
            takeover,
            state: Mutex::new(State::default()),
        }
    }

    /// Feed one observed input event.
    pub fn handle(&self, input: ObservedInput) {
        self.handle_at(input, Instant::now());
    }

    fn handle_at(&self, input: ObservedInput, now: Instant) {
        if input.tagged {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());

        if input.is_escape && input.kind == InputKind::KeyDown {
            let stop = st.esc.on_escape(input.t);
            st.last_input = Some(now);
            if stop {
                self.stop.trigger("Esc pressed twice");
            } else if self.takeover == Takeover::Interrupt {
                self.interrupt.set();
            }
            return;
        }

        let counts = match input.kind {
            InputKind::MouseMove => {
                while st.moves.front().is_some_and(|&t| input.t - t > MOVE_WINDOW) {
                    st.moves.pop_front();
                }
                st.moves.push_back(input.t);
                st.moves.len() >= MOVE_EVENTS
            }
            InputKind::KeyDown
            | InputKind::MouseDown
            | InputKind::MouseDrag
            | InputKind::Scroll => true,
        };
        if !counts {
            return;
        }
        st.last_input = Some(now);
        if self.takeover == Takeover::Interrupt {
            self.interrupt.set();
        }
    }

    fn idle_at(&self, now: Instant) -> Duration {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match st.last_input {
            Some(t) => now.saturating_duration_since(t),
            None => Duration::MAX,
        }
    }
}

impl Activity for InputArbiter {
    fn idle_for(&self) -> Duration {
        self.idle_at(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(kind: InputKind, t: f64) -> ObservedInput {
        ObservedInput {
            kind,
            is_escape: false,
            tagged: false,
            t,
        }
    }

    fn esc(t: f64) -> ObservedInput {
        ObservedInput {
            kind: InputKind::KeyDown,
            is_escape: true,
            tagged: false,
            t,
        }
    }

    fn arbiter(takeover: Takeover) -> (InputArbiter, StopFlag, InterruptFlag) {
        let stop = StopFlag::new();
        let interrupt = InterruptFlag::new();
        (
            InputArbiter::new(stop.clone(), interrupt.clone(), takeover),
            stop,
            interrupt,
        )
    }

    #[test]
    fn tagged_events_are_ignored_entirely() {
        let (a, stop, intr) = arbiter(Takeover::Interrupt);
        let t0 = Instant::now();
        for (i, kind) in [
            InputKind::KeyDown,
            InputKind::MouseDown,
            InputKind::Scroll,
            InputKind::MouseDrag,
        ]
        .into_iter()
        .enumerate()
        {
            a.handle_at(
                ObservedInput {
                    tagged: true,
                    ..input(kind, i as f64)
                },
                t0,
            );
        }
        a.handle_at(
            ObservedInput {
                tagged: true,
                ..esc(1.0)
            },
            t0,
        );
        a.handle_at(
            ObservedInput {
                tagged: true,
                ..esc(1.1)
            },
            t0,
        );
        assert!(!stop.is_stopped());
        assert!(!intr.is_set());
        assert_eq!(a.idle_at(t0), Duration::MAX);
    }

    #[test]
    fn tagged_escapes_do_not_pair_with_user_escape() {
        let (a, stop, _) = arbiter(Takeover::Interrupt);
        a.handle(ObservedInput {
            tagged: true,
            ..esc(1.0)
        });
        a.handle(esc(1.2));
        assert!(!stop.is_stopped());
    }

    #[test]
    fn esc_twice_stops_with_reason() {
        let (a, stop, _) = arbiter(Takeover::Ignore);
        a.handle(esc(1.0));
        assert!(!stop.is_stopped());
        a.handle(esc(1.5));
        assert!(stop.is_stopped());
        assert_eq!(stop.reason().as_deref(), Some("Esc pressed twice"));
    }

    #[test]
    fn esc_twice_too_slowly_does_not_stop() {
        let (a, stop, _) = arbiter(Takeover::Interrupt);
        a.handle(esc(1.0));
        a.handle(esc(2.5));
        assert!(!stop.is_stopped());
    }

    #[test]
    fn esc_key_up_style_events_are_not_escapes() {
        // `is_escape` only means something on a key-down.
        let (a, stop, _) = arbiter(Takeover::Ignore);
        a.handle(ObservedInput {
            kind: InputKind::MouseDown,
            is_escape: true,
            tagged: false,
            t: 1.0,
        });
        a.handle(ObservedInput {
            kind: InputKind::MouseDown,
            is_escape: true,
            tagged: false,
            t: 1.1,
        });
        assert!(!stop.is_stopped());
    }

    #[test]
    fn user_events_interrupt_when_takeover_is_interrupt() {
        for kind in [
            InputKind::KeyDown,
            InputKind::MouseDown,
            InputKind::MouseDrag,
            InputKind::Scroll,
        ] {
            let (a, _, intr) = arbiter(Takeover::Interrupt);
            a.handle(input(kind, 1.0));
            assert!(intr.is_set(), "{kind:?}");
            assert!(a.idle_for() < Duration::from_secs(5));
        }
    }

    #[test]
    fn first_escape_counts_as_user_input() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(esc(1.0));
        assert!(intr.is_set());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn ignore_takeover_records_activity_but_never_interrupts() {
        let (a, stop, intr) = arbiter(Takeover::Ignore);
        a.handle(input(InputKind::KeyDown, 1.0));
        a.handle(input(InputKind::MouseDown, 1.1));
        a.handle(esc(1.2));
        assert!(!intr.is_set());
        assert!(!stop.is_stopped());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn esc_twice_still_stops_under_ignore() {
        let (a, stop, intr) = arbiter(Takeover::Ignore);
        a.handle(esc(1.0));
        a.handle(esc(1.1));
        assert!(stop.is_stopped());
        assert!(!intr.is_set());
    }

    #[test]
    fn pointer_drift_is_tolerated() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(input(InputKind::MouseMove, 1.0));
        a.handle(input(InputKind::MouseMove, 1.1));
        assert!(!intr.is_set());
        assert_eq!(a.idle_for(), Duration::MAX, "drift is not activity");
    }

    #[test]
    fn three_moves_within_window_count() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(input(InputKind::MouseMove, 1.0));
        a.handle(input(InputKind::MouseMove, 1.15));
        assert!(!intr.is_set());
        a.handle(input(InputKind::MouseMove, 1.28));
        assert!(intr.is_set());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn moves_spread_beyond_window_do_not_count() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        for t in [1.0, 1.2, 1.4, 1.6, 2.0, 2.5] {
            a.handle(input(InputKind::MouseMove, t));
        }
        assert!(!intr.is_set());
        // Just outside: first and third are 0.31 s apart.
        a.handle(input(InputKind::MouseMove, 10.0));
        a.handle(input(InputKind::MouseMove, 10.15));
        a.handle(input(InputKind::MouseMove, 10.31));
        assert!(!intr.is_set());
    }

    #[test]
    fn a_click_counts_at_once_even_after_drift() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        a.handle(input(InputKind::MouseMove, 1.0));
        assert!(!intr.is_set());
        a.handle(input(InputKind::MouseDown, 1.05));
        assert!(intr.is_set());
    }

    #[test]
    fn moves_under_ignore_do_not_interrupt_but_record_activity() {
        let (a, _, intr) = arbiter(Takeover::Ignore);
        for t in [1.0, 1.1, 1.2] {
            a.handle(input(InputKind::MouseMove, t));
        }
        assert!(!intr.is_set());
        assert!(a.idle_for() < Duration::from_secs(5));
    }

    #[test]
    fn idle_for_tracks_time_since_last_counted_input() {
        let (a, _, _) = arbiter(Takeover::Interrupt);
        assert_eq!(a.idle_at(Instant::now()), Duration::MAX);
        let t0 = Instant::now();
        a.handle_at(input(InputKind::KeyDown, 1.0), t0);
        assert_eq!(a.idle_at(t0), Duration::ZERO);
        assert_eq!(
            a.idle_at(t0 + Duration::from_millis(1500)),
            Duration::from_millis(1500)
        );
        a.handle_at(input(InputKind::Scroll, 3.0), t0 + Duration::from_secs(2));
        assert_eq!(
            a.idle_at(t0 + Duration::from_secs(3)),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn arbiter_is_usable_as_activity_trait_object() {
        let (a, _, _) = arbiter(Takeover::Interrupt);
        let act: &dyn Activity = &a;
        assert_eq!(act.idle_for(), Duration::MAX);
    }
}
