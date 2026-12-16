//! Drive mode, platform-free: the element table of whatever app is in
//! front, read again every turn, and `#N` commands carried out with the
//! real pointer and keyboard.
//!
//! [`DriveSourceCore`] asks a closure for the frontmost app's pid on every
//! read (the closure answers `None` for the app or terminal that hosts the
//! agent: its controls are never listed) and keeps one [`SourceCore`] for
//! the current app; a new app replaces it.
//!
//! [`DriveExecCore`] is a decorator over the drive event executor: pixel
//! commands go to it unchanged; `press #N` / `click #N` press a plain
//! control (a button, checkbox, radio button, tab, menu item, pop-up)
//! through `AXPress` when nothing is held, and otherwise click the element's
//! centre with the real pointer through the event executor; `type #N`
//! clicks the field and then types; `focus #N` sets accessibility focus,
//! clicking a text field that will not take it. Every element is checked
//! again before acting (gone, moved, renamed, disabled).

use std::sync::{Arc, Mutex};

use vsa_types::{
    Command, CommandSink, ElementTable, ExecError, ExecOutcome, Frame, GlobalPoint, HeldState,
    Mapping, OsEvent, ParsedCommand, SessionClock, StopFlag, Via,
};

use crate::exec::{FrontPid, blocking, click_command, ok, type_command};
use crate::node::{AxNode, attr, is_text_role};
use crate::plan::focus;
use crate::table::{
    FullTree, Snapshot, SourceCore, Staleness, StoredTable, WalkLimits, check_stale, snapshot_of,
};

/// Roles `press #N` presses through `AXPress` in Drive mode. Links are
/// clicked with the pointer (a real click keeps the page's own handlers
/// and modifier behaviour); text fields are clicked to focus them.
pub(crate) const DRIVE_PRESS_ROLES: &[&str] = &[
    "AXButton",
    "AXCheckBox",
    "AXRadioButton",
    "AXMenuItem",
    "AXMenuBarItem",
    "AXMenuButton",
    "AXPopUpButton",
    "AXDisclosureTriangle",
    "AXTab",
];

/// Makes the application element for a pid.
pub(crate) type MakeApp<N> = Arc<dyn Fn(i32) -> Option<N> + Send + Sync>;

/// One app's source and the guard that asked it for its full tree.
struct Current<N: AxNode> {
    pid: i32,
    core: Arc<SourceCore<N>>,
    _full_tree: Option<FullTree<N>>,
}

/// Reads the table of the app in front (see the module docs).
pub(crate) struct DriveSourceCore<N: AxNode> {
    front: FrontPid,
    make: MakeApp<N>,
    limits: WalkLimits,
    current: Mutex<Option<Current<N>>>,
}

impl<N: AxNode> DriveSourceCore<N> {
    pub fn new(front: FrontPid, make: MakeApp<N>, limits: WalkLimits) -> Self {
        Self {
            front,
            make,
            limits,
            current: Mutex::new(None),
        }
    }

    /// The source of the app in front now, made when the app changed.
    fn core_for_front(&self) -> Option<Arc<SourceCore<N>>> {
        let pid = (self.front)()?;
        let mut slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = slot.as_ref()
            && c.pid == pid
        {
            return Some(Arc::clone(&c.core));
        }
        let app = (self.make)(pid)?;
        let full_tree = Some(FullTree::request(&app));
        let core = Arc::new(SourceCore::new(Some(app), self.limits));
        *slot = Some(Current {
            pid,
            core: Arc::clone(&core),
            _full_tree: full_tree,
        });
        Some(core)
    }

    /// Blocking: the table of the app in front for this frame. `None`
    /// when the app in front is the host (or unknown) or has no window.
    pub fn read(&self, mapping: Mapping, frame_seq: u64) -> Option<Arc<ElementTable>> {
        self.core_for_front()?.read(mapping, frame_seq)
    }

    /// The newest table with its handles, of the app read last.
    pub fn latest(&self) -> Option<Arc<StoredTable<N>>> {
        let slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().and_then(|c| c.core.latest())
    }

    /// The pid of the app read last.
    pub fn pid(&self) -> Option<i32> {
        let slot = self.current.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().map(|c| c.pid)
    }
}

/// What the blocking step decided for an element command.
#[derive(Debug, PartialEq)]
enum Step {
    /// Done through accessibility (or, not live, would be).
    Ax(Via),
    /// Click the element's centre (global points) with the pointer.
    Click(GlobalPoint),
    /// Click the field's centre, then type.
    ClickThenType(GlobalPoint),
    Failed(ExecError),
}

fn stale(why: Staleness) -> ExecError {
    let detail = match why {
        Staleness::Gone => "the element is gone",
        Staleness::RoleChanged => "the element's role changed",
        Staleness::NameChanged => "the element's name changed",
        Staleness::FrameChanged => "the element moved",
    };
    ExecError::StaleTarget(detail.to_owned())
}

/// Blocking: check the element again and decide (and, live, perform the
/// accessibility action).
fn decide<N: AxNode>(
    node: &N,
    then: &Snapshot,
    cmd: &Command,
    nothing_held: bool,
    live: bool,
    stop: &StopFlag,
) -> Step {
    let now = snapshot_of(node);
    if let Err(why) = check_stale(then, now.as_ref()) {
        return Step::Failed(stale(why));
    }
    let Some(now) = now else {
        return Step::Failed(stale(Staleness::Gone));
    };
    let focus_only = matches!(cmd, Command::FocusElement { .. });
    if !focus_only && !now.enabled {
        return Step::Failed(ExecError::ElementDisabled);
    }
    let (cx, cy) = now.frame.center();
    let center = GlobalPoint::new(cx, cy);
    if stop.is_stopped() {
        return Step::Failed(ExecError::Stopped);
    }
    let text = is_text_role(&now.role);
    match cmd {
        Command::TypeElement { .. } => Step::ClickThenType(center),
        Command::FocusElement { .. } => {
            if !live {
                return Step::Ax(Via::DryRun);
            }
            if focus(node) {
                Step::Ax(Via::AxFocus)
            } else if text {
                Step::Click(center)
            } else {
                Step::Failed(ExecError::Failed("cannot focus this element".to_owned()))
            }
        }
        _ => {
            let pressable = DRIVE_PRESS_ROLES.contains(&now.role.as_str())
                && nothing_held
                && node.actions().iter().any(|a| a == attr::PRESS);
            if !pressable {
                return Step::Click(center);
            }
            if !live {
                return Step::Ax(Via::DryRun);
            }
            if node.perform(attr::PRESS) {
                Step::Ax(Via::AxPress)
            } else {
                Step::Click(center)
            }
        }
    }
}

/// The Drive-mode executor (see the module docs).
pub(crate) struct DriveExecCore<N: AxNode> {
    source: Arc<DriveSourceCore<N>>,
    fallback: Box<dyn CommandSink>,
    clock: SessionClock,
    stop: StopFlag,
    live: bool,
}

impl<N: AxNode> DriveExecCore<N> {
    pub fn new(
        source: Arc<DriveSourceCore<N>>,
        fallback: Box<dyn CommandSink>,
        clock: SessionClock,
        stop: StopFlag,
        live: bool,
    ) -> Self {
        Self {
            source,
            fallback,
            clock,
            stop,
            live,
        }
    }

    pub fn held(&self) -> HeldState {
        self.fallback.held()
    }

    pub fn release_all(&mut self) -> Vec<OsEvent> {
        self.fallback.release_all()
    }

    pub async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        let Some(id) = (match &cmd.command {
            Command::PressElement { id }
            | Command::TypeElement { id, .. }
            | Command::FocusElement { id } => Some(*id),
            _ => None,
        }) else {
            return self.fallback.execute(cmd, frame).await;
        };
        if self.stop.is_stopped() {
            return ExecOutcome::failed(ExecError::Stopped);
        }
        let Some(stored) = self.source.latest() else {
            return ExecOutcome::failed(ExecError::NoElementTable);
        };
        let Some((node, then)) = stored.lookup(id) else {
            return ExecOutcome::failed(ExecError::UnknownElement(id));
        };
        let nothing_held = self.fallback.held().is_empty();
        let (live, stop, command) = (self.live, self.stop.clone(), cmd.command.clone());
        let step =
            blocking(move || decide(&node, &then, &command, nothing_held, live, &stop)).await;
        // Frame pixels of the frame the event executor gets (the table's
        // own mapping when there is none).
        let mapping = frame.map(Mapping::for_frame).unwrap_or(stored.mapping);
        let to_shot = |g: GlobalPoint| mapping.to_shot(g);
        match step {
            None => ExecOutcome::failed(ExecError::Failed("ax_failed".to_owned())),
            Some(Step::Failed(e)) => ExecOutcome::failed(e),
            Some(Step::Ax(via)) => ok(via, self.clock.now(), self.live),
            Some(Step::Click(g)) => match to_shot(g) {
                Some(at) => {
                    self.fallback
                        .execute(&click_command(at, cmd.index), frame)
                        .await
                }
                None => ExecOutcome::failed(ExecError::NoMapping),
            },
            Some(Step::ClickThenType(g)) => {
                let Command::TypeElement { text, .. } = &cmd.command else {
                    return ExecOutcome::failed(ExecError::Failed("ax_failed".to_owned()));
                };
                let Some(at) = to_shot(g) else {
                    return ExecOutcome::failed(ExecError::NoMapping);
                };
                let clicked = self
                    .fallback
                    .execute(&click_command(at, cmd.index), frame)
                    .await;
                if !clicked.ok() {
                    return clicked;
                }
                let mut typed = self
                    .fallback
                    .execute(&type_command(text, cmd.index), frame)
                    .await;
                let mut events = clicked.events;
                events.append(&mut typed.events);
                typed.events = events;
                typed.injected |= clicked.injected;
                typed
            }
        }
    }
}

#[cfg(test)]
mod tests;
