//! Pointer lines: move, double, click, drag, scroll, inspect, and wait.

use vsa_types::{Command, MouseButton, Point, Rect};

use super::*;

pub(super) fn move_line(verb: &str, rest: &str, cx: &Ctx) -> Out {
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

pub(super) fn click_line(written: &str, rest: &str, cx: &Ctx) -> Out {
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

pub(super) fn drag_line(capital: bool, rest: &str, cx: &Ctx) -> Out {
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

pub(super) fn scroll_line(capital: bool, rest: &str, cx: &Ctx) -> Out {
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

pub(super) fn inspect_line(capital: bool, rest: &str, cx: &Ctx) -> Out {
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

pub(super) fn wait_line(capital: bool, rest: &str) -> Out {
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
