//! Who is in control: the user or the agent.
//!
//! The arbiter sees every input event from the listen-only monitor. Events
//! the agent posted itself carry a tag and are ignored. Everything else is
//! the user: Esc twice stops the whole run, other input marks the user as
//! active and (in drive mode) interrupts the current turn. While a
//! confirmation prompt is open, the user's typing is the answer, not a
//! takeover.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use vsa_types::{Activity, InputKind, InterruptFlag, Mode, ObservedInput, StopFlag, StopKey};

use crate::esc::EscDetector;

/// Mouse-move events needed inside [`MOVE_WINDOW`] before motion counts as the
/// user. A bumped trackpad produces one or two; a hand on the mouse, many.
const MOVE_EVENTS: usize = 3;
/// Seconds within which those move events must fall.
const MOVE_WINDOW: f64 = 0.3;

/// What user input does to a running turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takeover {
    /// User input interrupts the turn: live drive mode, where the agent
    /// shares the pointer and keyboard with the user.
    Interrupt,
    /// User input is only recorded; the agent keeps going: background and
    /// guide modes (the agent does not share the pointer), and every dry run
    /// (it posts nothing, so the user's own typing must not stall a preview).
    Ignore,
}

impl Takeover {
    /// The takeover policy of a run: only a live drive run interrupts on
    /// user input. Esc twice stops every run either way.
    pub fn for_mode(mode: Mode, live: bool) -> Self {
        match (mode, live) {
            (Mode::Drive, true) => Self::Interrupt,
            _ => Self::Ignore,
        }
    }
}

#[derive(Default)]
struct State {
    esc: EscDetector,
    moves: VecDeque<f64>,
    last_input: Option<Instant>,
    /// Confirmation prompts open right now.
    prompts: u32,
    /// Agent-posted key-downs seen so far.
    agent_keys: u64,
}

/// An open confirmation prompt, from [`InputArbiter::open_prompt`] until it
/// is dropped. While any prompt is open, user input other than the Esc-twice
/// kill switch neither interrupts nor counts as activity: the user is
/// answering, not taking over.
pub struct PromptGuard<'a> {
    arbiter: &'a InputArbiter,
    agent_keys_at_open: u64,
}

impl PromptGuard<'_> {
    /// True when the agent posted a key-down since the prompt opened. Such a
    /// key may have reached the terminal, so the caller must reject the
    /// answer.
    pub fn agent_typed(&self) -> bool {
        self.arbiter.lock().agent_keys > self.agent_keys_at_open
    }
}

impl Drop for PromptGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.arbiter.lock();
        st.prompts = st.prompts.saturating_sub(1);
    }
}

/// Turns raw observed input into the stop flag, the interrupt flag and an
/// idle timer. Safe to call from any thread.
pub struct InputArbiter {
    /// The flag Esc triggers: the running task's, swapped per task by a
    /// front end that runs several tasks ([`InputArbiter::set_stop`]).
    stop: Mutex<StopFlag>,
    interrupt: InterruptFlag,
    takeover: Takeover,
    stop_key: StopKey,
    state: Mutex<State>,
}

impl InputArbiter {
    pub fn new(stop: StopFlag, interrupt: InterruptFlag, takeover: Takeover) -> Self {
        Self {
            stop: Mutex::new(stop),
            interrupt,
            takeover,
            stop_key: StopKey::EscTwice,
            state: Mutex::new(State::default()),
        }
    }

    /// Which Escape pattern stops: twice within a second (the default) or
    /// a single press.
    pub fn with_stop_key(mut self, key: StopKey) -> Self {
        self.stop_key = key;
        self
    }

    /// The flag Esc triggers from now on (a new task's).
    pub fn set_stop(&self, stop: StopFlag) {
        *self.stop.lock().unwrap_or_else(|e| e.into_inner()) = stop;
    }

    /// The flag Esc triggers right now.
    pub fn stop_flag(&self) -> StopFlag {
        self.stop.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Mark a confirmation prompt as open until the returned guard drops.
    /// Open it before printing the prompt.
    pub fn open_prompt(&self) -> PromptGuard<'_> {
        let mut st = self.lock();
        st.prompts = st.prompts.saturating_add(1);
        PromptGuard {
            arbiter: self,
            agent_keys_at_open: st.agent_keys,
        }
    }

    /// Feed one observed input event.
    pub fn handle(&self, input: ObservedInput) {
        self.handle_at(input, Instant::now());
    }

    fn handle_at(&self, input: ObservedInput, now: Instant) {
        let mut st = self.lock();
        if input.tagged {
            if input.kind == InputKind::KeyDown {
                st.agent_keys = st.agent_keys.saturating_add(1);
            }
            return;
        }
        let prompting = st.prompts > 0;

        if input.is_escape && input.kind == InputKind::KeyDown {
            let (stop, why) = match self.stop_key {
                StopKey::Esc => (true, "Esc pressed"),
                StopKey::EscTwice => (st.esc.on_escape(input.t), "Esc pressed twice"),
            };
            if stop {
                self.stop_flag().trigger(why);
            }
            if prompting {
                return;
            }
            st.last_input = Some(now);
            if !stop && self.takeover == Takeover::Interrupt {
                self.interrupt.set();
            }
            return;
        }
        if prompting {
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
        let st = self.lock();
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
    fn a_single_esc_stops_with_the_esc_stop_key() {
        let stop = StopFlag::new();
        let intr = InterruptFlag::new();
        let a = InputArbiter::new(stop.clone(), intr.clone(), Takeover::Interrupt)
            .with_stop_key(StopKey::Esc);
        a.handle(ObservedInput {
            tagged: true,
            ..esc(0.5)
        });
        assert!(!stop.is_stopped(), "the agent's own Esc never stops");
        a.handle(esc(1.0));
        assert!(stop.is_stopped());
        assert_eq!(stop.reason().as_deref(), Some("Esc pressed"));
        assert!(!intr.is_set(), "a stop is not a takeover");
    }

    #[test]
    fn a_swapped_stop_flag_gets_the_next_stop() {
        let (a, first, _) = arbiter(Takeover::Ignore);
        a.handle(esc(1.0));
        a.handle(esc(1.2));
        assert!(first.is_stopped());
        let second = StopFlag::new();
        a.set_stop(second.clone());
        assert!(!a.stop_flag().is_stopped());
        a.handle(esc(5.0));
        a.handle(esc(5.3));
        assert!(second.is_stopped());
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
    fn only_a_live_drive_run_is_interrupted_by_the_user() {
        assert_eq!(Takeover::for_mode(Mode::Drive, true), Takeover::Interrupt);
        assert_eq!(Takeover::for_mode(Mode::Drive, false), Takeover::Ignore);
        for live in [true, false] {
            assert_eq!(Takeover::for_mode(Mode::Background, live), Takeover::Ignore);
            assert_eq!(Takeover::for_mode(Mode::Guide, live), Takeover::Ignore);
        }
    }

    #[test]
    fn answering_a_prompt_is_not_a_takeover() {
        let (a, stop, intr) = arbiter(Takeover::Interrupt);
        let t0 = Instant::now();
        {
            let _prompt = a.open_prompt();
            for (i, kind) in [
                InputKind::MouseDown,
                InputKind::KeyDown,
                InputKind::KeyDown,
                InputKind::Scroll,
            ]
            .into_iter()
            .enumerate()
            {
                a.handle_at(input(kind, 1.0 + i as f64 * 0.01), t0);
            }
            for t in [2.0, 2.05, 2.1] {
                a.handle_at(input(InputKind::MouseMove, t), t0);
            }
            a.handle_at(esc(3.0), t0);
            assert!(!intr.is_set());
            assert!(!stop.is_stopped());
            assert_eq!(a.idle_at(t0), Duration::MAX);
            // The kill switch still works while a prompt is open.
            a.handle_at(esc(3.2), t0);
            assert!(stop.is_stopped());
        }
        // Closed again: input interrupts as before.
        a.handle_at(input(InputKind::KeyDown, 5.0), t0);
        assert!(intr.is_set());
    }

    #[test]
    fn agent_keys_during_a_prompt_are_reported() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        let tagged = |kind, t| ObservedInput {
            tagged: true,
            ..input(kind, t)
        };
        // Agent keys before the prompt opened do not count.
        a.handle(tagged(InputKind::KeyDown, 0.5));
        let prompt = a.open_prompt();
        assert!(!prompt.agent_typed());
        a.handle(tagged(InputKind::MouseDown, 1.0));
        assert!(!prompt.agent_typed(), "only keys reach the terminal");
        a.handle(tagged(InputKind::KeyDown, 1.1));
        assert!(prompt.agent_typed());
        assert!(!intr.is_set());
        drop(prompt);
        assert!(!a.open_prompt().agent_typed());
    }

    #[test]
    fn nested_prompts_stay_open_until_the_last_closes() {
        let (a, _, intr) = arbiter(Takeover::Interrupt);
        let first = a.open_prompt();
        let second = a.open_prompt();
        drop(first);
        a.handle(input(InputKind::KeyDown, 1.0));
        assert!(!intr.is_set());
        drop(second);
        a.handle(input(InputKind::KeyDown, 2.0));
        assert!(intr.is_set());
    }

    #[test]
    fn arbiter_is_usable_as_activity_trait_object() {
        let (a, _, _) = arbiter(Takeover::Interrupt);
        let act: &dyn Activity = &a;
        assert_eq!(act.idle_for(), Duration::MAX);
    }
}
