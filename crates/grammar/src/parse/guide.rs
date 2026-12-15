//! Element lines (press, click, type and focus #N, point #N) and the
//! guide-mode drawing lines (point, circle, arrow, highlight, clear).

use vsa_types::{Command, Point, Rect};

use super::*;
use crate::clean::{Str, read_string};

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

pub(super) fn element_line(verb: &str, written: &str, capital: bool, rest: &str, cx: &Ctx) -> Out {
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

pub(super) fn point_line(capital: bool, rest: &str, cx: &Ctx) -> Out {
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

pub(super) fn ink_line(verb: &str, rest: &str, cx: &Ctx) -> Out {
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
