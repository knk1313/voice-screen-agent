//! The parsed form of one command line.
//!
//! The grammar crate turns model text into these; everything downstream
//! (safety, executors, the planner loop) matches on [`Command`] and never
//! re-parses text. Coordinates are always screenshot pixels by the time a
//! command exists, whatever space the model wrote them in.

use crate::geometry::{Point, Rect};
use crate::key::{Key, MouseButton};

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    // --- pointer and keyboard (act on the computer) ---
    Move {
        at: Point,
    },
    /// `count` is 1..=3.
    Click {
        at: Point,
        button: MouseButton,
        count: u8,
    },
    Double {
        at: Point,
    },
    Drag {
        from: Point,
        to: Point,
    },
    /// `dx`/`dy` are an amount in screenshot pixels; `dy > 0` scrolls down.
    Scroll {
        at: Point,
        dx: i32,
        dy: i32,
    },
    Type {
        text: String,
    },
    /// Modifiers first, in the order written, then the main keys.
    Press {
        keys: Vec<Key>,
    },
    Hold(HoldTarget),
    Release(ReleaseTarget),
    Wait {
        ms: u32,
    },
    /// Open or bring forward an app, or open a folder, by name.
    Open {
        name: String,
    },

    // --- accessibility elements (ids from this turn's ElementTable) ---
    PressElement {
        id: u32,
    },
    TypeElement {
        id: u32,
        text: String,
    },
    FocusElement {
        id: u32,
    },

    // --- no OS input ---
    /// Zoom into a region; the crop is attached to the next turn.
    Inspect {
        rect: Rect,
    },
    Say {
        text: String,
    },
    Note {
        text: String,
    },
    Task(TaskOp),
    Done {
        summary: String,
    },

    // --- guide mode: show on the overlay, never act ---
    PointAt {
        at: Point,
        label: Option<String>,
    },
    PointElement {
        id: u32,
        label: Option<String>,
    },
    Circle {
        center: Point,
        radius: i32,
    },
    Arrow {
        from: Point,
        to: Point,
    },
    Highlight {
        rect: Rect,
    },
    Clear,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HoldTarget {
    Key(Key),
    Mouse(MouseButton),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReleaseTarget {
    Key(Key),
    Mouse,
    All,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TaskOp {
    Add { text: String },
    Activate { id: u64 },
    Done { id: u64 },
}

impl Command {
    /// The verb as the grammar spells it (element and guide variants share
    /// the verb of the line they come from: `press #3` is "press").
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Move { .. } => "move",
            Self::Click { .. } => "click",
            Self::Double { .. } => "double",
            Self::Drag { .. } => "drag",
            Self::Scroll { .. } => "scroll",
            Self::Type { .. } | Self::TypeElement { .. } => "type",
            Self::Press { .. } | Self::PressElement { .. } => "press",
            Self::Hold(_) => "hold",
            Self::Release(_) => "release",
            Self::Wait { .. } => "wait",
            Self::Open { .. } => "open",
            Self::FocusElement { .. } => "focus",
            Self::Inspect { .. } => "inspect",
            Self::Say { .. } => "say",
            Self::Note { .. } => "note",
            Self::Task(_) => "task",
            Self::Done { .. } => "done",
            Self::PointAt { .. } | Self::PointElement { .. } => "point",
            Self::Circle { .. } => "circle",
            Self::Arrow { .. } => "arrow",
            Self::Highlight { .. } => "highlight",
            Self::Clear => "clear",
        }
    }

    /// Commands that can change the outside world. Safety and the
    /// "wait for the screen to react" logic key off this.
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::Click { .. }
                | Self::Double { .. }
                | Self::Drag { .. }
                | Self::Type { .. }
                | Self::Press { .. }
                | Self::Hold(_)
                | Self::Scroll { .. }
                | Self::Open { .. }
                | Self::PressElement { .. }
                | Self::TypeElement { .. }
                | Self::FocusElement { .. }
        )
    }

    /// Commands that only draw on the overlay.
    pub fn is_show(&self) -> bool {
        matches!(
            self,
            Self::PointAt { .. }
                | Self::PointElement { .. }
                | Self::Circle { .. }
                | Self::Arrow { .. }
                | Self::Highlight { .. }
                | Self::Clear
        )
    }

    /// Commands Guide mode lets through (it explains and shows, never acts).
    pub fn allowed_in_guide(&self) -> bool {
        self.is_show()
            || matches!(
                self,
                Self::Say { .. } | Self::Note { .. } | Self::Inspect { .. } | Self::Done { .. }
            )
    }

    /// The element id an element command refers to.
    pub fn element_id(&self) -> Option<u32> {
        match self {
            Self::PressElement { id }
            | Self::TypeElement { id, .. }
            | Self::FocusElement { id }
            | Self::PointElement { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// Text this command would type, if any.
    pub fn typed_text(&self) -> Option<&str> {
        match self {
            Self::Type { text } | Self::TypeElement { text, .. } => Some(text),
            _ => None,
        }
    }
}

/// A validated command plus how it is shown to people, logs and the model.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCommand {
    pub command: Command,
    /// Canonical line in screenshot pixels, e.g. `click 640 80 left`.
    pub line: String,
    /// What the model wrote, when it differs from `line` (other coordinate
    /// space, aliases, decoration).
    pub source: Option<String>,
    /// Position among the lines of this reply, from 0.
    pub index: usize,
}

impl ParsedCommand {
    /// The line as the model wrote it (for feedback the model must recognise).
    pub fn as_written(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.line)
    }
}

/// A line that started like a command but is not valid.
#[derive(Clone, Debug, PartialEq)]
pub struct Rejected {
    pub raw: String,
    pub reason: String,
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Parsed {
    Command(ParsedCommand),
    Rejected(Rejected),
}
