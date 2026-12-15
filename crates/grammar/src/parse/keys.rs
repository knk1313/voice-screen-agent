//! Keyboard lines: press, hold and release.

use vsa_types::{Command, HoldTarget, Key, MouseButton, ReleaseTarget};

use super::*;
use crate::keys::{normalize_key, parse_combo};

pub(super) fn press_line(capital: bool, rest: &str) -> Out {
    const USAGE: &str = "press takes one key or a combo like cmd+shift+t; \
                         write one press line per key press";
    if rest.is_empty() {
        return reject_or_prose(capital, "press needs KEY[+KEY]");
    }
    let combo = if rest.contains('+') {
        parse_combo(rest)
    } else {
        spaced_combo(rest)
    };
    match combo {
        Some(keys) => Out::Command(Command::Press { keys }),
        None if rest.split_whitespace().count() > 1 && !rest.contains('+') => {
            reject_or_prose(capital, format!("{USAGE} (got {rest:?})"))
        }
        None => reject_or_prose(capital, format!("unknown key in {rest:?}")),
    }
}

/// `return` or `cmd q`: one key, or modifiers followed by one key. Anything
/// else (`return to send`) is not a key press.
fn spaced_combo(rest: &str) -> Option<Vec<Key>> {
    let keys: Option<Vec<Key>> = rest.split_whitespace().map(normalize_key).collect();
    let keys = keys?;
    let (_, mods) = keys.split_last()?;
    if !mods.iter().all(Key::is_modifier) {
        return None;
    }
    parse_combo(&keys.iter().map(Key::name).collect::<Vec<_>>().join("+"))
}

fn mouse_button(name: &str) -> Option<MouseButton> {
    match name.to_ascii_lowercase().as_str() {
        "left" => Some(MouseButton::Left),
        "right" => Some(MouseButton::Right),
        "middle" => Some(MouseButton::Middle),
        _ => None,
    }
}

pub(super) fn hold_line(verb: &str, capital: bool, rest: &str) -> Out {
    let toks: Vec<&str> = rest.split_whitespace().collect();
    let Some(first) = toks.first() else {
        return reject_or_prose(capital, format!("{verb} needs KEY"));
    };
    let holding = verb == "hold";
    if first.eq_ignore_ascii_case("mouse") {
        let button = match toks.get(1) {
            None => MouseButton::Left,
            Some(name) => match mouse_button(name) {
                Some(b) => b,
                None => return reject(format!("unknown mouse button {name:?}")),
            },
        };
        if toks.len() > 2 {
            return reject(format!("{verb} mouse takes at most a button name"));
        }
        return Out::Command(if holding {
            Command::Hold(HoldTarget::Mouse(button))
        } else {
            Command::Release(ReleaseTarget::Mouse)
        });
    }
    if !holding && first.eq_ignore_ascii_case("all") && toks.len() == 1 {
        return Out::Command(Command::Release(ReleaseTarget::All));
    }
    let Some(key) = normalize_key(first) else {
        return reject_or_prose(capital, format!("unknown key {first:?}"));
    };
    if capital && toks.len() > 1 {
        return Out::Prose;
    }
    if toks.len() > 1 {
        return reject(format!("{verb} takes one key: {verb} cmd"));
    }
    if !key.is_modifier() {
        return reject(format!(
            "{verb} works only with modifier keys (cmd, shift, option, control, fn) and mouse; \
             to press {first:?} use press {first}"
        ));
    }
    Out::Command(if holding {
        Command::Hold(HoldTarget::Key(key))
    } else {
        Command::Release(ReleaseTarget::Key(key))
    })
}
