//! One line -> one validated command, a rejection, or nothing (prose).

use std::sync::Arc;

use vsa_types::{
    Command, CoordinateSpace, ElementTable, HoldTarget, Key, MouseButton, Parsed, ParsedCommand,
    Point, Rect, Rejected, ReleaseTarget, TaskOp,
};

use crate::clean::{Str, clean_line, read_string, split_verb};
use crate::format::format_command;
use crate::keys::{normalize_key, parse_combo};

pub use vsa_types::limits::{MAX_LABEL_CHARS, MAX_TYPE_CHARS};
/// Longest name in `open` (characters).
pub const MAX_OPEN_CHARS: usize = 60;
/// Highest element id a line may name.
pub const MAX_ELEMENT_ID: u32 = 9999;
/// Longest `wait`, in milliseconds.
pub const MAX_WAIT_MS: u32 = 10_000;

/// Largest `scroll` DX or DY (absolute), in screenshot pixels: a few screens.
pub const MAX_SCROLL_PX: i32 = 10_000;
/// Largest coordinate or size when no frame size is known.
const MAX_UNBOUNDED_PX: i32 = 100_000;

/// The grid size of [`CoordinateSpace::Norm1000`]: numbers run 0..=1000.
const GRID: i32 = 1000;

/// What a parser needs to know about the frame the model was looking at.
#[derive(Clone, Debug, Default)]
pub struct ParserConfig {
    /// Frame size in pixels; `None` means no upper bound check.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// How the model writes X and Y. `Norm1000` needs both sizes.
    pub space: CoordinateSpace,
    /// The element table shown to the model this turn. Without it, element
    /// lines (`press #3`) are rejected so the model falls back to pixels.
    pub elements: Option<Arc<ElementTable>>,
}

impl ParserConfig {
    /// Pixel coordinates on a frame of this size.
    pub fn pixels(width: u32, height: u32) -> Self {
        Self {
            width: Some(width),
            height: Some(height),
            ..Self::default()
        }
    }

    /// 0-1000 grid coordinates, converted to a frame of this size.
    pub fn norm1000(width: u32, height: u32) -> Self {
        Self {
            space: CoordinateSpace::Norm1000,
            ..Self::pixels(width, height)
        }
    }

    pub fn with_elements(mut self, table: Arc<ElementTable>) -> Self {
        self.elements = Some(table);
        self
    }

    /// The frame size when both sides are known and positive.
    pub(crate) fn frame_size(&self) -> Option<(i32, i32)> {
        let w = i32::try_from(self.width?).ok().filter(|v| *v > 0)?;
        let h = i32::try_from(self.height?).ok().filter(|v| *v > 0)?;
        Some((w, h))
    }
}

pub(crate) const VERBS: &[&str] = &[
    "move",
    "click",
    "double",
    "drag",
    "scroll",
    "type",
    "press",
    "hold",
    "release",
    "wait",
    "inspect",
    "say",
    "done",
    "task",
    "note",
    "point",
    "focus",
    "open",
    "ink",
    "circle",
    "arrow",
    "highlight",
    "clear",
];

const VERB_ALIASES: &[(&str, &str)] = &[
    ("doubleclick", "double"),
    ("double_click", "double"),
    ("dblclick", "double"),
    ("rightclick", "click"),
    ("right_click", "click"),
    ("mouse_move", "move"),
    ("hover", "move"),
    ("key", "press"),
    ("hotkey", "press"),
    ("keypress", "press"),
    ("sleep", "wait"),
    ("finish", "done"),
    ("write", "type"),
];

const INK_VERBS: &[&str] = &["circle", "arrow", "highlight", "clear"];

fn canonical_verb(lower: &str) -> Option<&'static str> {
    let name = VERB_ALIASES
        .iter()
        .find(|(alias, _)| *alias == lower)
        .map_or(lower, |(_, verb)| *verb);
    VERBS.iter().find(|v| **v == name).copied()
}

/// What one line turned into before it is wrapped as [`Parsed`].
enum Out {
    Prose,
    Command(Command),
    Reject(String),
}

fn reject(reason: impl Into<String>) -> Out {
    Out::Reject(reason.into())
}

/// A rejection, or prose when the line is a capitalised sentence.
fn reject_or_prose(capital: bool, reason: impl Into<String>) -> Out {
    if capital { Out::Prose } else { reject(reason) }
}

struct Ctx<'a> {
    /// Exclusive upper bounds for points; `None` only checks `>= 0`.
    bounds: Option<(i32, i32)>,
    /// Largest width and height of an inspect/highlight rect, and largest
    /// circle radius: the frame (or the grid) itself.
    extent: (i32, i32),
    elements: Option<&'a ElementTable>,
}

impl Ctx<'_> {
    fn in_bounds(&self, p: Point) -> bool {
        match self.bounds {
            Some((w, h)) => (0..w).contains(&p.x) && (0..h).contains(&p.y),
            None => (0..=MAX_UNBOUNDED_PX).contains(&p.x) && (0..=MAX_UNBOUNDED_PX).contains(&p.y),
        }
    }

    fn size_ok(&self, w: i32, h: i32) -> bool {
        w <= self.extent.0 && h <= self.extent.1
    }
}

/// Parse one line. `None` means blank or prose (not addressed to us).
///
/// A line that starts like a command but is wrong comes back as
/// [`Parsed::Rejected`] with a reason written for the model. In
/// `Norm1000` the numbers are validated on the 0..=1000 grid and converted
/// to frame pixels; `source` keeps what the model wrote.
pub fn parse_line(line: &str, index: usize, cfg: &ParserConfig) -> Option<Parsed> {
    let cleaned = clean_line(line);
    if cleaned.is_empty() || cleaned.starts_with('#') || cleaned.starts_with("//") {
        return None;
    }
    let (word, rest) = split_verb(&cleaned)?;
    let lower = word.to_ascii_lowercase();
    let verb = canonical_verb(&lower)?;
    let capital = word.chars().next().is_some_and(char::is_uppercase);

    let grid = cfg.space == CoordinateSpace::Norm1000;
    let cx = Ctx {
        bounds: if grid {
            Some((GRID + 1, GRID + 1))
        } else {
            cfg.frame_size()
        },
        extent: if grid {
            (GRID, GRID)
        } else {
            cfg.frame_size()
                .unwrap_or((MAX_UNBOUNDED_PX, MAX_UNBOUNDED_PX))
        },
        elements: cfg.elements.as_deref(),
    };

    let out = match dispatch(verb, &lower, capital, rest, &cx) {
        Out::Command(cmd) if grid => match rescale(cmd, cfg.frame_size()) {
            Ok(cmd) => Out::Command(cmd),
            Err(reason) => Out::Reject(reason),
        },
        other => other,
    };
    match out {
        Out::Prose => None,
        Out::Reject(reason) => Some(Parsed::Rejected(Rejected {
            raw: cleaned,
            reason,
            index,
        })),
        Out::Command(command) => {
            let line = format_command(&command);
            let source = (cleaned != line).then_some(cleaned);
            Some(Parsed::Command(ParsedCommand {
                command,
                line,
                source,
                index,
            }))
        }
    }
}

fn dispatch(verb: &str, written: &str, capital: bool, rest: &str, cx: &Ctx) -> Out {
    let (verb, rest, capital) = if verb == "ink" {
        match split_verb(rest) {
            Some((sub, sub_rest)) if INK_VERBS.contains(&sub.to_ascii_lowercase().as_str()) => {
                (ink_verb(sub), sub_rest, capital)
            }
            _ => {
                return reject_or_prose(capital, "ink needs circle, arrow, highlight or clear");
            }
        }
    } else {
        (verb, rest, capital)
    };

    let element_form = rest.starts_with('#')
        && (verb != "type" || rest.chars().nth(1).is_some_and(|c| c.is_ascii_digit()));
    match verb {
        "focus" => element_line(verb, written, capital, rest, cx),
        "press" | "click" | "type" | "point" if element_form => {
            element_line(verb, written, capital, rest, cx)
        }
        "point" => point_line(capital, rest, cx),
        "circle" | "arrow" | "highlight" | "clear" => ink_line(verb, rest, cx),
        "type" | "say" | "note" | "done" | "open" => string_line(verb, capital, rest),
        "move" | "double" => move_line(verb, rest, cx),
        "click" => click_line(written, rest, cx),
        "drag" => drag_line(capital, rest, cx),
        "scroll" => scroll_line(capital, rest, cx),
        "inspect" => inspect_line(capital, rest, cx),
        "press" => press_line(capital, rest),
        "hold" | "release" => hold_line(verb, capital, rest),
        "wait" => wait_line(capital, rest),
        "task" => task_line(capital, rest),
        _ => Out::Prose,
    }
}

fn ink_verb(sub: &str) -> &'static str {
    INK_VERBS
        .iter()
        .find(|v| v.eq_ignore_ascii_case(sub))
        .copied()
        .unwrap_or("clear")
}

// ---------------------------------------------------------------- numbers

/// Read `-?digits(.digits)?` at the start of `s`.
fn take_num(s: &str) -> Option<(f64, &str)> {
    let body = s.strip_prefix('-').unwrap_or(s);
    let int_len = body
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(body.len());
    if int_len == 0 {
        return None;
    }
    let mut end = int_len;
    if let Some(frac) = body.get(int_len..).and_then(|r| r.strip_prefix('.')) {
        let frac_len = frac
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(frac.len());
        if frac_len > 0 {
            end = int_len + 1 + frac_len;
        }
    }
    let sign_len = s.len() - body.len();
    let (num, rest) = s.split_at_checked(sign_len + end)?;
    Some((num.parse().ok()?, rest))
}

fn to_i32(v: f64) -> Option<i32> {
    let r = v.round();
    (r >= f64::from(i32::MIN) && r <= f64::from(i32::MAX)).then_some(r as i32)
}

/// A whole token that is a number.
fn token_int(t: &str) -> Option<i32> {
    match take_num(t) {
        Some((v, "")) => to_i32(v),
        _ => None,
    }
}

fn take_int(s: &str) -> Option<(i32, &str)> {
    let (v, rest) = take_num(s)?;
    Some((to_i32(v)?, rest))
}

fn starts_numeric(s: &str) -> bool {
    take_num(s).is_some()
}

/// Tokens split on whitespace, commas and brackets.
fn tokens(rest: &str) -> Vec<&str> {
    rest.split(|c: char| c.is_whitespace() || ",()[]".contains(c))
        .filter(|t| !t.is_empty())
        .collect()
}

/// The first `N` tokens as integers.
fn ints<const N: usize>(toks: &[&str]) -> Option<[i32; N]> {
    if toks.len() < N {
        return None;
    }
    let mut out = [0; N];
    for (slot, t) in out.iter_mut().zip(toks) {
        *slot = token_int(t)?;
    }
    Some(out)
}

fn first_is_numeric(toks: &[&str]) -> bool {
    toks.first().is_some_and(|t| starts_numeric(t))
}

fn outside(what: &str, p: Point) -> Out {
    reject(format!("{what} {},{} outside screenshot", p.x, p.y))
}

// ---------------------------------------------------------------- pointer

fn move_line(verb: &str, rest: &str, cx: &Ctx) -> Out {
    let toks = tokens(rest);
    if !first_is_numeric(&toks) {
        return Out::Prose;
    }
    let (Some([x, y]), 2) = (ints::<2>(&toks), toks.len()) else {
        return reject(format!("{verb} needs X Y"));
    };
    let at = Point::new(x, y);
    if !cx.in_bounds(at) {
        return outside("point", at);
    }
    Out::Command(if verb == "move" {
        Command::Move { at }
    } else {
        Command::Double { at }
    })
}

fn click_line(written: &str, rest: &str, cx: &Ctx) -> Out {
    let toks = tokens(rest);
    if !first_is_numeric(&toks) {
        return Out::Prose;
    }
    let Some([x, y]) = ints::<2>(&toks) else {
        return reject("click needs X Y");
    };
    let at = Point::new(x, y);
    if !cx.in_bounds(at) {
        return outside("point", at);
    }
    let mut button = if matches!(written, "rightclick" | "right_click") {
        MouseButton::Right
    } else {
        MouseButton::Left
    };
    let mut count = 1;
    for t in toks.iter().skip(2) {
        let lower = t.to_ascii_lowercase();
        match lower.as_str() {
            "left" => button = MouseButton::Left,
            "right" => button = MouseButton::Right,
            "middle" => button = MouseButton::Middle,
            _ => match lower.strip_prefix('x').and_then(|n| n.parse::<u32>().ok()) {
                Some(n @ 1..=3) => count = n as u8,
                Some(_) => return reject("click count must be 1-3"),
                None => return reject(format!("unknown click option {t:?}")),
            },
        }
    }
    Out::Command(Command::Click { at, button, count })
}

fn drag_line(capital: bool, rest: &str, cx: &Ctx) -> Out {
    let toks = tokens(rest);
    if !first_is_numeric(&toks) && capital {
        return Out::Prose;
    }
    let (Some([x1, y1, x2, y2]), 4) = (ints::<4>(&toks), toks.len()) else {
        return reject("drag needs X1 Y1 X2 Y2");
    };
    let (from, to) = (Point::new(x1, y1), Point::new(x2, y2));
    if !(cx.in_bounds(from) && cx.in_bounds(to)) {
        return reject("drag point outside screenshot");
    }
    Out::Command(Command::Drag { from, to })
}

fn scroll_line(capital: bool, rest: &str, cx: &Ctx) -> Out {
    let toks = tokens(rest);
    if !first_is_numeric(&toks) && capital {
        return Out::Prose;
    }
    let (Some([x, y, dx, dy]), 4) = (ints::<4>(&toks), toks.len()) else {
        return reject("scroll needs X Y DX DY");
    };
    let at = Point::new(x, y);
    if !cx.in_bounds(at) {
        return reject("scroll point outside screenshot");
    }
    if dx.unsigned_abs() > MAX_SCROLL_PX as u32 || dy.unsigned_abs() > MAX_SCROLL_PX as u32 {
        return reject(format!("scroll amounts must be within {MAX_SCROLL_PX}"));
    }
    Out::Command(Command::Scroll { at, dx, dy })
}

fn inspect_line(capital: bool, rest: &str, cx: &Ctx) -> Out {
    let toks = tokens(rest);
    if !first_is_numeric(&toks) && capital {
        return Out::Prose;
    }
    let (Some([x, y, w, h]), 4) = (ints::<4>(&toks), toks.len()) else {
        return reject("inspect needs X Y W H");
    };
    if w <= 0 || h <= 0 {
        return reject("inspect needs positive W H");
    }
    if !cx.size_ok(w, h) {
        return reject("inspect W H larger than the screenshot");
    }
    let origin = Point::new(x, y);
    if !cx.in_bounds(origin) {
        return reject(format!("inspect corner {x},{y} outside screenshot"));
    }
    Out::Command(Command::Inspect {
        rect: Rect::new(x, y, w, h),
    })
}

fn wait_line(capital: bool, rest: &str) -> Out {
    const USAGE: &str = "wait needs MS";
    let mut words = rest.split_whitespace();
    let Some(first) = words.next() else {
        return reject_or_prose(capital, USAGE);
    };
    let Some((value, glued)) = take_num(first) else {
        return reject_or_prose(capital, USAGE);
    };
    // The unit is glued to the number (`2s`) or the next word (`2 s`).
    let (unit, extra) = if glued.is_empty() {
        (words.next().unwrap_or(""), words.next())
    } else {
        (glued, words.next())
    };
    if extra.is_some() {
        return reject_or_prose(capital, USAGE);
    }
    let ms = match unit.to_ascii_lowercase().as_str() {
        "" | "ms" => value,
        "s" | "sec" | "secs" | "second" | "seconds" => value * 1000.0,
        _ => return reject_or_prose(capital, USAGE),
    };
    match to_i32(ms) {
        Some(v) if (0..=MAX_WAIT_MS as i32).contains(&v) => {
            Out::Command(Command::Wait { ms: v as u32 })
        }
        _ => reject(format!("wait must be 0-{MAX_WAIT_MS} ms")),
    }
}

// --------------------------------------------------------------- keyboard

fn press_line(capital: bool, rest: &str) -> Out {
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

fn hold_line(verb: &str, capital: bool, rest: &str) -> Out {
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

// ---------------------------------------------------------------- strings

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

/// Control characters (and Unicode line separators) that act as keys when
/// typed: everything except `\n`, `\r` and `\t`, which the gate knows about.
fn has_bad_control(s: &str) -> bool {
    s.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || matches!(c, '\u{2028}' | '\u{2029}')
    })
}

fn string_line(verb: &str, capital: bool, rest: &str) -> Out {
    let rest = match rest.strip_prefix(':') {
        Some(r) => r.trim(),
        None => rest,
    };
    let text = match read_string(rest) {
        Str::Quoted(t) => t,
        Str::Bare(_) | Str::Unterminated if capital => return Out::Prose,
        Str::Unterminated => return reject("unterminated quoted string"),
        // Text that is not in quotes is taken as written only where it
        // cannot do harm: a reader would not call `type the address into
        // the bar` or `done with step 1` a command.
        Str::Bare(t) if matches!(verb, "say" | "note") || (verb == "done" && t.is_empty()) => t,
        Str::Bare(t) if verb == "type" && t.is_empty() => return reject("type needs text"),
        Str::Bare(_) => {
            return reject(format!(
                "{verb} needs its text in double quotes: {verb} \"text\" \
                 (with nothing after the closing quote)"
            ));
        }
    };
    match verb {
        "type" => {
            if text.is_empty() {
                return reject("type needs text");
            }
            if has_bad_control(&text) {
                return reject("type text has a control character; send Return or Tab with press");
            }
            if text.chars().count() > MAX_TYPE_CHARS {
                return reject(format!("type text longer than {MAX_TYPE_CHARS} chars"));
            }
            Out::Command(Command::Type { text })
        }
        "open" => {
            if text.trim().is_empty() || text.chars().count() > MAX_OPEN_CHARS || has_control(&text)
            {
                return reject(format!(
                    "open needs an app or folder name (1-{MAX_OPEN_CHARS} printable chars)"
                ));
            }
            Out::Command(Command::Open { name: text })
        }
        "say" => Out::Command(Command::Say { text }),
        "note" => Out::Command(Command::Note { text }),
        _ => Out::Command(Command::Done { summary: text }),
    }
}

fn task_line(capital: bool, rest: &str) -> Out {
    let (sub, tail) = match rest.split_once(char::is_whitespace) {
        Some((s, t)) => (s, t.trim()),
        None => (rest, ""),
    };
    match sub.to_ascii_lowercase().as_str() {
        "add" => match read_string(tail) {
            Str::Unterminated => reject("unterminated quoted string"),
            Str::Quoted(t) | Str::Bare(t) if t.is_empty() => reject("task add needs text"),
            Str::Quoted(text) | Str::Bare(text) => {
                Out::Command(Command::Task(TaskOp::Add { text }))
            }
        },
        which @ ("activate" | "done") => {
            let id = tail.trim_matches(['"', '\'']).trim();
            let valid = !id.is_empty() && id.len() <= 18 && id.bytes().all(|b| b.is_ascii_digit());
            match id.parse::<u64>() {
                Ok(id) if valid => Out::Command(Command::Task(if which == "done" {
                    TaskOp::Done { id }
                } else {
                    TaskOp::Activate { id }
                })),
                _ => reject(format!("task {which} needs a numeric ID")),
            }
        }
        _ => reject_or_prose(capital, "task needs add|activate|done"),
    }
}

// ------------------------------------------------------- elements and guide

/// An optional quoted label: `Ok(None)` when absent, `Err` when malformed.
fn parse_label(tail: &str) -> Result<Option<String>, ()> {
    let tail = tail.trim();
    let tail = match tail.strip_prefix(':') {
        Some(t) => t.trim(),
        None => tail,
    };
    if tail.is_empty() {
        return Ok(None);
    }
    match read_string(tail) {
        Str::Quoted(t) => {
            let text = t.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.chars().count() > MAX_LABEL_CHARS || has_control(&text) {
                return Err(());
            }
            Ok((!text.is_empty()).then_some(text))
        }
        _ => Err(()),
    }
}

fn element_line(verb: &str, written: &str, capital: bool, rest: &str, cx: &Ctx) -> Out {
    let missing = || {
        reject_or_prose(
            capital,
            format!("{verb} needs #N (an element id from the table)"),
        )
    };
    let Some(after) = rest.strip_prefix('#') else {
        return missing();
    };
    let digits = after
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after.len());
    let Some((num, tail)) = after.split_at_checked(digits) else {
        return missing();
    };
    if num.is_empty()
        || num.len() > 6
        || tail
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return missing();
    }
    let tail = tail.trim();
    let Some(id) = num
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=MAX_ELEMENT_ID).contains(n))
    else {
        return reject(format!(
            "no element #{num} in the table (ids run 1-{MAX_ELEMENT_ID})"
        ));
    };

    let command = match verb {
        "point" => match parse_label(tail) {
            Ok(label) => Command::PointElement { id, label },
            Err(()) => {
                return reject("point #N takes an optional quoted label: point #N \"label\"");
            }
        },
        "press" | "click" => {
            if matches!(written, "rightclick" | "right_click") || !tail.is_empty() {
                return reject(
                    "press #N takes no options; use coordinates for right or multiple clicks",
                );
            }
            Command::PressElement { id }
        }
        "focus" => {
            if !tail.is_empty() {
                return reject("focus #N takes no options");
            }
            Command::FocusElement { id }
        }
        _ => {
            let tail = match tail.strip_prefix(':') {
                Some(t) => t.trim(),
                None => tail,
            };
            let Str::Quoted(text) = read_string(tail) else {
                return reject("type #N needs quoted text: type #N \"text\"");
            };
            if text.is_empty() {
                return reject("type needs text");
            }
            if has_bad_control(&text) {
                return reject("type text has a control character; send Return or Tab with press");
            }
            if text.chars().count() > MAX_TYPE_CHARS {
                return reject(format!("type text longer than {MAX_TYPE_CHARS} chars"));
            }
            Command::TypeElement { id, text }
        }
    };

    let Some(table) = cx.elements else {
        return reject("no element table this turn; use coordinates");
    };
    let Some(element) = table.get(id) else {
        return reject(format!("no element #{id} in the table"));
    };
    let acts = matches!(
        command,
        Command::PressElement { .. } | Command::TypeElement { .. }
    );
    if acts && !element.enabled {
        return reject(format!("element #{id} is disabled"));
    }
    Out::Command(command)
}

fn point_line(capital: bool, rest: &str, cx: &Ctx) -> Out {
    const USAGE: &str = "point needs X Y or #N: point X Y \"label\"";
    if !starts_numeric(rest) {
        return reject_or_prose(capital, USAGE);
    }
    let Some((x, after)) = take_int(rest) else {
        return reject(USAGE);
    };
    let tail = after.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
    if tail.len() == after.len() {
        return reject(USAGE);
    }
    let Some((y, tail)) = take_int(tail) else {
        return reject(USAGE);
    };
    let at = Point::new(x, y);
    if !cx.in_bounds(at) {
        return outside("point", at);
    }
    match parse_label(tail) {
        Ok(label) => Out::Command(Command::PointAt { at, label }),
        Err(()) => reject("point X Y takes an optional quoted label: point X Y \"label\""),
    }
}

fn ink_line(verb: &str, rest: &str, cx: &Ctx) -> Out {
    if verb == "clear" {
        return if rest.is_empty() {
            Out::Command(Command::Clear)
        } else {
            Out::Prose
        };
    }
    let toks = tokens(rest);
    if !first_is_numeric(&toks) {
        return Out::Prose;
    }
    let usage = match verb {
        "circle" => "circle needs X Y R",
        "arrow" => "arrow needs X1 Y1 X2 Y2",
        _ => "highlight needs X Y W H",
    };
    match verb {
        "circle" => {
            let (Some([x, y, r]), 3) = (ints::<3>(&toks), toks.len()) else {
                return reject(usage);
            };
            let center = Point::new(x, y);
            if !cx.in_bounds(center) {
                return reject(format!("circle centre {x},{y} outside screenshot"));
            }
            if r <= 0 {
                return reject("circle needs a positive R");
            }
            if r > cx.extent.0.max(cx.extent.1) {
                return reject("circle R larger than the screenshot");
            }
            Out::Command(Command::Circle { center, radius: r })
        }
        "arrow" => {
            let (Some([x1, y1, x2, y2]), 4) = (ints::<4>(&toks), toks.len()) else {
                return reject(usage);
            };
            let (from, to) = (Point::new(x1, y1), Point::new(x2, y2));
            if !(cx.in_bounds(from) && cx.in_bounds(to)) {
                return reject("arrow point outside screenshot");
            }
            if from == to {
                return reject("arrow needs two different points");
            }
            Out::Command(Command::Arrow { from, to })
        }
        _ => {
            let (Some([x, y, w, h]), 4) = (ints::<4>(&toks), toks.len()) else {
                return reject(usage);
            };
            if !cx.in_bounds(Point::new(x, y)) {
                return reject(format!("highlight corner {x},{y} outside screenshot"));
            }
            if w <= 0 || h <= 0 {
                return reject("highlight needs positive W H");
            }
            if !cx.size_ok(w, h) {
                return reject("highlight W H larger than the screenshot");
            }
            Out::Command(Command::Highlight {
                rect: Rect::new(x, y, w, h),
            })
        }
    }
}

// ------------------------------------------------------------- Norm1000

/// A grid position -> frame pixel in `0..size`.
fn grid_pos(v: i32, size: i32) -> i32 {
    let v = i64::from(v.clamp(0, GRID));
    let px = v * i64::from(size) / i64::from(GRID);
    px.clamp(0, i64::from(size - 1)) as i32
}

/// A grid length -> pixels, at least 1.
fn grid_len(v: i32, size: i32) -> i32 {
    let v = i64::from(v.clamp(0, GRID));
    ((v * i64::from(size) + i64::from(GRID) / 2) / i64::from(GRID)).max(1) as i32
}

/// Convert a command written on the 0-1000 grid to frame pixels. Scroll
/// amounts are not places, so they stay as written.
fn rescale(cmd: Command, size: Option<(i32, i32)>) -> Result<Command, String> {
    let has_coords = matches!(
        cmd,
        Command::Move { .. }
            | Command::Click { .. }
            | Command::Double { .. }
            | Command::Drag { .. }
            | Command::Scroll { .. }
            | Command::Inspect { .. }
            | Command::PointAt { .. }
            | Command::Circle { .. }
            | Command::Arrow { .. }
            | Command::Highlight { .. }
    );
    if !has_coords {
        return Ok(cmd);
    }
    let Some((w, h)) = size else {
        return Err("the norm1000 coordinate space needs the frame width and height".to_owned());
    };
    let p = |q: Point| Point::new(grid_pos(q.x, w), grid_pos(q.y, h));
    let rect = |r: Rect| {
        Rect::new(
            grid_pos(r.x, w),
            grid_pos(r.y, h),
            grid_len(r.w, w),
            grid_len(r.h, h),
        )
    };
    Ok(match cmd {
        Command::Move { at } => Command::Move { at: p(at) },
        Command::Click { at, button, count } => Command::Click {
            at: p(at),
            button,
            count,
        },
        Command::Double { at } => Command::Double { at: p(at) },
        Command::Drag { from, to } => Command::Drag {
            from: p(from),
            to: p(to),
        },
        Command::Scroll { at, dx, dy } => Command::Scroll { at: p(at), dx, dy },
        Command::Inspect { rect: r } => Command::Inspect { rect: rect(r) },
        Command::PointAt { at, label } => Command::PointAt { at: p(at), label },
        Command::Circle { center, radius } => {
            let mean = (f64::from(w) + f64::from(h)) / 2.0;
            let r = (f64::from(radius.clamp(0, GRID)) / f64::from(GRID) * mean).round();
            Command::Circle {
                center: p(center),
                radius: (r as i32).max(1),
            }
        }
        Command::Arrow { from, to } => Command::Arrow {
            from: p(from),
            to: p(to),
        },
        Command::Highlight { rect: r } => Command::Highlight { rect: rect(r) },
        other => other,
    })
}
