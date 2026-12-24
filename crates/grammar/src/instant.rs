//! 即時コマンド。モデルを呼ぶ前に照合する、小さな文法。英語の形はここに、日本語の形は
//! [`ja`] にある。
//!
//! ```text
//! open <app or folder>            scroll up|down [N | a bit | a lot | more]
//! next tab | previous tab         zoom in | zoom out
//! press <key chord>               click | double click | right click
//! search <site> for <query>       google <query>
//! type <text>                     again | a little more   (after a scroll)
//! ```
//!
//! 一致したものは、通常のコマンド行（[`plan`]）になり、モデルが書いた行と同じように
//! 安全 gate を通って実行される。これらの形に見えるだけのもの
//! （"open the settings and turn on dark mode"、"type a reply to Anna"）は
//! 一致させず、モデルに回す。

use vsa_types::apps::Known;
use vsa_types::limits::SCROLL_PX_PER_LINE;
use vsa_types::{Command, Key, MouseButton, ParsedCommand, Point};

pub use named::{Kind, Named, named_press};
pub use search::is_search_url;

use crate::keys::{normalize_key, parse_combo};
use crate::parse::{MAX_OPEN_CHARS, MAX_SCROLL_PX, MAX_TYPE_CHARS};

mod ja;
mod named;
mod search;

/// "again" と "a little more" は、スクロールからこの時間内のものだけを数える。
pub const REPEAT_WINDOW_S: f64 = 15.0;
/// スクロール 1 ノッチ分のスクリーンショットのピクセル数。
pub const NOTCH_PX: i32 = 120;
pub const DEFAULT_NOTCHES: i32 = 3;
pub const MAX_NOTCHES: i32 = 30;
/// 繰り返しで生じる最小のスクロール量。スクロール 1 行分。
const MIN_REPEAT_PX: i32 = SCROLL_PX_PER_LINE;

/// セッションで最後に実行したスクロール。"again" のために持つ。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LastScroll {
    /// 実行した時刻。セッション秒（`now` と同じ時計）。
    pub t: f64,
    pub dx: i32,
    pub dy: i32,
}

/// 発話が求めているもの。
#[derive(Clone, Debug, PartialEq)]
pub enum Intent {
    Open {
        name: String,
    },
    /// `dy > 0` は下へスクロールする。
    Scroll {
        dx: i32,
        dy: i32,
    },
    Press {
        keys: Vec<Key>,
    },
    /// ポインタの位置で行う。`count` が 2 ならダブルクリック。
    Click {
        button: MouseButton,
        count: u8,
    },
    Type {
        text: String,
    },
    /// 最後のスクロールをもう一度行う。"a little more" のときは `half`。
    Repeat {
        dx: i32,
        dy: i32,
        half: bool,
    },
}

/// 一致したが、いまは実行できないコマンド。メッセージはユーザー向け。
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InstantError {
    #[error("no screen frame yet")]
    NoFrame,
    #[error("Point at what to click first: the pointer is not over the screen the agent sees.")]
    NoPointer,
}

/// 含まれていると、その文が即時コマンドではなく、モデルへのタスクになる語。
const TASKY: &[&str] = &[
    "and", "then", "in", "into", "on", "onto", "to", "with", "for", "from", "at", "about", "after",
    "before", "until", "so", "that", "which", "if",
];
const ARTICLES: &[&str] = &["a", "an", "the", "my", "some", "this", "that", "new"];
const NOT_APPS: &[&str] = &[
    "tab",
    "window",
    "it",
    "this",
    "that",
    "up",
    "a new tab",
    "new tab",
];
const POLITE: &[&str] = &["please", "can you", "could you", "would you"];

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !is_word_char(c))
        .filter(|w| !w.is_empty())
}

fn is_tasky(s: &str) -> bool {
    s.chars().any(|c| ",;:!?".contains(c))
        || words(s).any(|w| TASKY.contains(&w.to_lowercase().as_str()))
}

fn starts_with_article(s: &str) -> bool {
    words(s)
        .next()
        .is_some_and(|w| ARTICLES.contains(&w.to_lowercase().as_str()))
}

/// 先頭の丁寧語と、末尾の "please"、"."、"!" を落とす。
fn tidy(text: &str) -> String {
    let mut s = text.trim().replace('\u{2019}', "'");
    loop {
        let mut changed = false;
        for p in POLITE {
            let hit = s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
            let rest = s.get(p.len()..).unwrap_or("");
            if hit && rest.starts_with(|c: char| c.is_whitespace() || c == ',') {
                s = rest.trim_start_matches(',').trim_start().to_owned();
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let trimmed = s.trim_end();
    if let Some(head) = trimmed
        .len()
        .checked_sub(" please".len())
        .and_then(|n| trimmed.get(..n))
    {
        let tail = trimmed.get(head.len()..).unwrap_or("");
        if tail.starts_with(char::is_whitespace) && tail.trim().eq_ignore_ascii_case("please") {
            s = head.to_owned();
        }
    }
    s.trim_end_matches([' ', '.', '!']).trim().to_owned()
}

/// `s` の全体が引用符で囲まれているとき、その間のテキスト。
fn quoted_body(s: &str) -> Option<&str> {
    let first = s.chars().next()?;
    let last = s.chars().next_back()?;
    let pair = matches!(
        (first, last),
        ('"', '"') | ('\'', '\'') | ('\u{201C}', '\u{201C}') | ('\u{201C}', '\u{201D}')
    );
    if !pair || s.chars().count() < 2 {
        return None;
    }
    s.get(first.len_utf8()..s.len() - last.len_utf8())
}

fn chord(names: &[&str]) -> Option<Vec<Key>> {
    names.iter().map(|n| normalize_key(n)).collect()
}

/// `text` が求める即時コマンド。なければ `None`（モデルに送る）。
///
/// `last_scroll` は最後に実行したスクロール。"again" と "a little more" は、
/// `now` までで測って、その [`REPEAT_WINDOW_S`] 以内のときだけ一致する。
pub fn match_intent(text: &str, last_scroll: Option<LastScroll>, now: f64) -> Option<Intent> {
    if text.trim().contains('\n') || text.chars().count() > MAX_TYPE_CHARS + 16 {
        return None;
    }
    if !text.is_ascii()
        && let Some(intent) = ja::match_intent(text, last_scroll, now)
    {
        return Some(intent);
    }
    let s = tidy(text);
    if s.is_empty() {
        return None;
    }
    let (verb, rest) = match s.split_once(' ') {
        Some((v, r)) => (v.to_lowercase(), r.trim()),
        None => (s.to_lowercase(), ""),
    };
    if verb == "type" && !rest.is_empty() {
        return type_intent(rest);
    }
    if verb == "open" && !rest.is_empty() {
        return open_intent(rest);
    }
    if verb == "press" && !rest.is_empty() {
        return press_intent(rest);
    }
    if let Some(intent) = search::en(&s) {
        return Some(intent);
    }
    let low = s.to_lowercase();
    let toks: Vec<&str> = low.split_whitespace().collect();
    scroll_intent(&toks)
        .or_else(|| tab_intent(&toks))
        .or_else(|| zoom_intent(&toks))
        .or_else(|| click_intent(&toks))
        .or_else(|| repeat_intent(&toks, last_scroll, now))
}

/// 「Chromeを開いて、…」「open Safari and ...」のように、最初に開くものがはっきりしている
/// 指示の、`open` に渡すアプリかフォルダの名前。残りの計画を待たずに先に開くために使う。
/// 開くものが [`vsa_types::apps`] の表になければ `None`。サイトも `None` にする。モデルは
/// 検索結果などのURLを直接開けるので、先に開くと、使わないタブが残る。
pub fn head_open(text: &str) -> Option<&'static str> {
    if text.chars().count() > MAX_TYPE_CHARS {
        return None;
    }
    if let Some(name) = ja::head_open(text) {
        return Some(name);
    }
    let s = tidy(text);
    let (verb, rest) = s.split_once(' ')?;
    if !verb.eq_ignore_ascii_case("open") {
        return None;
    }
    let low = rest.to_ascii_lowercase();
    let end = [" and ", " then ", ", "]
        .iter()
        .filter_map(|sep| low.find(sep))
        .min()?;
    head_target(rest.get(..end)?)
}

fn head_target(name: &str) -> Option<&'static str> {
    match vsa_types::apps::spoken(name)? {
        Known::App(n) | Known::Folder(n) => Some(n),
        Known::Site(_) => None,
    }
}

fn type_intent(rest: &str) -> Option<Intent> {
    let body = match quoted_body(rest) {
        Some(body) => body,
        // タスクのように読めないときだけ、リテラルのテキストとして扱う。
        // "type a reply to Anna" はモデルに回す。入力したいテキストは引用符で囲む。
        None if starts_with_article(rest) || is_tasky(rest) => return None,
        None => rest,
    };
    if body.is_empty()
        || body.chars().count() > MAX_TYPE_CHARS
        || body.chars().any(char::is_control)
    {
        return None;
    }
    Some(Intent::Type {
        text: body.to_owned(),
    })
}

fn strip_leading_word<'a>(s: &'a str, options: &[&str]) -> &'a str {
    match s.split_once(char::is_whitespace) {
        Some((w, rest)) if options.iter().any(|o| w.eq_ignore_ascii_case(o)) => rest.trim(),
        _ => s,
    }
}

fn strip_trailing_word<'a>(s: &'a str, options: &[&str]) -> &'a str {
    match s.rsplit_once(char::is_whitespace) {
        Some((head, w)) if options.iter().any(|o| w.eq_ignore_ascii_case(o)) => head.trim(),
        _ => s,
    }
}

fn open_intent(rest: &str) -> Option<Intent> {
    let name = strip_leading_word(rest, &["the", "my"]);
    let name = strip_trailing_word(name, &["app", "application"]);
    let name = strip_trailing_word(name, &["folder"]);
    let plain = name
        .chars()
        .all(|c| is_word_char(c) || " .'&+~/-".contains(c));
    if name.is_empty()
        || name.chars().count() > MAX_OPEN_CHARS
        || name.split_whitespace().count() > 4
        || !plain
        || starts_with_article(name)
        || is_tasky(name)
        || NOT_APPS.contains(&name.to_lowercase().as_str())
    {
        return None;
    }
    Some(Intent::Open {
        name: name.to_owned(),
    })
}

fn press_intent(rest: &str) -> Option<Intent> {
    let chord_text = strip_leading_word(rest, &["the"]);
    let chord_text = strip_trailing_word(chord_text, &["key", "keys"]);
    let spaced = chord_text.replace('+', " ");
    let parts: Vec<&str> = spaced.split_whitespace().collect();
    if parts.is_empty() || parts.len() > 5 {
        return None;
    }
    Some(Intent::Press {
        keys: parse_combo(&parts.join("+"))?,
    })
}

fn scroll_intent(toks: &[&str]) -> Option<Intent> {
    let ["scroll", dir @ ("up" | "down"), tail @ ..] = toks else {
        return None;
    };
    let notches = match tail {
        [] | ["more"] => DEFAULT_NOTCHES,
        ["a", "bit"] | ["a", "little", "bit"] | ["a", "little"] => 1,
        ["a", "lot"] => 8,
        other => {
            let counted = match other {
                ["by", rest @ ..] => rest,
                rest => rest,
            };
            let (n, unit) = match counted {
                [n] => (n, None),
                [n, unit] => (n, Some(unit)),
                _ => return None,
            };
            if unit.is_some_and(|u| !matches!(*u, "times" | "notches" | "steps" | "lines")) {
                return None;
            }
            if n.is_empty() || n.len() > 3 || !n.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let value: i32 = n.parse().ok()?;
            if !(1..=MAX_NOTCHES).contains(&value) {
                return None;
            }
            value
        }
    };
    let sign = if *dir == "down" { 1 } else { -1 };
    Some(Intent::Scroll {
        dx: 0,
        dy: sign * notches * NOTCH_PX,
    })
}

fn tab_intent(toks: &[&str]) -> Option<Intent> {
    let t = match toks {
        ["go" | "switch", "to", rest @ ..] => rest,
        rest => rest,
    };
    let t = match t {
        ["the", rest @ ..] => rest,
        rest => rest,
    };
    match t {
        ["next", "tab"] => Some(Intent::Press {
            keys: chord(&["control", "tab"])?,
        }),
        ["previous" | "prev", "tab"] => Some(Intent::Press {
            keys: chord(&["control", "shift", "tab"])?,
        }),
        _ => None,
    }
}

fn zoom_intent(toks: &[&str]) -> Option<Intent> {
    match toks {
        ["zoom", "in"] => Some(Intent::Press {
            keys: chord(&["cmd", "="])?,
        }),
        ["zoom", "out"] => Some(Intent::Press {
            keys: chord(&["cmd", "-"])?,
        }),
        _ => None,
    }
}

fn click_intent(toks: &[&str]) -> Option<Intent> {
    let (button, count, rest) = match toks {
        ["click", r @ ..] => (MouseButton::Left, 1, r),
        ["doubleclick" | "double-click", r @ ..] | ["double", "click", r @ ..] => {
            (MouseButton::Left, 2, r)
        }
        ["rightclick" | "right-click", r @ ..] | ["right", "click", r @ ..] => {
            (MouseButton::Right, 1, r)
        }
        _ => return None,
    };
    match rest {
        [] | ["here" | "there" | "it" | "that"] => Some(Intent::Click { button, count }),
        _ => None,
    }
}

/// 前のスクロールの繰り返し方。
#[derive(Clone, Copy, PartialEq)]
enum Repeat {
    Full,
    Half,
}

fn repeat_intent(toks: &[&str], last: Option<LastScroll>, now: f64) -> Option<Intent> {
    let how = match toks {
        ["again"]
        | ["once", "more"]
        | ["one", "more", "time"]
        | ["keep", "going"]
        | ["keep", "scrolling"]
        | ["scroll", "more"]
        | ["more"] => Repeat::Full,
        _ => {
            let t = toks.strip_prefix(&["a"]).unwrap_or(toks);
            match t {
                ["little" | "tiny" | "bit" | "wee", "more"]
                | ["little" | "tiny" | "bit" | "wee", "bit", "more"] => Repeat::Half,
                _ => return None,
            }
        }
    };
    repeat_of(how, last, now)
}

fn repeat_of(how: Repeat, last: Option<LastScroll>, now: f64) -> Option<Intent> {
    let last = last?;
    let age = now - last.t;
    if !(0.0..=REPEAT_WINDOW_S).contains(&age) || (last.dx == 0 && last.dy == 0) {
        return None;
    }
    Some(Intent::Repeat {
        dx: last.dx,
        dy: last.dy,
        half: how == Repeat::Half,
    })
}

/// `v` の `k` 倍。最低でも 40 px の 1 行分で、向きは同じ。
fn scaled(v: i32, k: f64) -> i32 {
    if v == 0 {
        return 0;
    }
    let magnitude = (f64::from(v.unsigned_abs()) * k)
        .round()
        .clamp(f64::from(MIN_REPEAT_PX), f64::from(MAX_SCROLL_PX));
    v.signum() * magnitude as i32
}

/// `width` x `height` ピクセルのフレームでの、`intent` に対するコマンド行。
///
/// `pointer` は、そのフレームのピクセルで表したユーザーのポインタ。
/// 不明なとき、またはフレームの外にあるときは `None`。スクロールは、
/// ポインタが分かっていればその位置で行い（飛ばないようにするため）、
/// 分からなければフレームの中心で行う。click にはポインタが要る。
pub fn plan(
    intent: &Intent,
    width: u32,
    height: u32,
    pointer: Option<Point>,
) -> Result<Vec<ParsedCommand>, InstantError> {
    let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
        return Err(InstantError::NoFrame);
    };
    if w <= 0 || h <= 0 {
        return Err(InstantError::NoFrame);
    }
    let pointer = pointer.filter(|p| (0..w).contains(&p.x) && (0..h).contains(&p.y));
    let at = pointer.unwrap_or_else(|| Point::new(w / 2, h / 2));
    let command = match intent {
        Intent::Scroll { dx, dy } => Command::Scroll {
            at,
            dx: (*dx).clamp(-MAX_SCROLL_PX, MAX_SCROLL_PX),
            dy: (*dy).clamp(-MAX_SCROLL_PX, MAX_SCROLL_PX),
        },
        Intent::Repeat { dx, dy, half } => {
            let k = if *half { 0.5 } else { 1.0 };
            Command::Scroll {
                at,
                dx: scaled(*dx, k),
                dy: scaled(*dy, k),
            }
        }
        Intent::Press { keys } => Command::Press { keys: keys.clone() },
        Intent::Type { text } => Command::Type { text: text.clone() },
        Intent::Open { name } => Command::Open { name: name.clone() },
        Intent::Click { button, count } => {
            let at = pointer.ok_or(InstantError::NoPointer)?;
            if *count == 2 {
                Command::Double { at }
            } else {
                Command::Click {
                    at,
                    button: *button,
                    count: 1,
                }
            }
        }
    };
    Ok(vec![ParsedCommand::canonical(command, 0)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(text: &str) -> Option<Intent> {
        match_intent(text, None, 0.0)
    }

    fn keys(names: &[&str]) -> Intent {
        Intent::Press {
            keys: chord(names).unwrap(),
        }
    }

    fn lines(planned: Result<Vec<ParsedCommand>, InstantError>) -> Vec<String> {
        planned.unwrap().into_iter().map(|c| c.line).collect()
    }

    fn scroll(dy: i32) -> Intent {
        Intent::Scroll { dx: 0, dy }
    }

    #[test]
    fn open_matches() {
        let open = |n: &str| Some(Intent::Open { name: n.into() });
        assert_eq!(m("open Safari"), open("Safari"));
        assert_eq!(m("Open Safari."), open("Safari"));
        assert_eq!(m("please open safari"), open("safari"));
        assert_eq!(m("can you open Safari please"), open("Safari"));
        assert_eq!(m("open the Downloads folder"), open("Downloads"));
        assert_eq!(m("open my Documents folder"), open("Documents"));
        assert_eq!(m("open the Safari app"), open("Safari"));
        assert_eq!(m("open Visual Studio Code"), open("Visual Studio Code"));
        assert_eq!(m("open ~/Projects"), open("~/Projects"));
        assert_eq!(m("open System Settings"), open("System Settings"));
    }

    #[test]
    fn open_that_is_really_a_task_goes_to_the_model() {
        for t in [
            "open the settings and turn on dark mode",
            "open Safari and search for cats",
            "open a new tab",
            "open new tab",
            "open the window",
            "open it",
            "open this",
            "open up",
            "open",
            "open the",
            "open Mail, then reply",
            "open one two three four five",
            "open Safari for me",
            "open an email from Anna",
            "open <script>",
        ] {
            assert_eq!(m(t), None, "{t:?}");
        }
        let long = format!("open {}", "a".repeat(61));
        assert_eq!(m(&long), None);
    }

    #[test]
    fn scroll_matches() {
        assert_eq!(m("scroll down"), Some(scroll(360)));
        assert_eq!(m("scroll up"), Some(scroll(-360)));
        assert_eq!(m("Scroll down 5"), Some(scroll(600)));
        assert_eq!(m("scroll up by 2"), Some(scroll(-240)));
        assert_eq!(m("scroll down 10 times"), Some(scroll(1200)));
        assert_eq!(m("scroll down 4 notches"), Some(scroll(480)));
        assert_eq!(m("scroll down a bit"), Some(scroll(120)));
        assert_eq!(m("scroll down a little"), Some(scroll(120)));
        assert_eq!(m("scroll down a little bit"), Some(scroll(120)));
        assert_eq!(m("scroll down a lot"), Some(scroll(960)));
        assert_eq!(m("scroll down more"), Some(scroll(360)));
        assert_eq!(m("scroll down 30"), Some(scroll(3600)));
        assert_eq!(m("  please   scroll   down  "), Some(scroll(360)));
    }

    #[test]
    fn scroll_limits_and_non_matches() {
        for t in [
            "scroll down 0",
            "scroll down 31",
            "scroll down 1000",
            "scroll down 5 apples",
            "scroll down by",
            "scroll sideways",
            "scroll",
            "scroll down to the footer",
            "scroll down 1 2",
        ] {
            assert_eq!(m(t), None, "{t:?}");
        }
    }

    #[test]
    fn tabs_and_zoom() {
        assert_eq!(m("next tab"), Some(keys(&["control", "tab"])));
        assert_eq!(m("go to the next tab"), Some(keys(&["control", "tab"])));
        assert_eq!(
            m("switch to previous tab"),
            Some(keys(&["control", "shift", "tab"]))
        );
        assert_eq!(m("prev tab"), Some(keys(&["control", "shift", "tab"])));
        assert_eq!(m("zoom in"), Some(keys(&["cmd", "="])));
        assert_eq!(m("Zoom out!"), Some(keys(&["cmd", "-"])));
        assert_eq!(m("zoom"), None);
        assert_eq!(m("next tab please and close it"), None);
    }

    #[test]
    fn press_matches() {
        assert_eq!(m("press enter"), Some(keys(&["return"])));
        assert_eq!(m("press cmd+shift+t"), Some(keys(&["cmd", "shift", "t"])));
        assert_eq!(
            m("press command shift t"),
            Some(keys(&["cmd", "shift", "t"]))
        );
        assert_eq!(m("press the escape key"), Some(keys(&["escape"])));
        assert_eq!(m("press the arrow keys"), None);
        assert_eq!(m("press the big red button"), None);
        assert_eq!(m("press"), None);
        assert_eq!(m("press a b c d e f"), None);
        assert_eq!(m("press nothing"), None);
    }

    #[test]
    fn click_matches() {
        let c = |button, count| Some(Intent::Click { button, count });
        assert_eq!(m("click"), c(MouseButton::Left, 1));
        assert_eq!(m("click here"), c(MouseButton::Left, 1));
        assert_eq!(m("click that"), c(MouseButton::Left, 1));
        assert_eq!(m("double click"), c(MouseButton::Left, 2));
        assert_eq!(m("double-click"), c(MouseButton::Left, 2));
        assert_eq!(m("doubleclick it"), c(MouseButton::Left, 2));
        assert_eq!(m("Right click"), c(MouseButton::Right, 1));
        assert_eq!(m("right-click there"), c(MouseButton::Right, 1));
        assert_eq!(m("click the send button"), None);
        assert_eq!(m("click on it"), None);
    }

    #[test]
    fn type_matches() {
        let t = |s: &str| Some(Intent::Type { text: s.into() });
        assert_eq!(m("type hello"), t("hello"));
        assert_eq!(m("type hello world"), t("hello world"));
        assert_eq!(
            m("type \"a reply to Anna, thanks!\""),
            t("a reply to Anna, thanks!")
        );
        assert_eq!(m("type 'quoted text'"), t("quoted text"));
        assert_eq!(m("type \u{201C}curly\u{201D}"), t("curly"));
        assert_eq!(m("please type hello."), t("hello"));
        assert_eq!(m("type \"in the box\""), t("in the box"));
    }

    #[test]
    fn type_that_reads_like_a_task_goes_to_the_model() {
        for t in [
            "type a reply to Anna",
            "type the address",
            "type my email",
            "type hello and press enter",
            "type hello, then enter",
            "type in the search box",
            "type this: foo",
            "type something to Bob",
            "type new message",
            "type what?",
            "type",
            "type \"\"",
        ] {
            assert_eq!(m(t), None, "{t:?}");
        }
        let long = format!("type \"{}\"", "a".repeat(2001));
        assert_eq!(m(&long), None);
        assert_eq!(m("type \"a\nb\""), None);
        assert_eq!(m("type \"tab\there\""), None);
    }

    #[test]
    fn multi_line_and_empty_input() {
        assert_eq!(m(""), None);
        assert_eq!(m("   "), None);
        assert_eq!(m("please"), None);
        assert_eq!(m("scroll down\nand click"), None);
        assert_eq!(m("what is the weather"), None);
    }

    fn after_scroll(text: &str, age: f64) -> Option<Intent> {
        let last = LastScroll {
            t: 100.0,
            dx: 0,
            dy: 360,
        };
        match_intent(text, Some(last), 100.0 + age)
    }

    #[test]
    fn repeat_needs_a_recent_scroll() {
        let again = Some(Intent::Repeat {
            dx: 0,
            dy: 360,
            half: false,
        });
        let half = Some(Intent::Repeat {
            dx: 0,
            dy: 360,
            half: true,
        });
        for t in [
            "again",
            "Again.",
            "once more",
            "one more time",
            "keep going",
            "keep scrolling",
            "scroll more",
            "more",
        ] {
            assert_eq!(after_scroll(t, 5.0), again, "{t}");
        }
        for t in [
            "a little more",
            "little more",
            "a bit more",
            "a tiny bit more",
            "a little bit more",
            "wee more",
        ] {
            assert_eq!(after_scroll(t, 5.0), half, "{t}");
        }
        assert_eq!(m("again"), None);
        assert_eq!(match_intent("again", None, 50.0), None);
    }

    #[test]
    fn repeat_window_edges() {
        assert!(after_scroll("again", 0.0).is_some());
        assert!(after_scroll("again", 15.0).is_some());
        assert_eq!(after_scroll("again", 15.01), None);
        assert_eq!(after_scroll("again", -1.0), None, "clock went backwards");
        let still = LastScroll {
            t: 0.0,
            dx: 0,
            dy: 0,
        };
        assert_eq!(match_intent("again", Some(still), 1.0), None);
        assert_eq!(
            match_intent(
                "again",
                Some(LastScroll {
                    t: 0.0,
                    dx: 5,
                    dy: 0
                }),
                f64::NAN
            ),
            None
        );
    }

    #[test]
    fn repeat_phrases_that_are_not_exact_go_to_the_model() {
        assert_eq!(after_scroll("again and again", 1.0), None);
        assert_eq!(after_scroll("do it again", 1.0), None);
        assert_eq!(after_scroll("a little more please then stop", 1.0), None);
    }

    #[test]
    fn plan_scroll_lands_at_pointer_or_centre() {
        let i = scroll(360);
        assert_eq!(
            lines(plan(&i, 1000, 600, Some(Point::new(10, 20)))),
            ["scroll 10 20 0 360"]
        );
        assert_eq!(lines(plan(&i, 1000, 600, None)), ["scroll 500 300 0 360"]);
        // フレームの外にあるポインタは、不明として扱う。
        assert_eq!(
            lines(plan(&i, 1000, 600, Some(Point::new(1000, 5)))),
            ["scroll 500 300 0 360"]
        );
        assert_eq!(
            lines(plan(&i, 1000, 600, Some(Point::new(-1, 5)))),
            ["scroll 500 300 0 360"]
        );
    }

    #[test]
    fn plan_repeat_scales_and_keeps_direction() {
        let full = Intent::Repeat {
            dx: 0,
            dy: -360,
            half: false,
        };
        let half = Intent::Repeat {
            dx: 0,
            dy: -360,
            half: true,
        };
        let tiny = Intent::Repeat {
            dx: 0,
            dy: 50,
            half: true,
        };
        let sideways = Intent::Repeat {
            dx: 100,
            dy: 0,
            half: true,
        };
        assert_eq!(lines(plan(&full, 100, 100, None)), ["scroll 50 50 0 -360"]);
        assert_eq!(lines(plan(&half, 100, 100, None)), ["scroll 50 50 0 -180"]);
        assert_eq!(lines(plan(&tiny, 100, 100, None)), ["scroll 50 50 0 40"]);
        assert_eq!(
            lines(plan(&sideways, 100, 100, None)),
            ["scroll 50 50 50 0"]
        );
    }

    #[test]
    fn plan_other_intents() {
        let p = |i: &Intent| lines(plan(i, 800, 600, Some(Point::new(7, 8))));
        assert_eq!(p(&keys(&["cmd", "shift", "t"])), ["press cmd+shift+t"]);
        assert_eq!(
            p(&Intent::Type {
                text: "a \"b\"".into()
            }),
            ["type \"a \\\"b\\\"\""]
        );
        assert_eq!(
            p(&Intent::Open {
                name: "Safari".into()
            }),
            ["open \"Safari\""]
        );
        assert_eq!(
            p(&Intent::Click {
                button: MouseButton::Left,
                count: 1
            }),
            ["click 7 8 left"]
        );
        assert_eq!(
            p(&Intent::Click {
                button: MouseButton::Right,
                count: 1
            }),
            ["click 7 8 right"]
        );
        assert_eq!(
            p(&Intent::Click {
                button: MouseButton::Left,
                count: 2
            }),
            ["double 7 8"]
        );
    }

    #[test]
    fn plan_errors() {
        let click = Intent::Click {
            button: MouseButton::Left,
            count: 1,
        };
        assert_eq!(plan(&click, 800, 600, None), Err(InstantError::NoPointer));
        assert_eq!(
            plan(&click, 800, 600, Some(Point::new(800, 0))),
            Err(InstantError::NoPointer)
        );
        assert_eq!(
            plan(&click, 0, 600, Some(Point::new(0, 0))),
            Err(InstantError::NoFrame)
        );
        assert_eq!(plan(&scroll(1), 800, 0, None), Err(InstantError::NoFrame));
        assert!(!InstantError::NoPointer.to_string().is_empty());
    }

    #[test]
    fn planned_lines_parse_back_to_commands() {
        use crate::{ParserConfig, parse_all};
        let cfg = ParserConfig::pixels(800, 600);
        for text in [
            "open Safari",
            "scroll down 5",
            "next tab",
            "zoom in",
            "press cmd+shift+t",
            "type \"hi \\ there\"",
            "double click",
            "right click",
        ] {
            let intent = m(text).unwrap_or_else(|| panic!("{text}"));
            for planned in plan(&intent, 800, 600, Some(Point::new(100, 100))).unwrap() {
                let line = planned.line.clone();
                let out = parse_all(&line, &cfg);
                assert!(planned.source.is_none());
                assert!(
                    matches!(out.as_slice(), [vsa_types::Parsed::Command(c)] if c.command == planned.command),
                    "{text:?}"
                );
                assert!(
                    matches!(out.as_slice(), [vsa_types::Parsed::Command(_)]),
                    "{text:?} -> {line:?} -> {out:?}"
                );
            }
        }
    }

    #[test]
    fn scaled_never_overflows() {
        assert_eq!(scaled(i32::MIN, 2.0), -MAX_SCROLL_PX);
        assert_eq!(scaled(i32::MAX, 2.0), MAX_SCROLL_PX);
        assert_eq!(scaled(0, 2.0), 0);
    }
}
