//! The Background-mode executor, platform-free: accessibility first, else
//! events posted to the target process only, so the user's real pointer
//! never moves.

use std::sync::Arc;
use std::time::Duration;

use vsa_types::{
    AppOpener, Command, ExecOutcome, Frame, HeldState, InputBackend, Mapping, MouseButton, OsEvent,
    ParsedCommand, PostTarget, SessionClock, StopFlag, Via,
};

use crate::EventPlanner;
use crate::node::{AxNode, attr, is_text_role};
use crate::plan::{
    AxAttempt, ClickKind, ElementOp, Insert, Route, ax_insert, click_target, deepest_at, focus,
    route, typing_target,
};
use crate::table::{SourceCore, check_stale, snapshot_of};

/// Error reasons this executor reports (short and machine-readable).
pub(crate) mod reason {
    pub const STOPPED: &str = "stopped";
    pub const NO_PLANNER: &str = "no_event_planner";
    pub const NO_TABLE: &str = "no_element_table";
    pub const UNKNOWN_ELEMENT: &str = "unknown_element";
    pub const STALE: &str = "stale_target";
    pub const DISABLED: &str = "element_disabled";
    pub const NO_MAPPING: &str = "no_frame_mapping";
    pub const INSERT_UNCONFIRMED: &str = "ax_insert_unconfirmed";
    pub const AX_FAILED: &str = "ax_failed";
    pub const GUIDE: &str = "guide commands need an overlay";
}

/// Tunables; the defaults follow the reference client.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ExecConfig {
    /// How long an AX text insert may take to show in the field's value.
    pub insert_settle: Duration,
    /// Nodes a hit-test refinement may visit.
    pub hit_nodes: usize,
    /// Pause between a move and the following mouse-down, so the target
    /// sees hover.
    pub hover_pause: Duration,
}

impl Default for ExecConfig {
    fn default() -> Self {
        Self {
            insert_settle: Duration::from_millis(200),
            hit_nodes: 3000,
            hover_pause: Duration::from_millis(15),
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

/// Sleep in short slices so a stop is noticed. `false` when stopped.
async fn sleep_checked(ms: u32, stop: &StopFlag) -> bool {
    let mut left = u64::from(ms);
    while left > 0 {
        if stop.is_stopped() {
            return false;
        }
        let step = left.min(50);
        tokio::time::sleep(Duration::from_millis(step)).await;
        left -= step;
    }
    !stop.is_stopped()
}

/// The events that let go of everything in `held`, clearing it: the mouse
/// button first, then keys in reverse press order with the flags of the
/// modifiers still down.
pub(crate) fn release_events(held: &mut HeldState) -> Vec<OsEvent> {
    let mut out = Vec::new();
    if let Some(button) = held.button.take() {
        out.push(OsEvent::MouseUp {
            at: None,
            button,
            click_state: 1,
            flags: held.flags(),
        });
    }
    while let Some(key) = held.keys.pop() {
        out.push(OsEvent::KeyUp {
            key,
            flags: held.flags(),
        });
    }
    out
}

/// Update `held` from one event that was actually posted.
pub(crate) fn track_held(held: &mut HeldState, e: &OsEvent) {
    match e {
        OsEvent::KeyDown { key, .. } => {
            if !held.keys.contains(key) {
                held.keys.push(key.clone());
            }
        }
        OsEvent::KeyUp { key, .. } => held.keys.retain(|k| k != key),
        OsEvent::MouseDown { button, .. } => held.button = Some(*button),
        OsEvent::MouseUp { .. } => held.button = None,
        _ => {}
    }
}

/// What the blocking AX step decided.
enum AxStep<N> {
    /// Done through accessibility; `focused` is the field that now has focus.
    Done {
        via: Via,
        focused: Option<N>,
    },
    Failed(&'static str),
    /// No AX route: post events.
    Events,
    /// Element command without its AX action: click the element's centre.
    ClickCenter,
    /// `type #N` without an AX insert: optionally click the element first,
    /// then type with key events.
    TypeKeys {
        click_first: bool,
    },
}

fn ok(via: Via, t: f64, events: Vec<OsEvent>, injected: bool) -> ExecOutcome {
    ExecOutcome {
        events,
        posted_t: Some(t),
        injected,
        via,
        error: None,
    }
}

/// Blocking: try the AX route for a pixel command.
fn try_pixel_ax<N: AxNode>(
    app: &N,
    attempt: AxAttempt,
    mapping: Option<Mapping>,
    last_focused: Option<N>,
    cfg: ExecConfig,
) -> AxStep<N> {
    match attempt {
        AxAttempt::Click(p) => {
            let Some(m) = mapping else {
                return AxStep::Events;
            };
            let g = m.to_global(p);
            let Some(hit) = deepest_at(app, g.x, g.y, cfg.hit_nodes) else {
                return AxStep::Events;
            };
            match click_target(&hit) {
                Some((n, ClickKind::Focus)) if focus(&n) => AxStep::Done {
                    via: Via::AxFocus,
                    focused: Some(n),
                },
                Some((n, ClickKind::Press)) if n.perform(attr::PRESS) => AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                },
                _ => AxStep::Events,
            }
        }
        AxAttempt::Insert(text) => {
            let Some(field) = typing_target(app, last_focused.as_ref()) else {
                return AxStep::Events;
            };
            match ax_insert(&field, &text, cfg.insert_settle) {
                Insert::Verified => AxStep::Done {
                    via: Via::AxInsert,
                    focused: Some(field),
                },
                Insert::Unconfirmed => AxStep::Failed(reason::INSERT_UNCONFIRMED),
                Insert::NotPossible => AxStep::Events,
            }
        }
        AxAttempt::KeyAction(action) => {
            let Some(f) = app.node_attr(attr::FOCUSED_ELEMENT) else {
                return AxStep::Events;
            };
            if f.actions().iter().any(|a| a == action) && f.perform(action) {
                AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                }
            } else {
                AxStep::Events
            }
        }
    }
}

/// Blocking: re-check a listed element and act on it through AX.
fn try_element_ax<N: AxNode>(
    app: Option<&N>,
    node: &N,
    then: &crate::table::Snapshot,
    op: &ElementOp,
    cfg: ExecConfig,
) -> AxStep<N> {
    let now = snapshot_of(node);
    if check_stale(then, now.as_ref()).is_err() {
        return AxStep::Failed(reason::STALE);
    }
    let Some(now) = now else {
        return AxStep::Failed(reason::STALE);
    };
    let is_focus = matches!(op, ElementOp::Focus(_));
    if !is_focus && !now.enabled {
        return AxStep::Failed(reason::DISABLED);
    }
    let text_field = is_text_role(&now.role);
    match op {
        ElementOp::Press(_) if text_field => {
            if focus(node) {
                AxStep::Done {
                    via: Via::AxFocus,
                    focused: Some(node.clone()),
                }
            } else {
                AxStep::ClickCenter
            }
        }
        ElementOp::Press(_) => {
            if node.actions().iter().any(|a| a == attr::PRESS) && node.perform(attr::PRESS) {
                AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                }
            } else {
                AxStep::ClickCenter
            }
        }
        ElementOp::Focus(_) => {
            if focus(node) {
                AxStep::Done {
                    via: Via::AxFocus,
                    focused: Some(node.clone()),
                }
            } else {
                AxStep::ClickCenter
            }
        }
        ElementOp::Type(_, text) => {
            if !focus(node) {
                return AxStep::TypeKeys { click_first: true };
            }
            let field = if text_field {
                Some(node.clone())
            } else {
                app.and_then(|a| typing_target(a, None))
            };
            let Some(field) = field else {
                return AxStep::TypeKeys { click_first: false };
            };
            match ax_insert(&field, text, cfg.insert_settle) {
                Insert::Verified => AxStep::Done {
                    via: Via::AxInsert,
                    focused: Some(field),
                },
                Insert::Unconfirmed => AxStep::Failed(reason::INSERT_UNCONFIRMED),
                Insert::NotPossible => AxStep::TypeKeys { click_first: false },
            }
        }
    }
}

/// The executor state, generic over the accessibility node type.
pub(crate) struct ExecCore<N: AxNode> {
    pid: i32,
    source: Arc<SourceCore<N>>,
    backend: Box<dyn InputBackend>,
    opener: Arc<dyn AppOpener>,
    clock: SessionClock,
    stop: StopFlag,
    planner: Option<EventPlanner>,
    held: HeldState,
    last_focused: Option<N>,
    cfg: ExecConfig,
}

impl<N: AxNode> ExecCore<N> {
    pub fn new(
        pid: i32,
        source: Arc<SourceCore<N>>,
        backend: Box<dyn InputBackend>,
        opener: Arc<dyn AppOpener>,
        clock: SessionClock,
        stop: StopFlag,
    ) -> Self {
        Self {
            pid,
            source,
            backend,
            opener,
            clock,
            stop,
            planner: None,
            held: HeldState::default(),
            last_focused: None,
            cfg: ExecConfig::default(),
        }
    }

    pub fn set_planner(&mut self, planner: EventPlanner) {
        self.planner = Some(planner);
    }

    #[cfg(test)]
    pub fn set_config(&mut self, cfg: ExecConfig) {
        self.cfg = cfg;
    }

    pub fn held(&self) -> HeldState {
        self.held.clone()
    }

    pub fn release_all(&mut self) -> Vec<OsEvent> {
        let events = release_events(&mut self.held);
        for e in &events {
            // Best effort: a failed release must not stop the others.
            let _ = self.backend.post(e, PostTarget::Process(self.pid));
        }
        events
    }

    pub async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        if self.stop.is_stopped() {
            return ExecOutcome::failed(reason::STOPPED);
        }
        let mapping = frame.map(Mapping::for_frame);
        match route(&cmd.command, &self.held) {
            Route::Noop => ok(Via::Noop, self.clock.now(), Vec::new(), false),
            Route::Wait(ms) => {
                if sleep_checked(ms, &self.stop).await {
                    ok(Via::Noop, self.clock.now(), Vec::new(), false)
                } else {
                    ExecOutcome::failed(reason::STOPPED)
                }
            }
            Route::Open(name) => self.open(name).await,
            Route::Guide => ExecOutcome::failed(reason::GUIDE),
            Route::Element(op) => self.element(op).await,
            Route::Pixel(attempt) => self.pixel(&cmd.command, attempt, mapping).await,
        }
    }

    async fn open(&mut self, name: String) -> ExecOutcome {
        let opener = Arc::clone(&self.opener);
        let t = self.clock.now();
        match blocking(move || opener.open(&name, false, false)).await {
            Some(Ok(())) => ok(Via::Subprocess, t, Vec::new(), true),
            Some(Err(e)) => ExecOutcome::failed(e),
            None => ExecOutcome::failed("open_failed"),
        }
    }

    /// Record a successful AX step.
    fn ax_done(&mut self, via: Via, focused: Option<N>, t: f64) -> ExecOutcome {
        if focused.is_some() {
            self.last_focused = focused;
        }
        ok(via, t, Vec::new(), true)
    }

    async fn pixel(
        &mut self,
        cmd: &Command,
        attempt: Option<AxAttempt>,
        mapping: Option<Mapping>,
    ) -> ExecOutcome {
        if let (Some(attempt), Some(app)) = (attempt, self.source.app().cloned()) {
            let last = self.last_focused.clone();
            let cfg = self.cfg;
            let t = self.clock.now();
            let step = blocking(move || try_pixel_ax(&app, attempt, mapping, last, cfg)).await;
            match step {
                Some(AxStep::Done { via, focused }) => return self.ax_done(via, focused, t),
                Some(AxStep::Failed(why)) => return ExecOutcome::failed(why),
                None => return ExecOutcome::failed(reason::AX_FAILED),
                Some(_) => {}
            }
        }
        self.post_planned(cmd, mapping.as_ref()).await
    }

    async fn element(&mut self, op: ElementOp) -> ExecOutcome {
        let id = match &op {
            ElementOp::Press(id) | ElementOp::Focus(id) | ElementOp::Type(id, _) => *id,
        };
        let Some(stored) = self.source.latest() else {
            return ExecOutcome::failed(reason::NO_TABLE);
        };
        let Some((node, then)) = stored.lookup(id) else {
            return ExecOutcome::failed(reason::UNKNOWN_ELEMENT);
        };
        let mapping = stored.mapping;
        let app = self.source.app().cloned();
        let cfg = self.cfg;
        let t = self.clock.now();
        let op_for_ax = op.clone();
        let then_for_ax = then.clone();
        let step =
            blocking(move || try_element_ax(app.as_ref(), &node, &then_for_ax, &op_for_ax, cfg))
                .await;
        let center = {
            let (cx, cy) = then.frame.center();
            mapping.to_shot(vsa_types::GlobalPoint::new(cx, cy))
        };
        let click = |at| Command::Click {
            at,
            button: MouseButton::Left,
            count: 1,
        };
        match step {
            None => ExecOutcome::failed(reason::AX_FAILED),
            Some(AxStep::Done { via, focused }) => self.ax_done(via, focused, t),
            Some(AxStep::Failed(why)) => ExecOutcome::failed(why),
            Some(AxStep::Events) | Some(AxStep::ClickCenter) => match center {
                Some(at) => self.post_planned(&click(at), Some(&mapping)).await,
                None => ExecOutcome::failed(reason::NO_MAPPING),
            },
            Some(AxStep::TypeKeys { click_first }) => {
                let ElementOp::Type(_, text) = op else {
                    return ExecOutcome::failed(reason::AX_FAILED);
                };
                let mut events = Vec::new();
                if click_first {
                    let Some(at) = center else {
                        return ExecOutcome::failed(reason::NO_MAPPING);
                    };
                    let out = self.post_planned(&click(at), Some(&mapping)).await;
                    if !out.ok() {
                        return out;
                    }
                    events = out.events;
                }
                let mut out = self
                    .post_planned(&Command::Type { text }, Some(&mapping))
                    .await;
                events.append(&mut out.events);
                out.events = events;
                out
            }
        }
    }

    /// Plan the command's events and post them to the target process.
    async fn post_planned(&mut self, cmd: &Command, mapping: Option<&Mapping>) -> ExecOutcome {
        let Some(planner) = self.planner.clone() else {
            return ExecOutcome::failed(reason::NO_PLANNER);
        };
        let mut scratch = self.held.clone();
        let events = match planner(cmd, mapping, &mut scratch) {
            Ok(e) => e,
            Err(e) => return ExecOutcome::failed(e),
        };
        if events.is_empty() {
            return ok(Via::Noop, self.clock.now(), events, false);
        }
        let target = PostTarget::Process(self.pid);
        let mut posted_t = None;
        let mut prev_move = false;
        let mut failure: Option<String> = None;
        for e in &events {
            if self.stop.is_stopped() {
                failure = Some(reason::STOPPED.to_owned());
                break;
            }
            if let OsEvent::Sleep { ms } = e {
                if !sleep_checked(*ms, &self.stop).await {
                    failure = Some(reason::STOPPED.to_owned());
                    break;
                }
                continue;
            }
            if prev_move && matches!(e, OsEvent::MouseDown { .. }) {
                tokio::time::sleep(self.cfg.hover_pause).await;
            }
            prev_move = matches!(e, OsEvent::MouseMove { .. });
            if let Err(err) = self.backend.post(e, target) {
                failure = Some(err.to_string());
                break;
            }
            track_held(&mut self.held, e);
            posted_t = Some(self.clock.now());
        }
        let injected = posted_t.is_some();
        if let Some(why) = failure {
            self.release_all();
            return ExecOutcome {
                events,
                posted_t,
                injected,
                via: if injected { Via::PidEvents } else { Via::Noop },
                error: Some(why),
            };
        }
        ExecOutcome {
            events,
            posted_t: posted_t.or_else(|| Some(self.clock.now())),
            injected,
            via: Via::PidEvents,
            error: None,
        }
    }
}

#[cfg(test)]
mod tests;
