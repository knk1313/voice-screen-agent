//! The event executor: runs commands as OS input (Drive) or only plans them
//! (not live). Implements [`CommandSink`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use vsa_types::{
    AppOpener, Command, CommandSink, ExecError, ExecOutcome, Frame, HeldState, InputBackend,
    Mapping, OsEvent, ParsedCommand, PostTarget, SessionClock, StopFlag, Via,
};

use crate::plan::{PlanError, plan_events, release_all_events};

/// Pause between moving the pointer and pressing, so the target sees hover.
const HOVER_MS: u32 = 15;
/// Long sleeps are cut into slices this long so a stop is noticed promptly.
const SLEEP_SLICE: Duration = Duration::from_millis(50);

/// Plans commands into OS events and, when `live`, posts them to a backend.
pub struct EventExecutor {
    backend: Box<dyn InputBackend>,
    target: PostTarget,
    clock: SessionClock,
    stop: StopFlag,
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

    fn live_via(&self) -> Via {
        match self.target {
            PostTarget::Hid => Via::HidEvents,
            PostTarget::Process(_) => Via::PidEvents,
        }
    }

    fn outcome(
        &self,
        events: Vec<OsEvent>,
        via: Via,
        injected: bool,
        error: Option<ExecError>,
    ) -> ExecOutcome {
        ExecOutcome {
            events,
            posted_t: Some(self.clock.now()),
            injected,
            via,
            error,
        }
    }

    /// Keep `held` in step with an event that was posted (or, in dry-run,
    /// planned).
    fn track(&mut self, event: &OsEvent) {
        match event {
            OsEvent::KeyDown { key, .. } => {
                if !self.held.keys.contains(key) {
                    self.held.keys.push(key.clone());
                }
            }
            OsEvent::KeyUp { key, .. } => self.held.keys.retain(|k| k != key),
            OsEvent::MouseDown { button, .. } => self.held.button = Some(*button),
            OsEvent::MouseUp { .. } => self.held.button = None,
            _ => {}
        }
    }

    /// Sleep `ms`, noticing a stop within one slice. False when stopped.
    async fn sleep_checked(stop: &StopFlag, ms: u32) -> bool {
        let mut left = Duration::from_millis(u64::from(ms));
        while !left.is_zero() {
            if stop.is_stopped() {
                return false;
            }
            let step = left.min(SLEEP_SLICE);
            tokio::time::sleep(step).await;
            left -= step;
        }
        !stop.is_stopped()
    }

    async fn open(&mut self, name: &str) -> ExecOutcome {
        if self.live && self.stop.is_stopped() {
            return ExecOutcome::failed(ExecError::Stopped);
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
        let (via, injected) = if self.live {
            (Via::Subprocess, result.is_ok())
        } else {
            (Via::DryRun, false)
        };
        self.outcome(
            Vec::new(),
            via,
            injected,
            result.err().map(ExecError::Failed),
        )
    }

    async fn run_live(&mut self, events: Vec<OsEvent>) -> ExecOutcome {
        let mut done = Vec::with_capacity(events.len());
        let mut error = None;
        let mut prev_was_move = false;
        for event in events {
            if self.stop.is_stopped() {
                error = Some(ExecError::Stopped);
                break;
            }
            if let OsEvent::Sleep { ms } = event {
                if !Self::sleep_checked(&self.stop, ms).await {
                    error = Some(ExecError::Stopped);
                    break;
                }
                done.push(event);
                continue;
            }
            if prev_was_move
                && matches!(event, OsEvent::MouseDown { .. })
                && !Self::sleep_checked(&self.stop, HOVER_MS).await
            {
                error = Some(ExecError::Stopped);
                break;
            }
            if let Err(e) = self.backend.post(&event, self.target) {
                error = Some(ExecError::Failed(e.to_string()));
                break;
            }
            self.track(&event);
            prev_was_move = matches!(event, OsEvent::MouseMove { .. });
            done.push(event);
        }
        let injected = done.iter().any(|e| !e.is_sleep());
        if error.is_some() {
            done.extend(self.release_all());
        }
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
            | Command::Inspect { .. } => {
                return self.outcome(Vec::new(), Via::Noop, false, None);
            }
            _ => {}
        }

        let mapping = frame.map(Mapping::for_frame);
        // Plan against a copy: `held` follows what is actually posted.
        let mut planned_held = self.held.clone();
        let events = match plan_events(command, mapping.as_ref(), &mut planned_held) {
            Ok(events) => events,
            Err(PlanError::NoMapping) => return ExecOutcome::failed(ExecError::NoMapping),
        };

        if !self.live {
            for event in &events {
                self.track(event);
            }
            return self.outcome(events, Via::DryRun, false, None);
        }
        self.run_live(events).await
    }

    fn held(&self) -> HeldState {
        self.held.clone()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        let events = release_all_events(&mut self.held);
        if self.live {
            for event in &events {
                // Best effort: nothing more can be done about a failure here.
                let _ = self.backend.post(event, self.target);
            }
        }
        events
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

    // ---- dry-run ----

    #[tokio::test(start_paused = true)]
    async fn dry_run_posts_nothing_and_returns_the_plan() {
        let (mut ex, backend, _) = exec(false);
        let out = run(&mut ex, click(10, 20)).await;
        assert!(out.ok());
        assert_eq!(out.via, Via::DryRun);
        assert!(!out.injected);
        assert_eq!(out.events.len(), 3);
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
        assert_eq!(backend.posted(), out.events);
        assert!(matches!(out.events[0], OsEvent::MouseMove { .. }));
        assert!(matches!(out.events[1], OsEvent::MouseDown { .. }));
        assert!(matches!(out.events[2], OsEvent::MouseUp { .. }));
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
                flags: Modifiers::CMD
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
                assert!(out.posted_t.is_some());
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
}
