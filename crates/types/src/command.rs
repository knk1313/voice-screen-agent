//! 1 行のコマンドをパースした形。
//!
//! grammar クレートが、モデルのテキストをこの型に変える。それより下流（safety、
//! executor、プランナーのループ）は [`Command`] で照合し、テキストを
//! パースし直すことはない。コマンドとして存在する時点で、座標は必ず
//! スクリーンショットのピクセルになっている。モデルがどの座標系で書いたかは関係ない。

use std::collections::BTreeSet;
use std::fmt;

use crate::geometry::{Point, Rect};
use crate::key::{Key, MouseButton, SAFE_COMBOS, SAFE_KEYS};

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    // --- ポインタとキーボード（コンピュータを操作する）---
    Move {
        at: Point,
    },
    /// `count` は 1..=3。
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
    /// `dx`/`dy` はスクリーンショットのピクセルでの量。`dy > 0` で下へスクロールする。
    Scroll {
        at: Point,
        dx: i32,
        dy: i32,
    },
    Type {
        text: String,
    },
    /// 先に修飾キーを書いた順に、続けてメインのキー。
    Press {
        keys: Vec<Key>,
    },
    Hold(HoldTarget),
    Release(ReleaseTarget),
    Wait {
        ms: u32,
    },
    /// 名前を指定して、アプリを開く（または前面に出す）、またはフォルダを開く。
    Open {
        name: String,
    },

    // --- アクセシビリティの要素（id はこのターンの ElementTable のもの）---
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

    // --- OS への入力なし ---
    /// 領域を拡大する。切り抜きは次のターンに添付する。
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

    // --- guide モード: オーバーレイに表示するだけで、操作はしない ---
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
    /// grammar での動詞の綴り（element と guide の変種は、元になった行の
    /// 動詞を共有する。`press #3` の動詞は "press"）。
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

    /// 外の世界を変えうるコマンド。safety と、「画面が反応するのを待つ」
    /// ロジックは、これを基準にする。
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

    /// キーボードの焦点を別の欄へ動かしうるコマンド。ポインターの押下、要素のコマンド、
    /// `open`、`tab`・`return`・`escape` を含むキー、cmd・control・option を使うショートカット。
    pub fn may_move_focus(&self) -> bool {
        match self {
            Self::Click { .. }
            | Self::Double { .. }
            | Self::Drag { .. }
            | Self::Open { .. }
            | Self::PressElement { .. }
            | Self::TypeElement { .. }
            | Self::FocusElement { .. } => true,
            // 文の中の Tab と Return は、キーとして送る
            Self::Type { text } => crate::key::text_presses_keys(text),
            Self::Press { keys } => keys.iter().any(|k| {
                matches!(
                    k.base_name(),
                    "tab" | "return" | "escape" | "cmd" | "control" | "option"
                )
            }),
            _ => false,
        }
    }

    /// オーバーレイに描くだけのコマンド。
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

    /// Guide モードが通すコマンド（説明して見せるだけで、操作はしない）。
    pub fn allowed_in_guide(&self) -> bool {
        self.is_show()
            || matches!(
                self,
                Self::Say { .. } | Self::Note { .. } | Self::Inspect { .. } | Self::Done { .. }
            )
    }

    /// 要素コマンドが指す要素の id。
    pub fn element_id(&self) -> Option<u32> {
        match self {
            Self::PressElement { id }
            | Self::TypeElement { id, .. }
            | Self::FocusElement { id }
            | Self::PointElement { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// このコマンドが入力するテキスト（ある場合）。
    pub fn typed_text(&self) -> Option<&str> {
        match self {
            Self::Type { text } | Self::TypeElement { text, .. } => Some(text),
            _ => None,
        }
    }

    /// 何も起動も送信も削除もできない `press`。すべてのキーが [`SAFE_KEYS`] に
    /// 入っているか、キーがちょうど [`SAFE_COMBOS`] のどれかに一致する。
    pub fn is_safe_press(&self) -> bool {
        let Self::Press { keys } = self else {
            return false;
        };
        let all_safe = !keys.is_empty() && keys.iter().all(|k| SAFE_KEYS.contains(&k.base_name()));
        all_safe || SAFE_COMBOS.iter().any(|c| self.is_combo(c))
    }

    /// 実行する時点で画面に何があるかによって、リスクが決まるコマンド。
    /// ポインタの press（`click`、`double`、`drag`、`hold mouse`）、要素の
    /// press、そして安全でない `press` のすべて（既定のボタン上の Return、
    /// Mail の `cmd+shift+d`、選択範囲に対する `delete`）。同じ返信の中で
    /// 前のコマンドが作用したあとに撮ったスクリーンショットを見られる
    /// decider だけが、これらを判定できる。gate はその画像を decider に送り、
    /// brain は返信の実行が終わったあと、新しいフレームで再評価する。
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

    /// これが、キー `names` ちょうどの `press` であれば true（順序は問わない）。
    /// 比較は [`Key::base_name`] で行う（`rightcmd` は `cmd` と数える）。
    /// `press cmd+shift+tab` は `["cmd", "shift", "tab"]` の組み合わせであり、
    /// `["cmd", "tab"]` ではない。
    pub fn is_combo(&self, names: &[&str]) -> bool {
        let Self::Press { keys } = self else {
            return false;
        };
        let pressed: BTreeSet<&str> = keys.iter().map(Key::base_name).collect();
        let wanted: BTreeSet<&str> = names.iter().copied().collect();
        !pressed.is_empty() && pressed == wanted
    }
}

/// ダブルクォートで囲んだテキスト。`\\`、`\"`、`\n`、`\r`、`\t` をエスケープするので、
/// 1 行に収まり、grammar のパーサーで読み戻しても変わらない。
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

/// スクリーンショットのピクセルによる、正規の 1 行表現。grammar はこれを
/// パースして、等しいコマンドに戻す。`ParsedCommand.line` は常にこの形になる。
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

/// ラベルが空でなければ ` "label"`。
fn write_label(f: &mut fmt::Formatter<'_>, label: &Option<String>) -> fmt::Result {
    match label {
        Some(l) if !l.is_empty() => write!(f, " {}", quote(l)),
        _ => Ok(()),
    }
}

/// 検証済みのコマンドと、それを人・ログ・モデルにどう見せるか。
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCommand {
    pub command: Command,
    /// スクリーンショットのピクセルによる正規の行。例: `click 640 80 left`。
    pub line: String,
    /// `line` と異なる場合の、モデルが書いた内容（別の座標系、別名、
    /// 装飾など）。
    pub source: Option<String>,
    /// この返信の行の中での位置。0 始まり。
    pub index: usize,
}

impl ParsedCommand {
    /// モデルのテキストからではなく、コードが作ったコマンド。`line` は
    /// 正規の形で、`source` はない。
    pub fn canonical(command: Command, index: usize) -> Self {
        Self {
            line: command.to_string(),
            command,
            source: None,
            index,
        }
    }

    /// モデルが書いたままの行（モデルが見て分かる必要があるフィードバック用）。
    pub fn as_written(&self) -> &str {
        self.source.as_deref().unwrap_or(&self.line)
    }
}

/// コマンドとして始まったが、有効でない行。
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
