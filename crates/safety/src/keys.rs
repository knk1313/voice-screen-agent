//! Key rules: keys and combos that skip the risk check, combos that always
//! ask, and the rules that judge a command together with what the agent is
//! holding (modifiers and the mouse button).

use vsa_types::{Assessment, Command, HeldState, HoldTarget, Key, Modifiers, ReleaseTarget};

use crate::rules::backend;

/// Keys that cannot activate, submit or delete anything, so a plain `press`
/// of them skips the risk check:
///
/// - arrows, `pageup`, `pagedown`, `home`, `end`: move the caret, the
///   selection or the scroll position. At most they change the value of a
///   focused list or slider, which another arrow undoes.
/// - `tab`: moves focus to the next control. It does not activate it; the
///   key that would (`space`, `return`) is checked.
/// - `escape`: by convention Cancel, the non-destructive choice of a dialog
///   (macOS binds Escape to Cancel, never to "Don't Save" or Delete). It can
///   close a sheet with typed input, but sends, deletes and buys nothing.
///
/// Never here: `space` (activates the focused button or checkbox, toggles
/// playback, opens Quick Look), `return` (activates the default button,
/// submits forms, sends messages), `delete`/`forwarddelete`, function keys.
pub(crate) const SAFE_KEYS: &[&str] = &[
    "up", "down", "left", "right", "tab", "escape", "pageup", "pagedown", "home", "end",
];

/// Navigation, view and clipboard combos that skip the risk check (matched
/// as exact key sets with [`Command::is_combo`]). Left out on purpose:
/// `cmd+a` (select all, after which one ordinary `type` replaces a whole
/// document), `cmd+r` (Run in Xcode and other IDEs, reload discards form
/// input) and `cmd+tab`/`cmd+shift+tab` (switch apps: they can bring the
/// terminal that runs the agent to the front).
const SAFE_COMBOS: &[&[&str]] = &[
    &["cmd", "l"],
    &["cmd", "t"],
    &["cmd", "f"],
    &["cmd", "c"],
    &["cmd", "z"],
    &["cmd", "space"],
    &["cmd", "shift", "t"],
    &["cmd", "["],
    &["cmd", "]"],
    &["cmd", "="],
    &["cmd", "+"],
    &["cmd", "-"],
    &["shift", "tab"],
    &["control", "tab"],
    &["control", "shift", "tab"],
];

/// Combos that delete files (Move to Trash, Empty Trash, delete immediately).
/// A press whose keys, with the held ones, contain all of these asks.
const CONFIRM_COMBOS: &[&[&str]] = &[
    &["cmd", "delete"],
    &["cmd", "shift", "delete"],
    &["cmd", "option", "delete"],
];

/// Keys that activate the focused control.
const ACTIVATING_KEYS: &[&str] = &["return", "space"];

/// Held modifiers that turn keys and typed text into shortcuts.
const CHORD: Modifiers = Modifiers::CMD
    .union(Modifiers::CONTROL)
    .union(Modifiers::OPTION);

fn is_subset(combo: &[&str], keys: &[Key]) -> bool {
    combo
        .iter()
        .all(|c| keys.iter().any(|k| k.base_name() == *c))
}

pub(crate) fn is_safe_combo(keys: &[Key]) -> bool {
    let press = Command::Press {
        keys: keys.to_vec(),
    };
    SAFE_COMBOS.iter().any(|c| press.is_combo(c))
}

fn join_names(keys: &[Key]) -> String {
    keys.iter().map(Key::name).collect::<Vec<_>>().join("+")
}

pub(crate) fn confirm_combo(keys: &[Key]) -> Option<Assessment> {
    CONFIRM_COMBOS.iter().any(|c| is_subset(c, keys)).then(|| {
        backend(Assessment::confirm(format!(
            "deletes: {}",
            join_names(keys)
        )))
    })
}

/// The key a typed character produces, plus `shift` for upper-case letters.
fn char_keys(c: char) -> Option<Vec<Key>> {
    let name = match c {
        ' ' => "space".to_owned(),
        '\n' | '\r' => "return".to_owned(),
        '\t' => "tab".to_owned(),
        c => c.to_lowercase().collect(),
    };
    let key = Key::canonical(&name)?;
    let mut keys = Vec::with_capacity(2);
    if c.is_uppercase() {
        keys.push(Key::canonical("shift")?);
    }
    keys.push(key);
    Some(keys)
}

/// Rules for a command together with what the agent holds:
///
/// - `press` and `type` while a chord modifier (cmd, control, option) is
///   held, or a `press` whose own keys add one to held keys, are the
///   combined shortcut: anything that is not a known-safe combo asks.
/// - Pointer presses (`click`, `double`, `drag`, `hold mouse`, `press #N`)
///   while a chord modifier is held are modified clicks: they ask.
/// - With a mouse button held, `move` and `scroll` drag and `release`
///   drops: they ask, since no rule or model saw where the drag ends.
pub(crate) fn held_check(cmd: &Command, held: &HeldState) -> Option<Assessment> {
    if let Some(a) = button_check(cmd, held) {
        return Some(a);
    }
    if held.keys.is_empty() {
        return None;
    }
    let held_chord = held.flags().intersects(CHORD);
    let combined = |extra: &[Key]| -> Vec<Key> {
        let mut keys = held.keys.clone();
        keys.extend(extra.iter().cloned());
        keys
    };
    match cmd {
        Command::Press { keys } => {
            let all = combined(keys);
            if let Some(a) = confirm_combo(&all) {
                return Some(a);
            }
            // Held and pressed keys together: `hold shift` + `press cmd+z`
            // is cmd+shift+z, which is not a safe combo.
            let chord = flags(&all).intersects(CHORD);
            // Modifiers alone fire no shortcut.
            if !chord || all.iter().all(Key::is_modifier) || is_safe_combo(&all) {
                return None;
            }
            Some(backend(Assessment::confirm(format!(
                "with held keys this is the shortcut {}",
                join_names(&all)
            ))))
        }
        Command::Type { text } | Command::TypeElement { text, .. } if held_chord => {
            for c in text.chars() {
                let safe = char_keys(c).is_some_and(|keys| is_safe_combo(&combined(&keys)));
                if !safe {
                    return Some(backend(Assessment::confirm(format!(
                        "typing with {} held sends shortcuts",
                        held.describe()
                    ))));
                }
            }
            None
        }
        Command::Click { .. }
        | Command::Double { .. }
        | Command::Drag { .. }
        | Command::Hold(HoldTarget::Mouse(_))
        | Command::PressElement { .. }
            if held_chord =>
        {
            let chord_keys: Vec<Key> = held
                .keys
                .iter()
                .filter(|k| k.modifier().is_some_and(|m| m.intersects(CHORD)))
                .cloned()
                .collect();
            Some(backend(Assessment::confirm(format!(
                "{} with {} held",
                pointer_verb(cmd),
                join_names(&chord_keys)
            ))))
        }
        _ => None,
    }
}

/// Commands that continue or end a drag while a mouse button is held.
fn button_check(cmd: &Command, held: &HeldState) -> Option<Assessment> {
    let button = held.button?;
    let reason = match cmd {
        Command::Move { at } => format!("drag in progress: drops at {} {}", at.x, at.y),
        Command::Scroll { at, .. } => {
            format!(
                "scroll with the {button} button held drags to {} {}",
                at.x, at.y
            )
        }
        Command::Release(ReleaseTarget::Mouse | ReleaseTarget::All) => {
            format!("release drops what the {button} button holds at the pointer")
        }
        _ => return None,
    };
    Some(backend(Assessment::confirm(reason)))
}

fn pointer_verb(cmd: &Command) -> &'static str {
    match cmd {
        Command::Double { .. } => "double click",
        Command::Drag { .. } => "drag",
        Command::Hold(_) => "mouse press",
        Command::PressElement { .. } => "element press",
        _ => "click",
    }
}

fn flags(keys: &[Key]) -> Modifiers {
    keys.iter()
        .filter_map(Key::modifier)
        .fold(Modifiers::empty(), |a, m| a | m)
}

pub(crate) fn has_activating_key(keys: &[Key]) -> bool {
    keys.iter()
        .any(|k| ACTIVATING_KEYS.contains(&k.base_name()))
}
