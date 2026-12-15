//! The parsed form of one command line.
//!
//! The grammar crate turns model text into these; everything downstream
//! (safety, executors, the planner loop) matches on [`Command`] and never
//! re-parses text. Coordinates are always screenshot pixels by the time a
//! command exists, whatever space the model wrote them in.

use std::collections::BTreeSet;
use std::fmt;

use crate::geometry::{Point, Rect};
use crate::key::{Key, MouseButton, SAFE_COMBOS, SAFE_KEYS};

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

    /// A `press` that cannot activate, submit or delete anything: every key
    /// is in [`SAFE_KEYS`], or the keys are exactly one of [`SAFE_COMBOS`].
    pub fn is_safe_press(&self) -> bool {
        let Self::Press { keys } = self else {
            return false;
        };
        let all_safe = !keys.is_empty() && keys.iter().all(|k| SAFE_KEYS.contains(&k.base_name()));
        all_safe || SAFE_COMBOS.iter().any(|c| self.is_combo(c))
    }

    /// Commands whose risk depends on what is on screen when they run:
    /// pointer presses (`click`, `double`, `drag`, `hold mouse`), element
    /// presses, and every `press` that is not a safe press (Return on a
    /// default button, `cmd+shift+d` in Mail, `delete` on a selection). Only
    /// a decider that sees a screenshot taken after the previous command of
    /// the same reply took effect can judge them; the gate sends them the
    /// image and the brain re-assesses them on a fresh frame once the reply
    /// has acted.
    pub fn judged_on_screen(&self) -> bool {
        match self {
            Self::Click { .. }
            | Self::Double { .. }
            | Self::Drag { .. }
            | Self::Hold(HoldTarget::Mouse(_))
            | Self::PressElement { .. } => true,
            Self::Press { .. } => !self.is_safe_press(),
            _ => false,
        }
    }

    /// True when this is a `press` of exactly the keys `names`, in any order,
    /// compared by [`Key::base_name`] (`rightcmd` counts as `cmd`).
    /// `press cmd+shift+tab` is the combo `["cmd", "shift", "tab"]`, not
    /// `["cmd", "tab"]`.
    pub fn is_combo(&self, names: &[&str]) -> bool {
        let Self::Press { keys } = self else {
            return false;
        };
        let pressed: BTreeSet<&str> = keys.iter().map(Key::base_name).collect();
        let wanted: BTreeSet<&str> = names.iter().copied().collect();
        !pressed.is_empty() && pressed == wanted
    }
}

/// Double-quoted text with `\\`, `\"`, `\n`, `\r` and `\t` escaped, so it
/// stays on one line and reads back through the grammar's parser unchanged.
pub fn quote(text: &str) -> String {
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

/// The canonical one-line form, in screenshot pixels. The grammar parses it
/// back to an equal command; `ParsedCommand.line` is always this.
impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Move { at } => write!(f, "move {} {}", at.x, at.y),
            Self::Click { at, button, count } => {
                write!(f, "click {} {} {}", at.x, at.y, button.name())?;
                if *count > 1 {
                    write!(f, " x{count}")?;
                }
                Ok(())
            }
            Self::Double { at } => write!(f, "double {} {}", at.x, at.y),
            Self::Drag { from, to } => {
                write!(f, "drag {} {} {} {}", from.x, from.y, to.x, to.y)
            }
            Self::Scroll { at, dx, dy } => write!(f, "scroll {} {} {dx} {dy}", at.x, at.y),
            Self::Type { text } => write!(f, "type {}", quote(text)),
            Self::Press { keys } => {
                let names: Vec<&str> = keys.iter().map(Key::name).collect();
                write!(f, "press {}", names.join("+"))
            }
            Self::Hold(HoldTarget::Key(k)) => write!(f, "hold {k}"),
            Self::Hold(HoldTarget::Mouse(b)) => write!(f, "hold mouse {b}"),
            Self::Release(ReleaseTarget::Key(k)) => write!(f, "release {k}"),
            Self::Release(ReleaseTarget::Mouse) => f.write_str("release mouse"),
            Self::Release(ReleaseTarget::All) => f.write_str("release all"),
            Self::Wait { ms } => write!(f, "wait {ms}"),
            Self::Open { name } => write!(f, "open {}", quote(name)),
            Self::PressElement { id } => write!(f, "press #{id}"),
            Self::TypeElement { id, text } => write!(f, "type #{id} {}", quote(text)),
            Self::FocusElement { id } => write!(f, "focus #{id}"),
            Self::Inspect { rect } => {
                write!(f, "inspect {} {} {} {}", rect.x, rect.y, rect.w, rect.h)
            }
            Self::Say { text } => write!(f, "say {}", quote(text)),
            Self::Note { text } => write!(f, "note {}", quote(text)),
            Self::Task(TaskOp::Add { text }) => write!(f, "task add {}", quote(text)),
            Self::Task(TaskOp::Activate { id }) => write!(f, "task activate {id}"),
            Self::Task(TaskOp::Done { id }) => write!(f, "task done {id}"),
            Self::Done { summary } => write!(f, "done {}", quote(summary)),
            Self::PointAt { at, label } => {
                write!(f, "point {} {}", at.x, at.y)?;
                write_label(f, label)
            }
            Self::PointElement { id, label } => {
                write!(f, "point #{id}")?;
                write_label(f, label)
            }
            Self::Circle { center, radius } => {
                write!(f, "circle {} {} {radius}", center.x, center.y)
            }
            Self::Arrow { from, to } => {
                write!(f, "arrow {} {} {} {}", from.x, from.y, to.x, to.y)
            }
            Self::Highlight { rect } => {
                write!(f, "highlight {} {} {} {}", rect.x, rect.y, rect.w, rect.h)
            }
            Self::Clear => f.write_str("clear"),
        }
    }
}

/// ` "label"` when there is a non-empty label.
fn write_label(f: &mut fmt::Formatter<'_>, label: &Option<String>) -> fmt::Result {
    match label {
        Some(l) if !l.is_empty() => write!(f, " {}", quote(l)),
        _ => Ok(()),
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
    /// A command produced by code rather than read from model text: `line`
    /// is the canonical form and there is no `source`.
    pub fn canonical(command: Command, index: usize) -> Self {
        Self {
            line: command.to_string(),
            command,
            source: None,
            index,
        }
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        Key::canonical(name).unwrap()
    }

    fn keys(names: &[&str]) -> Vec<Key> {
        names.iter().map(|n| key(n)).collect()
    }

    fn press(names: &[&str]) -> Command {
        Command::Press { keys: keys(names) }
    }

    #[test]
    fn safe_presses_are_safe_keys_or_exact_safe_combos() {
        for names in [
            &["up"][..],
            &["tab"],
            &["escape"],
            &["up", "down"],
            &["cmd", "l"],
            &["shift", "cmd", "t"],
            &["rightcmd", "c"],
        ] {
            assert!(press(names).is_safe_press(), "{names:?}");
        }
        for names in [
            &["return"][..],
            &["space"],
            &["delete"],
            &["c"],
            &["cmd", "v"],
            &["cmd", "a"],
            &["cmd", "shift", "d"],
            &["control", "m"],
            &["cmd", "tab"],
        ] {
            assert!(!press(names).is_safe_press(), "{names:?}");
        }
        assert!(!Command::Type { text: "x".into() }.is_safe_press());
    }

    #[test]
    fn commands_judged_on_screen() {
        let p = Point::new(1, 2);
        for c in [
            Command::Click {
                at: p,
                button: MouseButton::Left,
                count: 1,
            },
            Command::Double { at: p },
            Command::Drag { from: p, to: p },
            Command::Hold(HoldTarget::Mouse(MouseButton::Left)),
            Command::PressElement { id: 2 },
            press(&["return"]),
            press(&["space"]),
            press(&["cmd", "shift", "d"]),
            press(&["delete"]),
            press(&["option", "delete"]),
            press(&["cmd", "v"]),
            press(&["c"]),
        ] {
            assert!(c.judged_on_screen(), "{c:?}");
        }
        for c in [
            Command::Type { text: "x".into() },
            Command::TypeElement {
                id: 1,
                text: "x".into(),
            },
            Command::Open {
                name: "Mail".into(),
            },
            Command::Move { at: p },
            Command::Scroll {
                at: p,
                dx: 0,
                dy: 5,
            },
            press(&["tab"]),
            press(&["cmd", "c"]),
            Command::Wait { ms: 5 },
        ] {
            assert!(!c.judged_on_screen(), "{c:?}");
        }
    }

    #[test]
    fn display_is_the_canonical_line_for_every_variant() {
        let p = Point::new(10, 20);
        let q = Point::new(30, 40);
        let r = Rect::new(1, 2, 3, 4);
        let cases: Vec<(Command, &str)> = vec![
            (Command::Move { at: p }, "move 10 20"),
            (
                Command::Click {
                    at: p,
                    button: MouseButton::Left,
                    count: 1,
                },
                "click 10 20 left",
            ),
            (
                Command::Click {
                    at: p,
                    button: MouseButton::Right,
                    count: 3,
                },
                "click 10 20 right x3",
            ),
            (Command::Double { at: p }, "double 10 20"),
            (Command::Drag { from: p, to: q }, "drag 10 20 30 40"),
            (
                Command::Scroll {
                    at: p,
                    dx: -5,
                    dy: 120,
                },
                "scroll 10 20 -5 120",
            ),
            (
                Command::Type {
                    text: "hi \"you\"".into(),
                },
                r#"type "hi \"you\"""#,
            ),
            (
                Command::Press {
                    keys: keys(&["cmd", "shift", "t"]),
                },
                "press cmd+shift+t",
            ),
            (Command::Hold(HoldTarget::Key(key("cmd"))), "hold cmd"),
            (
                Command::Hold(HoldTarget::Mouse(MouseButton::Middle)),
                "hold mouse middle",
            ),
            (
                Command::Release(ReleaseTarget::Key(key("shift"))),
                "release shift",
            ),
            (Command::Release(ReleaseTarget::Mouse), "release mouse"),
            (Command::Release(ReleaseTarget::All), "release all"),
            (Command::Wait { ms: 500 }, "wait 500"),
            (
                Command::Open {
                    name: "Notes".into(),
                },
                r#"open "Notes""#,
            ),
            (Command::PressElement { id: 3 }, "press #3"),
            (
                Command::TypeElement {
                    id: 4,
                    text: "a\nb".into(),
                },
                r#"type #4 "a\nb""#,
            ),
            (Command::FocusElement { id: 5 }, "focus #5"),
            (Command::Inspect { rect: r }, "inspect 1 2 3 4"),
            (Command::Say { text: "ok".into() }, r#"say "ok""#),
            (Command::Note { text: "n".into() }, r#"note "n""#),
            (
                Command::Task(TaskOp::Add { text: "t".into() }),
                r#"task add "t""#,
            ),
            (Command::Task(TaskOp::Activate { id: 2 }), "task activate 2"),
            (Command::Task(TaskOp::Done { id: 7 }), "task done 7"),
            (
                Command::Done {
                    summary: "all set".into(),
                },
                r#"done "all set""#,
            ),
            (Command::PointAt { at: p, label: None }, "point 10 20"),
            (
                Command::PointAt {
                    at: p,
                    label: Some(String::new()),
                },
                "point 10 20",
            ),
            (
                Command::PointAt {
                    at: p,
                    label: Some("here".into()),
                },
                r#"point 10 20 "here""#,
            ),
            (Command::PointElement { id: 9, label: None }, "point #9"),
            (
                Command::PointElement {
                    id: 9,
                    label: Some("Send".into()),
                },
                r#"point #9 "Send""#,
            ),
            (
                Command::Circle {
                    center: p,
                    radius: 15,
                },
                "circle 10 20 15",
            ),
            (Command::Arrow { from: p, to: q }, "arrow 10 20 30 40"),
            (Command::Highlight { rect: r }, "highlight 1 2 3 4"),
            (Command::Clear, "clear"),
        ];
        for (cmd, want) in cases {
            assert_eq!(cmd.to_string(), want, "{cmd:?}");
        }
    }

    #[test]
    fn quote_escapes_what_would_break_the_line() {
        assert_eq!(quote(""), r#""""#);
        assert_eq!(quote("plain"), r#""plain""#);
        assert_eq!(quote(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote(r"a\b"), r#""a\\b""#);
        assert_eq!(quote("1\n2\r3\t4"), r#""1\n2\r3\t4""#);
        assert_eq!(quote("日本 ✓"), "\"日本 ✓\"");
    }

    #[test]
    fn canonical_builds_the_line_without_a_source() {
        let cmd = Command::Wait { ms: 20 };
        let pc = ParsedCommand::canonical(cmd.clone(), 4);
        assert_eq!(pc.command, cmd);
        assert_eq!(pc.line, "wait 20");
        assert_eq!(pc.source, None);
        assert_eq!(pc.index, 4);
        assert_eq!(pc.as_written(), "wait 20");
    }

    #[test]
    fn is_combo_matches_the_exact_key_set() {
        let press = |names: &[&str]| Command::Press { keys: keys(names) };
        assert!(press(&["cmd", "space"]).is_combo(&["cmd", "space"]));
        assert!(press(&["space", "cmd"]).is_combo(&["cmd", "space"]));
        assert!(press(&["rightcmd", "tab"]).is_combo(&["cmd", "tab"]));
        assert!(!press(&["cmd", "shift", "tab"]).is_combo(&["cmd", "tab"]));
        assert!(!press(&["cmd"]).is_combo(&["cmd", "tab"]));
        assert!(!press(&[]).is_combo(&[]));
        assert!(!Command::Hold(HoldTarget::Key(key("cmd"))).is_combo(&["cmd"]));
    }
}
