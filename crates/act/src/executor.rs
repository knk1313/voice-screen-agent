//! The event executor: runs commands as OS input (Drive) or only plans them
//! (not live). Implements [`CommandSink`].
//!
//! Invariants:
//! * `held` always equals what was actually posted (dry-run: planned).
//! * A stop, an interrupt or a posting error releases everything held.
//! * Waiting never polls: sleeps are raced against the flags.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use vsa_types::{
    AppOpener, Command, CommandSink, ExecError, ExecOutcome, Frame, HeldState, InputBackend,
    InterruptFlag, Mapping, OsEvent, ParsedCommand, PostTarget, SessionClock, StopFlag, Via,
};

use crate::plan::{PlanError, plan_events, release_all_events};

/// Plans commands into OS events and, when `live`, posts them to a backend.
pub struct EventExecutor {
    backend: Box<dyn InputBackend>,
    target: PostTarget,
    clock: SessionClock,
    stop: StopFlag,
    interrupt: Option<InterruptFlag>,
    live: bool,
    opener: Option<Arc<dyn AppOpener>>,
    held: HeldState,
}

impl EventExecutor {
    /// `live == false` is dry-run: nothing is posted and nothing sleeps.
    pub fn new(
        backend: Box<dyn InputBackend>,
        target: PostTarget,
        clock: SessionClock,
        stop: StopFlag,
        live: bool,
    ) -> Self {
        Self {
            backend,
            target,
            clock,
            stop,
            interrupt: None,
            live,
            opener: None,
            held: HeldState::default(),
        }
    }

    /// How `open "name"` is carried out.
    pub fn with_opener(mut self, opener: Arc<dyn AppOpener>) -> Self {
        self.opener = Some(opener);
        self
    }

    /// Treat the user taking over like a stop for the command that is
    /// running: it ends at once (sleeps are cut short) and everything held
    /// is released. The command fails with `ExecError::Interrupted`.
    pub fn with_interrupt(mut self, interrupt: InterruptFlag) -> Self {
        self.interrupt = Some(interrupt);
        self
    }

    fn live_via(&self) -> Via {
        match self.target {
            PostTarget::Hid => Via::HidEvents,
            PostTarget::Process(_) => Via::PidEvents,
        }
    }

    /// `posted_t` is stamped here, after the last event returned, and is
    /// `None` when there were no events (a no-op).
    fn outcome(
        &self,
        events: Vec<OsEvent>,
        via: Via,
        injected: bool,
        error: Option<ExecError>,
    ) -> ExecOutcome {
        let posted_t = (!events.is_empty()).then(|| self.clock.now());
        ExecOutcome {
            events,
            posted_t,
            injected,
            via,
            error,
        }
    }

    /// Keep `held` in step with an event that was posted (or, in dry-run,
    /// planned): the one shared rule, [`HeldState::apply`].
    fn track(&mut self, event: &OsEvent) {
        self.held.apply(event);
    }

    /// Why the command must not go on, if it must not: the kill switch
    /// first, then a user take-over.
    fn halted(&self) -> Option<ExecError> {
        if self.stop.is_stopped() {
            Some(ExecError::Stopped)
        } else if self.interrupt.as_ref().is_some_and(InterruptFlag::is_set) {
            Some(ExecError::Interrupted)
        } else {
            None
        }
    }

    /// Sleep `ms`, ending at once when stop or interrupt fires. `Some` is
    /// the reason it ended early.
    ///
    /// Takes the flags, not `&self`: the backend is `Send` but not `Sync`,
    /// and a borrow of the executor must not live across the await.
    async fn sleep_or_halt(
        stop: &StopFlag,
        interrupt: Option<&InterruptFlag>,
        ms: u32,
    ) -> Option<ExecError> {
        if stop.is_stopped() {
            return Some(ExecError::Stopped);
        }
        if interrupt.is_some_and(InterruptFlag::is_set) {
            return Some(ExecError::Interrupted);
        }
        let interrupted = async {
            match interrupt {
                Some(flag) => flag.wait_set().await,
                None => pending().await,
            }
        };
        tokio::select! {
            biased;
            () = stop.stopped() => Some(ExecError::Stopped),
            () = interrupted => Some(ExecError::Interrupted),
            () = tokio::time::sleep(Duration::from_millis(u64::from(ms))) => None,
        }
    }

    /// Release everything held, as the failure outcome of a command that
    /// never started.
    fn halted_outcome(&mut self, error: ExecError) -> ExecOutcome {
        let events = self.release_all();
        let injected = events.iter().any(|e| !e.is_sleep());
        let via = self.live_via();
        self.outcome(events, via, injected, Some(error))
    }

    async fn open(&mut self, name: &str) -> ExecOutcome {
        if self.live
            && let Some(why) = self.halted()
        {
            return self.halted_outcome(why);
        }
        let Some(opener) = self.opener.clone() else {
            if self.live {
                return ExecOutcome::failed(ExecError::Failed("open needs an app opener".into()));
            }
            return self.outcome(Vec::new(), Via::DryRun, false, None);
        };
        let (activate, check_only) = (true, !self.live);
        let name = name.to_owned();
        let result = tokio::task::spawn_blocking(move || opener.open(&name, activate, check_only))
            .await
            .unwrap_or_else(|_| Err("open failed".to_owned()));
        match (self.live, result) {
            (_, Err(why)) => ExecOutcome::failed(ExecError::Failed(why)),
            // Nothing is posted in a dry run: no events, so no `posted_t`.
            (false, Ok(())) => self.outcome(Vec::new(), Via::DryRun, false, None),
            (true, Ok(())) => ExecOutcome {
                events: Vec::new(),
                posted_t: Some(self.clock.now()),
                injected: true,
                via: Via::Subprocess,
                error: None,
            },
        }
    }

    async fn run_live(&mut self, events: Vec<OsEvent>) -> ExecOutcome {
        let mut done = Vec::with_capacity(events.len());
        let mut error = None;
        for event in events {
            if let OsEvent::Sleep { ms } = event {
                if let Some(why) =
                    Self::sleep_or_halt(&self.stop, self.interrupt.as_ref(), ms).await
                {
                    error = Some(why);
                    break;
                }
                done.push(event);
                continue;
            }
            if let Some(why) = self.halted() {
                error = Some(why);
                break;
            }
            if let Err(e) = self.backend.post(&event, self.target) {
                error = Some(ExecError::Failed(e.to_string()));
                break;
            }
            self.track(&event);
            done.push(event);
        }
        if error.is_some() {
            // Releases, then settles the backend.
            done.extend(self.release_all());
        } else {
            self.backend.settle();
        }
        let injected = done.iter().any(|e| !e.is_sleep());
        self.outcome(done, self.live_via(), injected, error)
    }
}

#[async_trait]
impl CommandSink for EventExecutor {
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        let command = &cmd.command;
        if command.is_show() {
            return ExecOutcome::failed(ExecError::WrongSink("guide"));
        }
        if command.element_id().is_some() {
            return ExecOutcome::failed(ExecError::WrongSink("element"));
        }
        match command {
            Command::Open { name } => return self.open(name).await,
            Command::Say { .. }
            | Command::Note { .. }
            | Command::Task(_)
            | Command::Done { .. }
            | Command::Inspect { .. } => return ExecOutcome::noop(None),
            _ => {}
        }

        let mapping = frame.map(Mapping::for_frame);
        // Plan against a copy: `held` follows what is actually posted.
        let mut planned_held = self.held.clone();
        let events = match plan_events(command, mapping.as_ref(), &mut planned_held) {
            Ok(events) => events,
            Err(PlanError::NoMapping) => return ExecOutcome::failed(ExecError::NoMapping),
            Err(e @ PlanError::ButtonHeld(_)) => {
                return ExecOutcome::failed(ExecError::Failed(e.to_string()));
            }
        };

        if !self.live {
            for event in &events {
                self.track(event);
            }
            return self.outcome(events, Via::DryRun, false, None);
        }
        if let Some(why) = self.halted() {
            return self.halted_outcome(why);
        }
        self.run_live(events).await
    }

    fn held(&self) -> HeldState {
        self.held.clone()
    }

    /// Release everything held. Live, each release is posted and only a
    /// posted one leaves `held`: a failed post keeps the key listed so the
    /// state never claims more than what went out; then the backend is
    /// settled. Returns the events that were posted (dry-run: planned).
    fn release_all(&mut self) -> Vec<OsEvent> {
        let events = release_all_events(&mut self.held.clone());
        if !self.live {
            self.held = HeldState::default();
            return events;
        }
        let mut posted = Vec::with_capacity(events.len());
        for event in events {
            // Best effort: nothing more can be done about a failure here.
            if self.backend.post(&event, self.target).is_ok() {
                self.track(&event);
                posted.push(event);
            }
        }
        // The end of a command (or of a stop): the backend restores what it
        // changed, e.g. the input source.
        self.backend.settle();
        posted
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use bytes::Bytes;
    use tokio::time::Instant;
    use vsa_types::{
        GlobalPoint, HoldTarget, InputError, Key, Modifiers, MouseButton, Point, Rect,
        ReleaseTarget, TaskOp,
    };

    use super::*;
    use crate::RecordingBackend;

    fn k(name: &str) -> Key {
        Key::canonical(name).expect("canonical key")
    }

    fn frame() -> Frame {
        Frame {
            jpeg: Bytes::new(),
            width: 1000,
            height: 1000,
            t: 0.0,
            seq: 1,
            display: None,
            changed: true,
            diff: 0.0,
            changed_rect: None,
            label: String::new(),
        }
    }

    fn pc(command: Command) -> ParsedCommand {
        ParsedCommand {
            command,
            line: String::new(),
            source: None,
            index: 0,
        }
    }

    fn exec(live: bool) -> (EventExecutor, RecordingBackend, StopFlag) {
        let backend = RecordingBackend::new();
        let stop = StopFlag::new();
        let ex = EventExecutor::new(
            Box::new(backend.clone()),
            PostTarget::Hid,
            SessionClock::new(),
            stop.clone(),
            live,
        );
        (ex, backend, stop)
    }

    async fn run(ex: &mut EventExecutor, command: Command) -> ExecOutcome {
        ex.execute(&pc(command), Some(&frame())).await
    }

    fn click(x: i32, y: i32) -> Command {
        Command::Click {
            at: Point::new(x, y),
            button: MouseButton::Left,
            count: 1,
        }
    }

    /// Posts through a recording backend and raises the stop flag once `n`
    /// events have been posted.
    struct StopAfter {
        inner: RecordingBackend,
        stop: StopFlag,
        n: usize,
    }

    impl InputBackend for StopAfter {
        fn name(&self) -> &str {
            "stop-after"
        }
        fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
            self.inner.post(event, target)?;
            if self.inner.posted().len() == self.n {
                self.stop.trigger("test stop");
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeOpener {
        calls: Mutex<Vec<(String, bool, bool)>>,
        fail: bool,
    }

    impl AppOpener for FakeOpener {
        fn open(&self, name: &str, activate: bool, check_only: bool) -> Result<(), String> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).push((
                name.to_owned(),
                activate,
                check_only,
            ));
            if self.fail {
                Err(format!("no app named {name}"))
            } else {
                Ok(())
            }
        }
    }

    // ---- settling the backend ----

    #[tokio::test(start_paused = true)]
    async fn the_backend_is_settled_after_each_live_command_and_after_a_stop() {
        let (mut ex, backend, stop) = exec(true);
        run(&mut ex, Command::Type { text: "hi".into() }).await;
        assert_eq!(backend.settles(), 1, "after a command");
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        assert_eq!(backend.settles(), 2);
        stop.trigger("test");
        let out = run(&mut ex, click(1, 1)).await;
        assert!(matches!(out.error, Some(ExecError::Stopped)));
        // The stop released shift, then settled.
        assert!(matches!(
            backend.posted().last(),
            Some(OsEvent::KeyUp { .. })
        ));
        assert_eq!(backend.settles(), 3, "after the releases of a stop");
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_post_releases_then_settles() {
        let backend = RecordingBackend::new().fail_at(0, "boom");
        let mut ex = EventExecutor::new(
            Box::new(backend.clone()),
            PostTarget::Hid,
            SessionClock::new(),
            StopFlag::new(),
            true,
        );
        let out = run(&mut ex, Command::Type { text: "a".into() }).await;
        assert!(out.error.is_some());
        assert_eq!(backend.settles(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn dry_runs_never_settle_the_backend() {
        let (mut ex, backend, _) = exec(false);
        run(&mut ex, Command::Type { text: "hi".into() }).await;
        ex.release_all();
        assert_eq!(backend.settles(), 0);
    }

    // ---- dry-run ----

    #[tokio::test(start_paused = true)]
    async fn dry_run_posts_nothing_and_returns_the_plan() {
        let (mut ex, backend, _) = exec(false);
        let out = run(&mut ex, click(10, 20)).await;
        assert!(out.ok());
        assert_eq!(out.via, Via::DryRun);
        assert!(!out.injected);
        assert_eq!(out.events.len(), 4);
        assert!(out.posted_t.is_some());
        assert!(backend.posted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn dry_run_never_sleeps() {
        let (mut ex, backend, _) = exec(false);
        let start = Instant::now();
        let drag = run(
            &mut ex,
            Command::Drag {
                from: Point::new(0, 0),
                to: Point::new(100, 100),
            },
        )
        .await;
        let wait = run(&mut ex, Command::Wait { ms: 10_000 }).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        // The sleeps are still part of the returned plan.
        assert!(drag.events.iter().any(OsEvent::is_sleep));
        assert_eq!(wait.events, vec![OsEvent::Sleep { ms: 10_000 }]);
        assert!(backend.posted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn dry_run_tracks_held_state_for_later_plans() {
        let (mut ex, backend, _) = exec(false);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        run(&mut ex, Command::Hold(HoldTarget::Mouse(MouseButton::Left))).await;
        assert_eq!(ex.held().describe(), "shift, mouse:left");
        // A move now is a drag, with shift's flag.
        let out = run(
            &mut ex,
            Command::Move {
                at: Point::new(5, 5),
            },
        )
        .await;
        assert!(matches!(
            out.events.as_slice(),
            [OsEvent::MouseDrag { flags, .. }] if *flags == Modifiers::SHIFT
        ));
        let rel = ex.release_all();
        assert_eq!(rel.len(), 2);
        assert!(ex.held().is_empty());
        assert!(backend.posted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn dry_run_open_only_checks() {
        let opener = Arc::new(FakeOpener::default());
        let (ex, backend, _) = exec(false);
        let mut ex = ex.with_opener(opener.clone());
        let out = run(
            &mut ex,
            Command::Open {
                name: "Safari".into(),
            },
        )
        .await;
        assert!(out.ok());
        assert_eq!(out.via, Via::DryRun);
        assert!(!out.injected);
        assert_eq!(
            *opener.calls.lock().expect("lock"),
            vec![("Safari".to_owned(), true, true)]
        );
        assert!(backend.posted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn dry_run_open_reports_an_unknown_name() {
        let opener = Arc::new(FakeOpener {
            fail: true,
            ..FakeOpener::default()
        });
        let (ex, _, _) = exec(false);
        let mut ex = ex.with_opener(opener);
        let out = run(
            &mut ex,
            Command::Open {
                name: "Nope".into(),
            },
        )
        .await;
        assert_eq!(
            out.error,
            Some(ExecError::Failed("no app named Nope".into()))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn dry_run_open_without_opener_is_fine() {
        let (mut ex, _, _) = exec(false);
        let out = run(
            &mut ex,
            Command::Open {
                name: "Mail".into(),
            },
        )
        .await;
        assert!(out.ok());
        assert_eq!(out.via, Via::DryRun);
    }

    // ---- live ----

    #[tokio::test(start_paused = true)]
    async fn live_posts_the_plan_in_order() {
        let (mut ex, backend, _) = exec(true);
        let start = Instant::now();
        let out = run(&mut ex, click(10, 20)).await;
        assert!(out.ok());
        assert_eq!(out.via, Via::HidEvents);
        assert!(out.injected);
        // Backends never see sleeps; the outcome keeps them.
        let posted: Vec<OsEvent> = out
            .events
            .iter()
            .filter(|e| !e.is_sleep())
            .cloned()
            .collect();
        assert_eq!(backend.posted(), posted);
        assert!(matches!(out.events[0], OsEvent::MouseMove { .. }));
        assert_eq!(out.events[1], OsEvent::Sleep { ms: 15 });
        assert!(matches!(out.events[2], OsEvent::MouseDown { .. }));
        assert!(matches!(out.events[3], OsEvent::MouseUp { .. }));
        // The hover pause between move and press.
        assert_eq!(start.elapsed(), Duration::from_millis(15));
    }

    #[tokio::test(start_paused = true)]
    async fn live_to_a_process_reports_pid_events() {
        let backend = RecordingBackend::new();
        let mut ex = EventExecutor::new(
            Box::new(backend.clone()),
            PostTarget::Process(4242),
            SessionClock::new(),
            StopFlag::new(),
            true,
        );
        let out = run(&mut ex, Command::Type { text: "hi".into() }).await;
        assert_eq!(out.via, Via::PidEvents);
        assert_eq!(
            backend.posted_with_targets(),
            vec![(
                OsEvent::Unicode {
                    text: "hi".into(),
                    flags: Modifiers::empty()
                },
                PostTarget::Process(4242)
            )]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn live_drag_takes_the_planned_time_and_ends_released() {
        let (mut ex, backend, _) = exec(true);
        let start = Instant::now();
        let out = run(
            &mut ex,
            Command::Drag {
                from: Point::new(0, 0),
                to: Point::new(100, 0),
            },
        )
        .await;
        assert!(out.ok());
        // 15 hover + 50 settle + 8 * 12.
        assert_eq!(start.elapsed(), Duration::from_millis(161));
        // Backends never see sleeps.
        assert!(backend.posted().iter().all(|e| !e.is_sleep()));
        assert_eq!(backend.posted().len(), 11);
        assert!(ex.held().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn live_wait_sleeps_but_posts_nothing() {
        let (mut ex, backend, _) = exec(true);
        let start = Instant::now();
        let out = run(&mut ex, Command::Wait { ms: 500 }).await;
        assert!(out.ok());
        assert!(!out.injected);
        assert_eq!(start.elapsed(), Duration::from_millis(500));
        assert!(backend.posted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn live_hold_release_follow_what_was_posted() {
        let (mut ex, backend, _) = exec(true);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("cmd")))).await;
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        run(&mut ex, Command::Hold(HoldTarget::Mouse(MouseButton::Left))).await;
        assert_eq!(ex.held().describe(), "cmd, shift, mouse:left");

        run(&mut ex, Command::Release(ReleaseTarget::Key(k("cmd")))).await;
        assert_eq!(ex.held().describe(), "shift, mouse:left");
        run(&mut ex, Command::Release(ReleaseTarget::Mouse)).await;
        assert_eq!(ex.held().describe(), "shift");
        run(&mut ex, Command::Release(ReleaseTarget::All)).await;
        assert!(ex.held().is_empty());

        let posted = backend.posted();
        assert_eq!(posted.len(), 6);
        assert!(matches!(posted[2], OsEvent::MouseDown { at: None, .. }));
    }

    #[tokio::test(start_paused = true)]
    async fn held_modifiers_flag_later_commands() {
        let (mut ex, backend, _) = exec(true);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("cmd")))).await;
        run(&mut ex, Command::Type { text: "a".into() }).await;
        assert_eq!(
            backend.posted().last(),
            Some(&OsEvent::Unicode {
                text: "a".into(),
                flags: Modifiers::empty()
            })
        );
        // A press of cmd+shift+t leaves the user's hold on cmd alone.
        run(
            &mut ex,
            Command::Press {
                keys: vec![k("cmd"), k("shift"), k("t")],
            },
        )
        .await;
        assert_eq!(ex.held().describe(), "cmd");
    }

    #[tokio::test(start_paused = true)]
    async fn press_combo_leaves_nothing_held() {
        let (mut ex, backend, _) = exec(true);
        let out = run(
            &mut ex,
            Command::Press {
                keys: vec![k("cmd"), k("shift"), k("t")],
            },
        )
        .await;
        assert!(out.ok());
        assert_eq!(backend.posted().len(), 6);
        assert!(ex.held().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn stop_flag_mid_sequence_releases_held_keys() {
        let stop = StopFlag::new();
        let inner = RecordingBackend::new();
        // Posts: shift down (1), then the first two text chunks (3).
        let mut ex = EventExecutor::new(
            Box::new(StopAfter {
                inner: inner.clone(),
                stop: stop.clone(),
                n: 3,
            }),
            PostTarget::Hid,
            SessionClock::new(),
            stop.clone(),
            true,
        );
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        let out = run(
            &mut ex,
            Command::Type {
                text: "x".repeat(70),
            },
        )
        .await;
        assert_eq!(out.error, Some(ExecError::Stopped));
        assert!(out.injected);
        assert!(ex.held().is_empty());

        let posted = inner.posted();
        // shift down, two chunks, then shift up from the release.
        assert_eq!(posted.len(), 4);
        assert!(matches!(&posted[1], OsEvent::Unicode { .. }));
        assert!(matches!(&posted[2], OsEvent::Unicode { .. }));
        assert_eq!(
            posted[3],
            OsEvent::KeyUp {
                key: k("shift"),
                flags: Modifiers::empty()
            }
        );
        // The outcome shows the release too.
        assert_eq!(out.events.last(), posted.last());
    }

    #[tokio::test(start_paused = true)]
    async fn stop_before_a_command_posts_nothing() {
        let (mut ex, backend, stop) = exec(true);
        stop.trigger("Esc pressed twice");
        let out = run(&mut ex, click(1, 1)).await;
        assert_eq!(out.error, Some(ExecError::Stopped));
        assert!(!out.injected);
        assert!(backend.posted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn stop_interrupts_a_long_wait() {
        let (mut ex, _, stop) = exec(true);
        let start = Instant::now();
        let stopper = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            stop.trigger("stop");
        };
        let (out, ()) = tokio::join!(run(&mut ex, Command::Wait { ms: 10_000 }), stopper);
        assert_eq!(out.error, Some(ExecError::Stopped));
        assert!(start.elapsed() < Duration::from_millis(300));
    }

    #[tokio::test(start_paused = true)]
    async fn stop_during_a_drag_lifts_the_button() {
        let stop = StopFlag::new();
        let inner = RecordingBackend::new();
        // move, down, then stop after the first interpolated drag.
        let mut ex = EventExecutor::new(
            Box::new(StopAfter {
                inner: inner.clone(),
                stop: stop.clone(),
                n: 3,
            }),
            PostTarget::Hid,
            SessionClock::new(),
            stop,
            true,
        );
        let out = run(
            &mut ex,
            Command::Drag {
                from: Point::new(0, 0),
                to: Point::new(50, 50),
            },
        )
        .await;
        assert_eq!(out.error, Some(ExecError::Stopped));
        let posted = inner.posted();
        assert!(matches!(
            posted.last(),
            Some(OsEvent::MouseUp { at: None, .. })
        ));
        assert!(ex.held().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn backend_error_releases_held_keys_and_reports() {
        let backend = RecordingBackend::new().fail_at(3, "tap died");
        let mut ex = EventExecutor::new(
            Box::new(backend.clone()),
            PostTarget::Hid,
            SessionClock::new(),
            StopFlag::new(),
            true,
        );
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        let out = run(
            &mut ex,
            Command::Drag {
                from: Point::new(0, 0),
                to: Point::new(50, 50),
            },
        )
        .await;
        // posted: shift down, move, down; the first MouseDrag fails.
        let err = out.error.expect("error").to_string();
        assert!(err.contains("tap died"), "{err}");
        assert!(out.injected);
        let posted = backend.posted();
        assert_eq!(posted.len(), 5);
        assert!(matches!(&posted[3], OsEvent::MouseUp { at: None, .. }));
        assert_eq!(
            posted[4],
            OsEvent::KeyUp {
                key: k("shift"),
                flags: Modifiers::empty()
            }
        );
        assert!(ex.held().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn live_release_all_posts_the_releases() {
        let (mut ex, backend, _) = exec(true);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("option")))).await;
        let ev = ex.release_all();
        assert_eq!(ev.len(), 1);
        assert_eq!(backend.posted().last(), ev.last());
        assert!(ex.release_all().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn live_open_uses_the_opener_with_activation() {
        let opener = Arc::new(FakeOpener::default());
        let (ex, backend, _) = exec(true);
        let mut ex = ex.with_opener(opener.clone());
        let out = run(
            &mut ex,
            Command::Open {
                name: "Finder".into(),
            },
        )
        .await;
        assert!(out.ok());
        assert_eq!(out.via, Via::Subprocess);
        assert!(out.injected);
        assert_eq!(
            *opener.calls.lock().expect("lock"),
            vec![("Finder".to_owned(), true, false)]
        );
        assert!(backend.posted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn live_open_failure_and_missing_opener() {
        let opener = Arc::new(FakeOpener {
            fail: true,
            ..FakeOpener::default()
        });
        let (ex, _, _) = exec(true);
        let mut ex = ex.with_opener(opener);
        let out = run(&mut ex, Command::Open { name: "Zzz".into() }).await;
        assert_eq!(
            out.error,
            Some(ExecError::Failed("no app named Zzz".into()))
        );
        assert!(!out.injected);

        let (mut bare, _, _) = exec(true);
        let out = run(&mut bare, Command::Open { name: "Zzz".into() }).await;
        assert_eq!(
            out.error,
            Some(ExecError::Failed("open needs an app opener".into()))
        );
    }

    // ---- rejected and no-op commands (both modes) ----

    #[tokio::test(start_paused = true)]
    async fn element_commands_are_rejected() {
        for live in [false, true] {
            let (mut ex, backend, _) = exec(live);
            for c in [
                Command::PressElement { id: 3 },
                Command::TypeElement {
                    id: 3,
                    text: "x".into(),
                },
                Command::FocusElement { id: 3 },
            ] {
                let out = run(&mut ex, c).await;
                assert_eq!(out.error, Some(ExecError::WrongSink("element")));
                assert!(out.events.is_empty());
                assert!(!out.injected);
            }
            assert!(backend.posted().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn guide_commands_are_rejected() {
        let at = Point::new(1, 1);
        for live in [false, true] {
            let (mut ex, backend, _) = exec(live);
            for c in [
                Command::PointAt { at, label: None },
                Command::PointElement { id: 1, label: None },
                Command::Circle {
                    center: at,
                    radius: 5,
                },
                Command::Arrow { from: at, to: at },
                Command::Highlight {
                    rect: Rect::new(0, 0, 4, 4),
                },
                Command::Clear,
            ] {
                let out = run(&mut ex, c).await;
                assert_eq!(out.error, Some(ExecError::WrongSink("guide")));
            }
            assert!(backend.posted().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn non_input_commands_are_noops() {
        for live in [false, true] {
            let (mut ex, backend, _) = exec(live);
            for c in [
                Command::Say { text: "hi".into() },
                Command::Note { text: "n".into() },
                Command::Done {
                    summary: "ok".into(),
                },
                Command::Task(TaskOp::Add { text: "t".into() }),
                Command::Inspect {
                    rect: Rect::new(0, 0, 9, 9),
                },
            ] {
                let out = run(&mut ex, c).await;
                assert!(out.ok());
                assert_eq!(out.via, Via::Noop);
                assert!(out.events.is_empty());
                assert!(!out.injected);
                assert_eq!(out.posted_t, None);
            }
            assert!(backend.posted().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn pointer_command_without_a_frame_is_an_error() {
        for live in [false, true] {
            let (mut ex, backend, _) = exec(live);
            let out = ex.execute(&pc(click(5, 5)), None).await;
            assert_eq!(out.error, Some(ExecError::NoMapping));
            assert!(!out.injected);
            assert!(backend.posted().is_empty());
            // Keyboard commands need no frame.
            let out = ex
                .execute(&pc(Command::Type { text: "a".into() }), None)
                .await;
            assert!(out.ok());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn frame_display_geometry_maps_to_global_points() {
        let (mut ex, _, _) = exec(false);
        let mut f = frame();
        f.display = Some(vsa_types::DisplayGeometry {
            display_id: 1,
            origin_x: 100.0,
            origin_y: 0.0,
            width_pt: 500.0,
            height_pt: 500.0,
            scale: 2.0,
        });
        let out = ex
            .execute(
                &pc(Command::Move {
                    at: Point::new(0, 0),
                }),
                Some(&f),
            )
            .await;
        match out.events.as_slice() {
            [OsEvent::MouseMove { at, .. }] => {
                assert_eq!(*at, GlobalPoint::new(100.3, 0.3));
            }
            other => panic!("{other:?}"),
        }
    }

    // ---- review regressions ----

    /// Sleeps in the real world for each post, so `posted_t` can be told
    /// from a stamp taken before posting.
    struct SlowBackend(Duration);

    impl InputBackend for SlowBackend {
        fn name(&self) -> &str {
            "slow"
        }
        fn post(&mut self, _event: &OsEvent, _target: PostTarget) -> Result<(), InputError> {
            std::thread::sleep(self.0);
            Ok(())
        }
    }

    /// Raises the interrupt flag once `n` events have been posted.
    struct InterruptAfter {
        inner: RecordingBackend,
        interrupt: InterruptFlag,
        n: usize,
    }

    impl InputBackend for InterruptAfter {
        fn name(&self) -> &str {
            "interrupt-after"
        }
        fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
            self.inner.post(event, target)?;
            if self.inner.posted().len() == self.n {
                self.interrupt.set();
            }
            Ok(())
        }
    }

    fn exec_with_interrupt(
        live: bool,
    ) -> (EventExecutor, RecordingBackend, StopFlag, InterruptFlag) {
        let (ex, backend, stop) = exec(live);
        let interrupt = InterruptFlag::new();
        (
            ex.with_interrupt(interrupt.clone()),
            backend,
            stop,
            interrupt,
        )
    }

    /// A-M5: every way a command can fail carries a typed `ExecError`.
    #[tokio::test(start_paused = true)]
    async fn failures_are_typed() {
        let (mut ex, _, stop) = exec(true);
        let none = ex.execute(&pc(click(5, 5)), None).await;
        assert_eq!(none.error, Some(ExecError::NoMapping));
        let guide = run(&mut ex, Command::Clear).await;
        assert_eq!(guide.error, Some(ExecError::WrongSink("guide")));
        let element = run(&mut ex, Command::FocusElement { id: 1 }).await;
        assert_eq!(element.error, Some(ExecError::WrongSink("element")));
        stop.trigger("test");
        let stopped = run(&mut ex, click(1, 1)).await;
        assert_eq!(stopped.error, Some(ExecError::Stopped));
        assert_eq!(
            stopped.error.map(|e| e.to_string()).as_deref(),
            Some("stopped")
        );

        let backend = RecordingBackend::new().fail_at(0, "tap died");
        let mut ex = EventExecutor::new(
            Box::new(backend),
            PostTarget::Hid,
            SessionClock::new(),
            StopFlag::new(),
            true,
        );
        let failed = run(&mut ex, Command::Type { text: "a".into() }).await;
        assert_eq!(
            failed.error,
            Some(ExecError::Failed("input failed: tap died".into()))
        );
    }

    /// A-M6: a stop ends a wait at the instant it fires, not at the next
    /// polling slice.
    #[tokio::test(start_paused = true)]
    async fn stop_ends_a_wait_at_once() {
        let (mut ex, _, stop) = exec(true);
        let start = Instant::now();
        let stopper = async {
            tokio::time::sleep(Duration::from_millis(123)).await;
            stop.trigger("stop");
        };
        let (out, ()) = tokio::join!(run(&mut ex, Command::Wait { ms: 10_000 }), stopper);
        assert_eq!(out.error, Some(ExecError::Stopped));
        assert_eq!(start.elapsed(), Duration::from_millis(123));
        // The sleep that was cut short is not reported as done.
        assert!(out.events.is_empty());
    }

    /// A-M6: the same for the hover pause inside a click.
    #[tokio::test(start_paused = true)]
    async fn stop_during_the_hover_pause_posts_no_press() {
        let (mut ex, backend, stop) = exec(true);
        let stopper = async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            stop.trigger("stop");
        };
        let (out, ()) = tokio::join!(run(&mut ex, click(10, 10)), stopper);
        assert_eq!(out.error, Some(ExecError::Stopped));
        let posted = backend.posted();
        assert_eq!(posted.len(), 1, "{posted:?}");
        assert!(matches!(posted[0], OsEvent::MouseMove { .. }));
    }

    /// A-M7: dry run and live show the same events, `Sleep` and the hover
    /// pause included.
    #[tokio::test(start_paused = true)]
    async fn dry_run_and_live_report_the_same_events() {
        for command in [
            click(10, 20),
            Command::Drag {
                from: Point::new(0, 0),
                to: Point::new(30, 30),
            },
            Command::Type {
                text: "y".repeat(50),
            },
            Command::Wait { ms: 7 },
        ] {
            let (mut dry, _, _) = exec(false);
            let (mut live, _, _) = exec(true);
            let d = run(&mut dry, command.clone()).await;
            let l = run(&mut live, command.clone()).await;
            assert_eq!(d.events, l.events, "{command:?}");
            assert!(d.events.iter().any(OsEvent::is_sleep), "{command:?}");
        }
        let (mut dry, _, _) = exec(false);
        let out = run(&mut dry, click(1, 1)).await;
        assert_eq!(out.events[1], OsEvent::Sleep { ms: 15 });
    }

    /// A-L4: `posted_t` is stamped after the last event returned.
    #[tokio::test(start_paused = true)]
    async fn posted_t_is_stamped_after_posting() {
        let clock = SessionClock::new();
        let mut ex = EventExecutor::new(
            Box::new(SlowBackend(Duration::from_millis(30))),
            PostTarget::Hid,
            clock,
            StopFlag::new(),
            true,
        );
        let before = clock.now();
        let out = run(&mut ex, Command::Type { text: "a".into() }).await;
        let posted_t = out.posted_t.expect("stamped");
        assert!(posted_t >= before + 0.03, "{before} -> {posted_t}");
    }

    /// A-L4: no-ops have no `posted_t`: commands with nothing to do, a hold
    /// that is already held, a dry-run `open`, and commands that failed
    /// before posting anything.
    #[tokio::test(start_paused = true)]
    async fn noops_have_no_posted_t() {
        let (mut ex, _, stop) = exec(true);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        let again = run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        assert!(again.ok() && again.events.is_empty());
        assert_eq!(again.posted_t, None);
        let say = run(&mut ex, Command::Say { text: "x".into() }).await;
        assert_eq!(say.posted_t, None);
        let wrong = run(&mut ex, Command::Clear).await;
        assert_eq!(wrong.posted_t, None);

        let (ex, _, _) = exec(false);
        let mut dry = ex.with_opener(Arc::new(FakeOpener::default()));
        let open = run(
            &mut dry,
            Command::Open {
                name: "Mail".into(),
            },
        )
        .await;
        assert_eq!(open.posted_t, None);

        stop.trigger("test");
        let (mut idle, _, stop2) = exec(true);
        stop2.trigger("test");
        let stopped = run(&mut idle, click(1, 1)).await;
        assert_eq!(stopped.posted_t, None);

        // Anything that did run is stamped, a wait and a live open included.
        let (mut ex, _, _) = exec(true);
        assert!(
            run(&mut ex, Command::Wait { ms: 3 })
                .await
                .posted_t
                .is_some()
        );
        let (ex, _, _) = exec(true);
        let mut live = ex.with_opener(Arc::new(FakeOpener::default()));
        let open = run(
            &mut live,
            Command::Open {
                name: "Mail".into(),
            },
        )
        .await;
        assert!(open.posted_t.is_some());
    }

    /// S-H2: a stop during a wait releases what is held at that instant.
    #[tokio::test(start_paused = true)]
    async fn stop_during_a_wait_releases_held_keys_at_once() {
        let (mut ex, backend, stop) = exec(true);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("cmd")))).await;
        run(&mut ex, Command::Hold(HoldTarget::Mouse(MouseButton::Left))).await;
        let start = Instant::now();
        let stopper = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.trigger("Esc pressed twice");
        };
        let (out, ()) = tokio::join!(run(&mut ex, Command::Wait { ms: 60_000 }), stopper);
        assert_eq!(out.error, Some(ExecError::Stopped));
        assert_eq!(start.elapsed(), Duration::from_millis(100));
        assert!(ex.held().is_empty());
        let posted = backend.posted();
        assert!(matches!(posted[posted.len() - 2], OsEvent::MouseUp { .. }));
        assert!(matches!(posted[posted.len() - 1], OsEvent::KeyUp { .. }));
        assert!(out.injected);
        assert_eq!(out.events.len(), 2);
    }

    /// S-H2: a command that arrives after the stop still lets go of what an
    /// earlier command left held.
    #[tokio::test(start_paused = true)]
    async fn command_after_a_stop_releases_what_is_held() {
        let (mut ex, backend, stop) = exec(true);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        stop.trigger("Esc pressed twice");
        let out = run(&mut ex, click(1, 1)).await;
        assert_eq!(out.error, Some(ExecError::Stopped));
        assert!(ex.held().is_empty());
        assert_eq!(backend.posted().len(), 2);
        assert!(matches!(
            backend.posted().last(),
            Some(OsEvent::KeyUp { .. })
        ));
    }

    /// S-M12: `hold mouse right` then `click ... left` is refused and the
    /// executor still knows the right button is down.
    #[tokio::test(start_paused = true)]
    async fn click_while_a_button_is_held_is_refused_and_tracked() {
        for live in [false, true] {
            let (mut ex, backend, _) = exec(live);
            run(
                &mut ex,
                Command::Hold(HoldTarget::Mouse(MouseButton::Right)),
            )
            .await;
            let out = run(&mut ex, click(10, 10)).await;
            let err = out.error.expect("refused").to_string();
            assert!(err.contains("release mouse first"), "{err}");
            assert!(out.events.is_empty());
            assert_eq!(out.posted_t, None);
            assert_eq!(ex.held().button, Some(MouseButton::Right));
            let rel = ex.release_all();
            assert!(
                matches!(
                    rel.as_slice(),
                    [OsEvent::MouseUp {
                        button: MouseButton::Right,
                        ..
                    }]
                ),
                "{rel:?}"
            );
            assert!(ex.held().is_empty());
            if live {
                assert_eq!(backend.posted().len(), 2);
            }
        }
    }

    /// S-M12: a mouse-up of another button never clears the held one.
    #[tokio::test(start_paused = true)]
    async fn track_clears_the_button_only_when_it_matches() {
        let (mut ex, _, _) = exec(true);
        ex.track(&OsEvent::MouseDown {
            at: None,
            button: MouseButton::Right,
            click_state: 1,
            flags: Modifiers::empty(),
        });
        ex.track(&OsEvent::MouseUp {
            at: None,
            button: MouseButton::Left,
            click_state: 1,
            flags: Modifiers::empty(),
        });
        assert_eq!(ex.held().button, Some(MouseButton::Right));
        ex.track(&OsEvent::MouseUp {
            at: None,
            button: MouseButton::Right,
            click_state: 1,
            flags: Modifiers::empty(),
        });
        assert!(ex.held().is_empty());
    }

    /// S-M12 (state must equal what was posted): a release that fails to
    /// post stays held, and a later release retries it.
    #[tokio::test(start_paused = true)]
    async fn a_failed_release_stays_held_until_it_goes_out() {
        let backend = RecordingBackend::new().fail_at(1, "tap died");
        let mut ex = EventExecutor::new(
            Box::new(backend.clone()),
            PostTarget::Hid,
            SessionClock::new(),
            StopFlag::new(),
            true,
        );
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        assert!(ex.release_all().is_empty());
        assert_eq!(ex.held().describe(), "shift");
        assert_eq!(ex.release_all().len(), 1);
        assert!(ex.held().is_empty());
        assert_eq!(backend.posted().len(), 2);
    }

    /// S-M12: a move or scroll while a button is held is posted as a drag
    /// with that button, and the held state stays right across commands.
    #[tokio::test(start_paused = true)]
    async fn scroll_while_held_is_a_drag_and_state_survives() {
        let (mut ex, backend, _) = exec(true);
        run(
            &mut ex,
            Command::Hold(HoldTarget::Mouse(MouseButton::Middle)),
        )
        .await;
        run(
            &mut ex,
            Command::Scroll {
                at: Point::new(4, 4),
                dx: 0,
                dy: 40,
            },
        )
        .await;
        assert!(matches!(
            backend.posted()[1],
            OsEvent::MouseDrag {
                button: MouseButton::Middle,
                ..
            }
        ));
        assert_eq!(ex.held().button, Some(MouseButton::Middle));
    }

    /// S-M14: the user taking over cuts a long wait short and releases what
    /// is held.
    #[tokio::test(start_paused = true)]
    async fn interrupt_ends_a_wait_and_releases_held_keys() {
        let (mut ex, backend, _, interrupt) = exec_with_interrupt(true);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("shift")))).await;
        let start = Instant::now();
        let taker = async {
            tokio::time::sleep(Duration::from_millis(80)).await;
            interrupt.set();
        };
        let (out, ()) = tokio::join!(run(&mut ex, Command::Wait { ms: 10_000 }), taker);
        assert_eq!(out.error, Some(ExecError::Interrupted));
        assert_eq!(start.elapsed(), Duration::from_millis(80));
        assert!(ex.held().is_empty());
        assert!(matches!(
            backend.posted().last(),
            Some(OsEvent::KeyUp { .. })
        ));
    }

    /// S-M14: an interrupt between events stops the command there; the
    /// button the command itself pressed is lifted.
    #[tokio::test(start_paused = true)]
    async fn interrupt_between_events_stops_a_drag_and_lifts_the_button() {
        let interrupt = InterruptFlag::new();
        let inner = RecordingBackend::new();
        let mut ex = EventExecutor::new(
            Box::new(InterruptAfter {
                inner: inner.clone(),
                interrupt: interrupt.clone(),
                n: 2,
            }),
            PostTarget::Hid,
            SessionClock::new(),
            StopFlag::new(),
            true,
        )
        .with_interrupt(interrupt);
        let out = run(
            &mut ex,
            Command::Drag {
                from: Point::new(0, 0),
                to: Point::new(50, 50),
            },
        )
        .await;
        assert_eq!(out.error, Some(ExecError::Interrupted));
        let posted = inner.posted();
        // move, down, then the release; no drag step went out.
        assert_eq!(posted.len(), 3, "{posted:?}");
        assert!(matches!(posted[2], OsEvent::MouseUp { at: None, .. }));
        assert!(ex.held().is_empty());
    }

    /// S-M14: an interrupt that is already set keeps the next command from
    /// posting anything; without one, commands run as before.
    #[tokio::test(start_paused = true)]
    async fn interrupt_set_before_a_command_posts_nothing() {
        let (mut ex, backend, _, interrupt) = exec_with_interrupt(true);
        interrupt.set();
        let out = run(&mut ex, click(1, 1)).await;
        assert_eq!(out.error, Some(ExecError::Interrupted));
        assert!(backend.posted().is_empty());
        interrupt.clear();
        assert!(run(&mut ex, click(1, 1)).await.ok());
        // Dry-run ignores it: nothing reaches the OS anyway.
        let (mut dry, _, _, interrupt) = exec_with_interrupt(false);
        interrupt.set();
        assert!(run(&mut dry, click(1, 1)).await.ok());
    }

    /// S-C2 (executor part): text typed while cmd is held is posted without
    /// the cmd flag.
    #[tokio::test(start_paused = true)]
    async fn typing_with_cmd_held_posts_plain_text() {
        let (mut ex, backend, _) = exec(true);
        run(&mut ex, Command::Hold(HoldTarget::Key(k("cmd")))).await;
        run(&mut ex, Command::Type { text: "qw".into() }).await;
        assert!(matches!(
            backend.posted().last(),
            Some(OsEvent::Unicode { flags, .. }) if flags.is_empty()
        ));
    }

    /// X-M11: a long text is posted in paced chunks.
    #[tokio::test(start_paused = true)]
    async fn long_text_is_paced_between_chunks() {
        let (mut ex, backend, _) = exec(true);
        let start = Instant::now();
        let out = run(
            &mut ex,
            Command::Type {
                text: "z".repeat(45),
            },
        )
        .await;
        assert!(out.ok());
        assert_eq!(backend.posted().len(), 3);
        assert_eq!(start.elapsed(), Duration::from_millis(8));
    }
}
