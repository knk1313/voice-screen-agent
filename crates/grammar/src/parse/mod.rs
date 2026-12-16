//! 1 行 -> 検証済みのコマンド 1 つ、却下、または何もなし（地の文）。
//!
//! このモジュールは、設定、動詞の表、振り分け、共通の数値の補助を持つ。
//! 行の系統ごとに、専用のモジュールがある。
//! [`pointer`]（move、click、drag、scroll、inspect、wait）、[`keys`]（press、
//! hold、release）、[`strings`]（type、say、note、done、open、task）、
//! [`guide`]（要素コマンド、point、ink）。

use std::sync::Arc;

use vsa_types::{
    Command, CoordinateSpace, ElementTable, Parsed, ParsedCommand, Point, Rect, Rejected,
};

use crate::clean::{clean_line, split_verb};

mod guide;
mod keys;
mod pointer;
mod strings;

use guide::{element_line, ink_line, point_line};
use keys::{hold_line, press_line};
use pointer::{click_line, drag_line, inspect_line, move_line, scroll_line, wait_line};
use strings::{string_line, task_line};

pub use vsa_types::limits::{MAX_LABEL_CHARS, MAX_TYPE_CHARS};
/// `open` の名前の最大長（文字数）。
pub const MAX_OPEN_CHARS: usize = 60;
/// 行が指してよい要素 id の最大値。
pub const MAX_ELEMENT_ID: u32 = 9999;
/// `wait` の最大値（ミリ秒）。
pub const MAX_WAIT_MS: u32 = 10_000;

/// `scroll` の DX または DY の最大値（絶対値、スクリーンショットのピクセル）。数画面分。
pub const MAX_SCROLL_PX: i32 = 10_000;
/// フレームサイズが分からないときの、座標またはサイズの最大値。
const MAX_UNBOUNDED_PX: i32 = 100_000;

/// [`CoordinateSpace::Norm1000`] のグリッドサイズ。数値は 0..=1000。
const GRID: i32 = 1000;

/// モデルが見ていたフレームについて、パーサーが知っておくべきこと。
#[derive(Clone, Debug, Default)]
pub struct ParserConfig {
    /// フレームのサイズ（ピクセル）。`None` は、上限を検査しないことを表す。
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// モデルが X と Y をどう書くか。`Norm1000` には、両方のサイズが要る。
    pub space: CoordinateSpace,
    /// このターンにモデルへ見せた要素テーブル。これがなければ、要素の行
    /// （`press #3`）は却下する。そしてモデルはピクセルに戻る。
    pub elements: Option<Arc<ElementTable>>,
}

impl ParserConfig {
    /// このサイズのフレーム上のピクセル座標。
    pub fn pixels(width: u32, height: u32) -> Self {
        Self {
            width: Some(width),
            height: Some(height),
            ..Self::default()
        }
    }

    /// 0-1000 のグリッド座標。このサイズのフレームに変換する。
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

    /// 両側が分かっていて正のときの、フレームサイズ。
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

/// [`Parsed`] に包む前の、1 行の変換結果。
enum Out {
    Prose,
    Command(Command),
    Reject(String),
}

fn reject(reason: impl Into<String>) -> Out {
    Out::Reject(reason.into())
}

/// 却下。または、行が大文字で始まる文なら地の文。
fn reject_or_prose(capital: bool, reason: impl Into<String>) -> Out {
    if capital { Out::Prose } else { reject(reason) }
}

struct Ctx<'a> {
    /// 点の上限（その値を含まない）。`None` のときは `>= 0` だけを検査する。
    bounds: Option<(i32, i32)>,
    /// inspect/highlight の矩形の幅と高さの最大値と、円の半径の最大値。
    /// フレーム（またはグリッド）そのもの。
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

/// 1 行をパースする。`None` は、空行または地の文（こちら宛てではない）。
///
/// コマンドとして始まったが間違っている行は、モデル向けに書いた理由を付けた
/// [`Parsed::Rejected`] として返る。`Norm1000` では、数値を 0..=1000 の
/// グリッドで検証してからフレームのピクセルに変換する。`source` には、
/// モデルが書いたままの内容を残す。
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
            let line = command.to_string();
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

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

/// 入力するとキーとして働いてしまう制御文字（と Unicode の行区切り）。
/// `\n`、`\r`、`\t` 以外のすべて。この 3 つは gate が把握している。
fn has_bad_control(s: &str) -> bool {
    s.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || matches!(c, '\u{2028}' | '\u{2029}')
    })
}

// ---------------------------------------------------------------- 数値

/// `s` の先頭にある `-?digits(.digits)?` を読む。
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

/// トークン全体が数値であるもの。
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

/// 空白、カンマ、括弧で区切ったトークン。
fn tokens(rest: &str) -> Vec<&str> {
    rest.split(|c: char| c.is_whitespace() || ",()[]".contains(c))
        .filter(|t| !t.is_empty())
        .collect()
}

/// 先頭の `N` 個のトークンを整数として読む。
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

// ------------------------------------------------------------- Norm1000

/// グリッド上の位置 -> `0..size` のフレームのピクセル。
fn grid_pos(v: i32, size: i32) -> i32 {
    let v = i64::from(v.clamp(0, GRID));
    let px = v * i64::from(size) / i64::from(GRID);
    px.clamp(0, i64::from(size - 1)) as i32
}

/// グリッド上の長さ -> ピクセル。最低でも 1。
fn grid_len(v: i32, size: i32) -> i32 {
    let v = i64::from(v.clamp(0, GRID));
    ((v * i64::from(size) + i64::from(GRID) / 2) / i64::from(GRID)).max(1) as i32
}

/// 0-1000 のグリッドで書かれたコマンドを、フレームのピクセルに変換する。
/// スクロール量は位置ではないので、書かれたままにする。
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
