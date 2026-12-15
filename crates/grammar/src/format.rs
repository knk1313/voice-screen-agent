//! The canonical line for a command.

use vsa_types::{Command, HoldTarget, ReleaseTarget, TaskOp};

use crate::clean::quote;

/// The canonical one-line form of `cmd`, in screenshot pixels. Parsing it
/// again with [`crate::parse_line`] gives back an equal command.
pub fn format_command(cmd: &Command) -> String {
    match cmd {
        Command::Move { at } => format!("move {} {}", at.x, at.y),
        Command::Click { at, button, count } => {
            let times = if *count > 1 {
                format!(" x{count}")
            } else {
                String::new()
            };
            format!("click {} {} {}{times}", at.x, at.y, button.name())
        }
        Command::Double { at } => format!("double {} {}", at.x, at.y),
        Command::Drag { from, to } => format!("drag {} {} {} {}", from.x, from.y, to.x, to.y),
        Command::Scroll { at, dx, dy } => format!("scroll {} {} {dx} {dy}", at.x, at.y),
        Command::Type { text } => format!("type {}", quote(text)),
        Command::Press { keys } => {
            let names: Vec<&str> = keys.iter().map(|k| k.name()).collect();
            format!("press {}", names.join("+"))
        }
        Command::Hold(HoldTarget::Key(k)) => format!("hold {k}"),
        Command::Hold(HoldTarget::Mouse(b)) => format!("hold mouse {b}"),
        Command::Release(ReleaseTarget::Key(k)) => format!("release {k}"),
        Command::Release(ReleaseTarget::Mouse) => "release mouse".to_owned(),
        Command::Release(ReleaseTarget::All) => "release all".to_owned(),
        Command::Wait { ms } => format!("wait {ms}"),
        Command::Open { name } => format!("open {}", quote(name)),
        Command::PressElement { id } => format!("press #{id}"),
        Command::TypeElement { id, text } => format!("type #{id} {}", quote(text)),
        Command::FocusElement { id } => format!("focus #{id}"),
        Command::Inspect { rect } => {
            format!("inspect {} {} {} {}", rect.x, rect.y, rect.w, rect.h)
        }
        Command::Say { text } => format!("say {}", quote(text)),
        Command::Note { text } => format!("note {}", quote(text)),
        Command::Task(TaskOp::Add { text }) => format!("task add {}", quote(text)),
        Command::Task(TaskOp::Activate { id }) => format!("task activate {id}"),
        Command::Task(TaskOp::Done { id }) => format!("task done {id}"),
        Command::Done { summary } => format!("done {}", quote(summary)),
        Command::PointAt { at, label } => {
            format!("point {} {}{}", at.x, at.y, label_suffix(label))
        }
        Command::PointElement { id, label } => format!("point #{id}{}", label_suffix(label)),
        Command::Circle { center, radius } => {
            format!("circle {} {} {radius}", center.x, center.y)
        }
        Command::Arrow { from, to } => format!("arrow {} {} {} {}", from.x, from.y, to.x, to.y),
        Command::Highlight { rect } => {
            format!("highlight {} {} {} {}", rect.x, rect.y, rect.w, rect.h)
        }
        Command::Clear => "clear".to_owned(),
    }
}

fn label_suffix(label: &Option<String>) -> String {
    match label {
        Some(l) if !l.is_empty() => format!(" {}", quote(l)),
        _ => String::new(),
    }
}
