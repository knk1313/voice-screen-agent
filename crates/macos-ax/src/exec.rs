//! The Background-mode executor, platform-free: a decorator over another
//! [`CommandSink`]. It carries out what it can through accessibility (press,
//! focus, insert text, confirm or cancel) so the user's real pointer never
//! moves, and hands everything else to the inner `fallback` sink unchanged.
//! The CLI passes an event executor that posts to `PostTarget::Process(pid)`,
//! so the one event-posting loop (sleeps, stop checks, held input, release)
//! lives in that executor, not here.

use std::sync::Arc;
use std::time::Duration;

use vsa_types::{
    AppOpener, Command, CommandSink, ExecOutcome, Frame, GlobalPoint, HeldState, Mapping,
    MouseButton, OsEvent, ParsedCommand, Point, SessionClock, StopFlag, Via,
};

use crate::node::{AxNode, attr, is_text_role};
use crate::plan::{
    AxAttempt, ClickKind, ElementOp, Insert, Route, ax_insert, click_target, deepest_at, focus,
    route, typing_target,
};
use crate::table::{SourceCore, check_stale, snapshot_of};

/// Error reasons this executor reports (short and machine-readable).
pub(crate) mod reason {
    pub const STOPPED: &str = "stopped";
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
}

impl Default for ExecConfig {
    fn default() -> Self {
        Self {
            insert_settle: Duration::from_millis(200),
            hit_nodes: 3000,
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

/// Double-quoted text in the grammar's canonical form: `\`, `"`, newline,
/// carriage return and tab escaped (the same escapes as `vsa_grammar`'s
/// `quote`), so the line stays on one line and reads back unchanged.
pub(crate) fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The command an element command falls back to: a left single click at
/// `at` (frame pixels). `line` is built by hand in the grammar's canonical
/// form (`click X Y left`) because this crate does not depend on the
/// grammar; `index` is the element command's own, so logs line up.
pub(crate) fn click_command(at: Point, index: usize) -> ParsedCommand {
    ParsedCommand {
        command: Command::Click {
            at,
            button: MouseButton::Left,
            count: 1,
        },
        line: format!("click {} {} left", at.x, at.y),
        source: None,
        index,
    }
}

/// The command `type #N "..."` falls back to after focusing or clicking
/// the element: `type "..."`, its line in canonical form (see [`quote`]).
pub(crate) fn type_command(text: &str, index: usize) -> ParsedCommand {
    ParsedCommand {
        command: Command::Type {
            text: text.to_owned(),
        },
        line: format!("type {}", quote(text)),
        source: None,
        index,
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

fn ok(via: Via, t: f64, injected: bool) -> ExecOutcome {
    ExecOutcome {
        events: Vec::new(),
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
                return AxStep::Fallback;
            };
            let g = m.to_global(p);
            let Some(hit) = deepest_at(app, g.x, g.y, cfg.hit_nodes) else {
                return AxStep::Fallback;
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
                _ => AxStep::Fallback,
            }
        }
        AxAttempt::Insert(text) => {
            let Some(field) = typing_target(app, last_focused.as_ref()) else {
                return AxStep::Fallback;
            };
            match ax_insert(&field, &text, cfg.insert_settle) {
                Insert::Verified => AxStep::Done {
                    via: Via::AxInsert,
                    focused: Some(field),
                },
                Insert::Unconfirmed => AxStep::Failed(reason::INSERT_UNCONFIRMED),
                Insert::NotPossible => AxStep::Fallback,
            }
        }
        AxAttempt::KeyAction(action) => {
            let Some(f) = app.node_attr(attr::FOCUSED_ELEMENT) else {
                return AxStep::Fallback;
            };
            if f.actions().iter().any(|a| a == action) && f.perform(action) {
                AxStep::Done {
                    via: Via::AxPress,
                    focused: None,
                }
            } else {
                AxStep::Fallback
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
    source: Arc<SourceCore<N>>,
    fallback: Box<dyn CommandSink>,
    opener: Arc<dyn AppOpener>,
    clock: SessionClock,
    stop: StopFlag,
    last_focused: Option<N>,
    cfg: ExecConfig,
}

impl<N: AxNode> ExecCore<N> {
    pub fn new(
        source: Arc<SourceCore<N>>,
        fallback: Box<dyn CommandSink>,
        opener: Arc<dyn AppOpener>,
        clock: SessionClock,
        stop: StopFlag,
    ) -> Self {
        Self {
            source,
            fallback,
            opener,
            clock,
            stop,
            last_focused: None,
            cfg: ExecConfig::default(),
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
        match route(&cmd.command, &self.fallback.held()) {
            Route::Delegate => self.fallback.execute(cmd, frame).await,
            Route::Guide => ExecOutcome::failed(reason::GUIDE),
            Route::Open(name) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(reason::STOPPED);
                }
                self.open(name).await
            }
            Route::Element(op) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(reason::STOPPED);
                }
                self.element(cmd.index, op, frame).await
            }
            Route::Pixel(attempt) => {
                if self.stop.is_stopped() {
                    return ExecOutcome::failed(reason::STOPPED);
                }
                self.pixel(cmd, attempt, frame).await
            }
        }
    }

    async fn open(&mut self, name: String) -> ExecOutcome {
        let opener = Arc::clone(&self.opener);
        let t = self.clock.now();
        match blocking(move || opener.open(&name, false, false)).await {
            Some(Ok(())) => ok(Via::Subprocess, t, true),
            Some(Err(e)) => ExecOutcome::failed(e),
            None => ExecOutcome::failed("open_failed"),
        }
    }

    /// Record a successful AX step.
    fn ax_done(&mut self, via: Via, focused: Option<N>, t: f64) -> ExecOutcome {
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
            let t = self.clock.now();
            let step = blocking(move || try_pixel_ax(&app, attempt, mapping, last, cfg)).await;
            match step {
                Some(AxStep::Done { via, focused }) => return self.ax_done(via, focused, t),
                Some(AxStep::Failed(why)) => return ExecOutcome::failed(why),
                None => return ExecOutcome::failed(reason::AX_FAILED),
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
            return ExecOutcome::failed(reason::NO_TABLE);
        };
        let Some((node, then)) = stored.lookup(id) else {
            return ExecOutcome::failed(reason::UNKNOWN_ELEMENT);
        };
        let app = self.source.app().cloned();
        let cfg = self.cfg;
        let t = self.clock.now();
        let op_for_ax = op.clone();
        let then_for_ax = then.clone();
        let step =
            blocking(move || try_element_ax(app.as_ref(), &node, &then_for_ax, &op_for_ax, cfg))
                .await;
        // The element's centre in the pixels of the frame the fallback gets
        // (the table's own mapping when there is no frame).
        let center = {
            let (cx, cy) = then.frame.center();
            let mapping = frame.map(Mapping::for_frame).unwrap_or(stored.mapping);
            mapping.to_shot(GlobalPoint::new(cx, cy))
        };
        match step {
            None => ExecOutcome::failed(reason::AX_FAILED),
            Some(AxStep::Done { via, focused }) => self.ax_done(via, focused, t),
            Some(AxStep::Failed(why)) => ExecOutcome::failed(why),
            Some(AxStep::Fallback) | Some(AxStep::ClickCenter) => match center {
                Some(at) => {
                    self.fallback
                        .execute(&click_command(at, index), frame)
                        .await
                }
                None => ExecOutcome::failed(reason::NO_MAPPING),
            },
            Some(AxStep::TypeKeys { click_first }) => {
                let ElementOp::Type(_, text) = op else {
                    return ExecOutcome::failed(reason::AX_FAILED);
                };
                let mut events = Vec::new();
                let mut injected = false;
                if click_first {
                    let Some(at) = center else {
                        return ExecOutcome::failed(reason::NO_MAPPING);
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
