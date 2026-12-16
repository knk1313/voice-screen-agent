//! The Background-mode executor, platform-free: a decorator over another
//! [`CommandSink`]. It carries out what it can through accessibility (press,
//! focus, insert text, confirm or cancel) so the user's real pointer never
//! moves, and hands everything else to the inner `fallback` sink unchanged.
//! The CLI passes an event executor that posts to `PostTarget::Process(pid)`,
//! so the one event-posting loop (sleeps, stop checks, held input, release)
//! lives in that executor, not here.

use std::sync::Arc;
use std::time::{Duration, Instant};

use vsa_types::{
    AppOpener, Command, CommandSink, ExecError, ExecOutcome, Frame, GlobalPoint, HeldState,
    Mapping, MouseButton, OsEvent, ParsedCommand, Point, SessionClock, StopFlag, Via,
};

use crate::node::{AxNode, attr, is_text_role};
use crate::plan::{
    AxAttempt, ClickKind, ElementOp, Insert, Route, ax_insert, click_target, deepest_at, focus,
    route, typing_target,
};
use crate::table::{SourceCore, Staleness, check_stale, snapshot_of};

/// Failure reasons that have no variant of their own in [`ExecError`].
pub(crate) mod reason {
    pub const INSERT_UNCONFIRMED: &str = "ax_insert_unconfirmed";
    pub const AX_FAILED: &str = "ax_failed";
    pub const OPEN_FAILED: &str = "open_failed";
}

/// The process id of the app in front right now (`None`: cannot tell).
pub(crate) type FrontPid = Arc<dyn Fn() -> Option<i32> + Send + Sync>;

/// What a pixel pointer press fails with when the target app is not in
/// front (or nobody can tell which app is).
pub(crate) const NOT_IN_FRONT: &str = "the target app is not in front: use #N";

/// Pointer presses at a screenshot point: `click`, `double`, `drag` and
/// `hold mouse`. Moving the pointer and scrolling do not press anything;
/// element commands name their target from the app's own tree.
fn presses_at_a_point(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Click { .. }
            | Command::Double { .. }
            | Command::Drag { .. }
            | Command::Hold(vsa_types::HoldTarget::Mouse(_))
    )
}

/// Tunables; the defaults follow the reference client.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ExecConfig {
    /// How long an AX text insert may take to show in the field's value.
    pub insert_settle: Duration,
    /// Nodes a hit-test refinement may visit.
    pub hit_nodes: usize,
    /// How long a hit-test refinement may take; it then
    /// answers with the best node found so far.
    pub hit_time: Duration,
}

impl Default for ExecConfig {
    fn default() -> Self {
        Self {
            insert_settle: Duration::from_millis(200),
            hit_nodes: 3000,
            hit_time: Duration::from_millis(300),
        }
    }
}

/// Whether the blocking AX step may act. Asked right before every AX
/// action (press, focus, write), so a stop that arrives while the step is
/// reading still prevents the action, and a run that is not live never
/// acts at all.
#[derive(Clone, Debug)]
pub(crate) struct Acting {
    /// `false`: decide from reads only and assume the action succeeds.
    pub live: bool,
    pub stop: StopFlag,
}

impl Acting {
    /// `Err(Stopped)` when the kill switch is set; else whether to really
    /// perform the next action (`false` when not live).
    fn next(&self) -> Result<bool, ExecError> {
        if self.stop.is_stopped() {
            Err(ExecError::Stopped)
        } else {
            Ok(self.live)
        }
    }
}

/// Run blocking accessibility work off the async runtime when there is
/// one. `None` when the worker failed.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    match tokio::runtime::Handle::try_current() {
        Ok(h) => h.spawn_blocking(f).await.ok(),
        Err(_) => Some(f()),
    }
}

/// The command an element command falls back to: a left single click at
/// `at` (frame pixels). `index` is the element command's own, so logs line
/// up.
pub(crate) fn click_command(at: Point, index: usize) -> ParsedCommand {
    ParsedCommand::canonical(
        Command::Click {
            at,
            button: MouseButton::Left,
            count: 1,
        },
        index,
    )
}

/// The command `type #N "..."` falls back to after focusing or clicking
/// the element: `type "..."`.
pub(crate) fn type_command(text: &str, index: usize) -> ParsedCommand {
    ParsedCommand::canonical(
        Command::Type {
            text: text.to_owned(),
        },
        index,
    )
}

/// The model-facing detail of a stale element.
fn stale(why: Staleness) -> ExecError {
    let detail = match why {
        Staleness::Gone => "the element is gone",
        Staleness::RoleChanged => "the element's role changed",
        Staleness::NameChanged => "the element's name changed",
        Staleness::FrameChanged => "the element moved",
    };
    ExecError::StaleTarget(detail.to_owned())
}

/// What the blocking AX step decided.
enum AxStep<N> {
    /// Done through accessibility; `focused` is the field that now has focus.
    Done {
        via: Via,
        focused: Option<N>,
    },
    Failed(ExecError),
    /// No AX route: hand the command to the fallback.
    Fallback,
    /// Element command without its AX action: click the element's centre.
    ClickCenter,
    /// `type #N` without an AX insert: optionally click the element first,
    /// then type through the fallback.
    TypeKeys {
        click_first: bool,
    },
}

/// A successful outcome; `t` is taken after the AX call (or, when not
/// live, the decision) returned.
pub(crate) fn ok(via: Via, t: f64, injected: bool) -> ExecOutcome {
    ExecOutcome {
        via,
        injected,
        ..ExecOutcome::noop(Some(t))
    }
}

/// Blocking: try the AX route for a pixel command. When not live the
/// route is decided from reads only (hit test, roles, available actions)
/// and the action itself is assumed to succeed.
fn try_pixel_ax<N: AxNode>(
    app: &N,
    attempt: AxAttempt,
    mapping: Option<Mapping>,
    last_focused: Option<N>,
    cfg: ExecConfig,
    acting: &Acting,
) -> AxStep<N> {
    match attempt {
        AxAttempt::Click(p) => {
            let Some(m) = mapping else {
                return AxStep::Fallback;
            };
            let g = m.to_global(p);
            let deadline = Instant::now() + cfg.hit_time;
            let Some(hit) = deepest_at(app, g.x, g.y, cfg.hit_nodes, deadline) else {
                return AxStep::Fallback;
            };
            let Some((n, kind)) = click_target(&hit) else {
                return AxStep::Fallback;
            };
            let perform = match acting.next() {
                Ok(p) => p,
                Err(e) => return AxStep::Failed(e),
            };
            match kind {
                ClickKind::Focus if !perform || focus(&n) => AxStep::Done {
                    via: Via::AxFocus,
                    focused: Some(n),
                },
                ClickKind::Press if !perform || n.perform(attr::PRESS) => AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                },
                _ => AxStep::Fallback,
            }
        }
        AxAttempt::Insert(text) => {
            let Some(field) = typing_target(app, last_focused.as_ref()) else {
                return AxStep::Fallback;
            };
            insert_step(&field, &text, cfg, acting, AxStep::Fallback)
        }
        AxAttempt::KeyAction(action) => {
            let Some(f) = app.node_attr(attr::FOCUSED_ELEMENT) else {
                return AxStep::Fallback;
            };
            if !f.actions().iter().any(|a| a == action) {
                return AxStep::Fallback;
            }
            match acting.next() {
                Err(e) => AxStep::Failed(e),
                Ok(perform) if !perform || f.perform(action) => AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                },
                Ok(_) => AxStep::Fallback,
            }
        }
    }
}

/// Insert `text` into `field` through AX (when live), mapping the result
/// to a step; `not_possible` is the step when no AX write was accepted.
fn insert_step<N: AxNode>(
    field: &N,
    text: &str,
    cfg: ExecConfig,
    acting: &Acting,
    not_possible: AxStep<N>,
) -> AxStep<N> {
    match acting.next() {
        Err(e) => return AxStep::Failed(e),
        Ok(false) => {
            return AxStep::Done {
                via: Via::AxInsert,
                focused: Some(field.clone()),
            };
        }
        Ok(true) => {}
    }
    match ax_insert(field, text, cfg.insert_settle, &acting.stop) {
        Insert::Verified => AxStep::Done {
            via: Via::AxInsert,
            focused: Some(field.clone()),
        },
        Insert::Unconfirmed => AxStep::Failed(unconfirmed()),
        Insert::Stopped => AxStep::Failed(ExecError::Stopped),
        Insert::NotPossible => not_possible,
    }
}

fn unconfirmed() -> ExecError {
    ExecError::Failed(reason::INSERT_UNCONFIRMED.to_owned())
}

/// Blocking: re-check a listed element and act on it through AX. When not
/// live the checks run (stale, disabled, available actions) and the action
/// itself is assumed to succeed.
fn try_element_ax<N: AxNode>(
    app: Option<&N>,
    node: &N,
    then: &crate::table::Snapshot,
    op: &ElementOp,
    cfg: ExecConfig,
    acting: &Acting,
) -> AxStep<N> {
    let now = snapshot_of(node);
    if let Err(why) = check_stale(then, now.as_ref()) {
        return AxStep::Failed(stale(why));
    }
    let Some(now) = now else {
        return AxStep::Failed(stale(Staleness::Gone));
    };
    let is_focus = matches!(op, ElementOp::Focus(_));
    if !is_focus && !now.enabled {
        return AxStep::Failed(ExecError::ElementDisabled);
    }
    // Focus `n` (when live): Ok(true) when focused or assumed focused.
    let try_focus = |n: &N| acting.next().map(|perform| !perform || focus(n));
    let focused = |n: &N| AxStep::Done {
        via: Via::AxFocus,
        focused: Some(n.clone()),
    };
    let text_field = is_text_role(&now.role);
    match op {
        ElementOp::Press(_) | ElementOp::Focus(_)
            if text_field || matches!(op, ElementOp::Focus(_)) =>
        {
            match try_focus(node) {
                Err(e) => AxStep::Failed(e),
                Ok(true) => focused(node),
                Ok(false) => AxStep::ClickCenter,
            }
        }
        ElementOp::Press(_) | ElementOp::Focus(_) => {
            if !node.actions().iter().any(|a| a == attr::PRESS) {
                return AxStep::ClickCenter;
            }
            match acting.next() {
                Err(e) => AxStep::Failed(e),
                Ok(perform) if !perform || node.perform(attr::PRESS) => AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                },
                Ok(_) => AxStep::ClickCenter,
            }
        }
        ElementOp::Type(_, text) => {
            match try_focus(node) {
                Err(e) => return AxStep::Failed(e),
                Ok(false) => return AxStep::TypeKeys { click_first: true },
                Ok(true) => {}
            }
            let field = if text_field {
                Some(node.clone())
            } else {
                app.and_then(|a| typing_target(a, None))
            };
            let Some(field) = field else {
                return AxStep::TypeKeys { click_first: false };
            };
            insert_step(
                &field,
                text,
                cfg,
                acting,
                AxStep::TypeKeys { click_first: false },
            )
        }
    }
}

fn ax_failed() -> ExecError {
    ExecError::Failed(reason::AX_FAILED.to_owned())
}

/// The executor state, generic over the accessibility node type.
pub(crate) struct ExecCore<N: AxNode> {
    source: Arc<SourceCore<N>>,
    fallback: Box<dyn CommandSink>,
    opener: Arc<dyn AppOpener>,
    clock: SessionClock,
    stop: StopFlag,
    /// When false nothing reaches the app: AX routes are decided from reads
    /// and reported as `Via::DryRun`, `open` only resolves the name, and the
    /// fallback (itself not live) plans the rest.
    live: bool,
    last_focused: Option<N>,
    cfg: ExecConfig,
    /// The target app's pid and how to read the app in front: a pixel
    /// pointer press needs the target app in front (see
    /// [`ExecCore::set_front_check`]). `None`: no check.
    front: Option<(i32, FrontPid)>,
}

impl<N: AxNode> ExecCore<N> {
    pub fn new(
        source: Arc<SourceCore<N>>,
        fallback: Box<dyn CommandSink>,
        opener: Arc<dyn AppOpener>,
        clock: SessionClock,
        stop: StopFlag,
        live: bool,
    ) -> Self {
        Self {
            source,
            fallback,
            opener,
            clock,
            stop,
            live,
            last_focused: None,
            cfg: ExecConfig::default(),
            front: None,
        }
    }

    /// Require the app `pid` to be in front for every pixel pointer press
    /// (`click`, `double`, `drag`, `hold mouse` at screenshot coordinates).
    /// The screenshot shows the app in front: when the target app is
    /// covered, the planner and the safety check saw another app at X Y,
    /// and the press would reach whatever the hidden target app has there.
    pub fn set_front_check(&mut self, pid: i32, front: FrontPid) {
        self.front = Some((pid, front));
    }

    /// `Err` when `cmd` presses at a screenshot point and the target app is
    /// not known to be in front.
    fn check_front(&self, cmd: &Command) -> Result<(), ExecError> {
        let Some((pid, front)) = &self.front else {
            return Ok(());
        };
        if !presses_at_a_point(cmd) || front() == Some(*pid) {
            return Ok(());
        }
        Err(ExecError::Failed(NOT_IN_FRONT.to_owned()))
    }

    fn acting(&self) -> Acting {
        Acting {
            live: self.live,
            stop: self.stop.clone(),
        }
    }

    #[cfg(test)]
    pub fn set_config(&mut self, cfg: ExecConfig) {
        self.cfg = cfg;
    }

    /// What the fallback holds: this executor never holds input itself.
    pub fn held(&self) -> HeldState {
        self.fallback.held()
    }

    pub fn release_all(&mut self) -> Vec<OsEvent> {
        self.fallback.release_all()
    }

    pub async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        if let Err(e) = self.check_front(&cmd.command) {
            return ExecOutcome::failed(e);
        }
        match route(&cmd.command, &self.fallback.held()) {
            Route::Delegate => self.fallback.execute(cmd, frame).await,
            Route::Guide => ExecOutcome::failed(ExecError::WrongSink("guide")),
            Route::Open(name) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(ExecError::Stopped);
                }
                self.open(name).await
            }
            Route::Element(op) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(ExecError::Stopped);
                }
                self.element(cmd.index, op, frame).await
            }
            Route::Pixel(attempt) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(ExecError::Stopped);
                }
                self.pixel(cmd, attempt, frame).await
            }
        }
    }

    async fn open(&mut self, name: String) -> ExecOutcome {
        let opener = Arc::clone(&self.opener);
        let check_only = !self.live;
        let result = blocking(move || opener.open(&name, false, check_only)).await;
        let t = self.clock.now();
        match result {
            Some(Ok(())) if check_only => ok(Via::DryRun, t, false),
            Some(Ok(())) => ok(Via::Subprocess, t, true),
            Some(Err(e)) => ExecOutcome::failed(ExecError::Failed(e)),
            None => ExecOutcome::failed(ExecError::Failed(reason::OPEN_FAILED.to_owned())),
        }
    }

    /// Record a successful AX step (when not live: one that would be taken).
    /// Stamped now, after the AX call returned.
    fn ax_done(&mut self, via: Via, focused: Option<N>) -> ExecOutcome {
        let t = self.clock.now();
        if !self.live {
            return ok(Via::DryRun, t, false);
        }
        if focused.is_some() {
            self.last_focused = focused;
        }
        ok(via, t, true)
    }

    /// A pixel command with an AX shortcut: try it, else hand the command
    /// to the fallback as it is.
    async fn pixel(
        &mut self,
        cmd: &ParsedCommand,
        attempt: AxAttempt,
        frame: Option<&Frame>,
    ) -> ExecOutcome {
        if let Some(app) = self.source.app().cloned() {
            let mapping = frame.map(Mapping::for_frame);
            let last = self.last_focused.clone();
            let cfg = self.cfg;
            let acting = self.acting();
            let step =
                blocking(move || try_pixel_ax(&app, attempt, mapping, last, cfg, &acting)).await;
            match step {
                Some(AxStep::Done { via, focused }) => return self.ax_done(via, focused),
                Some(AxStep::Failed(why)) => return ExecOutcome::failed(why),
                None => return ExecOutcome::failed(ax_failed()),
                Some(_) => {}
            }
        }
        self.fallback.execute(cmd, frame).await
    }

    async fn element(&mut self, index: usize, op: ElementOp, frame: Option<&Frame>) -> ExecOutcome {
        let id = match &op {
            ElementOp::Press(id) | ElementOp::Focus(id) | ElementOp::Type(id, _) => *id,
        };
        let Some(stored) = self.source.latest() else {
            return ExecOutcome::failed(ExecError::NoElementTable);
        };
        let Some((node, then)) = stored.lookup(id) else {
            return ExecOutcome::failed(ExecError::UnknownElement(id));
        };
        let app = self.source.app().cloned();
        let cfg = self.cfg;
        let op_for_ax = op.clone();
        let then_for_ax = then.clone();
        let acting = self.acting();
        let step = blocking(move || {
            try_element_ax(app.as_ref(), &node, &then_for_ax, &op_for_ax, cfg, &acting)
        })
        .await;
        // The element's centre in the pixels of the frame the fallback gets
        // (the table's own mapping when there is no frame).
        let center = {
            let (cx, cy) = then.frame.center();
            let mapping = frame.map(Mapping::for_frame).unwrap_or(stored.mapping);
            mapping.to_shot(GlobalPoint::new(cx, cy))
        };
        match step {
            None => ExecOutcome::failed(ax_failed()),
            Some(AxStep::Done { via, focused }) => self.ax_done(via, focused),
            Some(AxStep::Failed(why)) => ExecOutcome::failed(why),
            Some(AxStep::Fallback) | Some(AxStep::ClickCenter) => match center {
                Some(at) => {
                    self.fallback
                        .execute(&click_command(at, index), frame)
                        .await
                }
                None => ExecOutcome::failed(ExecError::NoMapping),
            },
            Some(AxStep::TypeKeys { click_first }) => {
                let ElementOp::Type(_, text) = op else {
                    return ExecOutcome::failed(ax_failed());
                };
                let mut events = Vec::new();
                let mut injected = false;
                if click_first {
                    let Some(at) = center else {
                        return ExecOutcome::failed(ExecError::NoMapping);
                    };
                    let out = self
                        .fallback
                        .execute(&click_command(at, index), frame)
                        .await;
                    if !out.ok() {
                        return out;
                    }
                    injected = out.injected;
                    events = out.events;
                }
                let mut out = self
                    .fallback
                    .execute(&type_command(&text, index), frame)
                    .await;
                events.append(&mut out.events);
                out.events = events;
                out.injected |= injected;
                out
            }
        }
    }
}

#[cfg(test)]
mod tests;
