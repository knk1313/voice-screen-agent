//! 正規化したキー名、修飾キー、マウスボタン。
//!
//! [`Key`] は、小文字の正規名である。モデルが書く表記（"Enter"、"ctrl"、"⌘"）は
//! grammar クレートがこの名前に正規化し、プラットフォーム側のクレートが
//! キーコードに対応づける。どちらも [`NAMED_KEYS`] を使うので、食い違わない。

use std::fmt;

use bitflags::bitflags;

bitflags! {
    /// OS イベントが持つ修飾キーのフラグ。
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
    pub struct Modifiers: u8 {
        const CMD = 1;
        const SHIFT = 1 << 1;
        const OPTION = 1 << 2;
        const CONTROL = 1 << 3;
        const FN = 1 << 4;
    }
}

/// 修飾キーの名前。`right*` の変種は別のキーだが、同じフラグを持つ。
pub const MODIFIER_KEYS: &[(&str, Modifiers)] = &[
    ("cmd", Modifiers::CMD),
    ("shift", Modifiers::SHIFT),
    ("option", Modifiers::OPTION),
    ("control", Modifiers::CONTROL),
    ("fn", Modifiers::FN),
    ("rightcmd", Modifiers::CMD),
    ("rightshift", Modifiers::SHIFT),
    ("rightoption", Modifiers::OPTION),
    ("rightcontrol", Modifiers::CONTROL),
];

/// 文字キーでも修飾キーでもないキー。`delete` は Backspace。
/// `forwarddelete` は、次の文字を消すキー。
pub const NAMED_KEYS: &[&str] = &[
    "return",
    "tab",
    "space",
    "delete",
    "forwarddelete",
    "escape",
    "up",
    "down",
    "left",
    "right",
    "home",
    "end",
    "pageup",
    "pagedown",
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "f11",
    "f12",
];

/// 何かを起動したり、送信したり、削除したりできないキー。そのため、単独の
/// `press` ではリスク判定も画面に基づく判定もしない。
///
/// - 矢印、`pageup`、`pagedown`、`home`、`end`: キャレット、選択範囲、
///   スクロール位置を動かす。せいぜい、フォーカス中のリストやスライダーの値を
///   変えるだけで、それは反対向きの矢印で戻せる。
/// - `tab`: フォーカスを次のコントロールに移す。起動はしない。起動するキー
///   （`space`、`return`）のほうを検査する。
/// - `escape`: 慣例ではキャンセルで、ダイアログでは破壊的でない側の選択になる
///   （macOS は Escape をキャンセルに割り当てていて、「保存しない」や削除には
///   割り当てない）。入力済みのシートを閉じることはあるが、送信も削除も購入もしない。
///
/// ここに入れないもの: `space`（フォーカス中のボタンやチェックボックスを起動し、
/// 再生を切り替え、Quick Look を開く）、`return`（既定のボタンを起動し、
/// フォームを送信し、メッセージを送る）、`delete`/`forwarddelete`、ファンクションキー。
pub const SAFE_KEYS: &[&str] = &[
    "up", "down", "left", "right", "tab", "escape", "pageup", "pagedown", "home", "end",
];

/// ナビゲーション、表示、クリップボードのキーの組み合わせ。リスク判定も
/// 画面に基づく判定もしない（[`crate::Command::is_combo`] で、キーの集合が
/// 完全に一致するものだけを対象にする）。意図して除外したもの: `cmd+a`
/// （全選択。そのあと普通の `type` 1 回でドキュメント全体が置き換わる）、
/// `cmd+v`（ペースト。ターミナルではシェルとして実行される）、`cmd+r`
/// （Xcode などの IDE では Run、リロードではフォームの入力が失われる）、
/// `cmd+tab`/`cmd+shift+tab`（アプリの切り替え。エージェントを動かしている
/// ターミナルが前面に出てくることがある）。
pub const SAFE_COMBOS: &[&[&str]] = &[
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

/// 正規化したキー。修飾キーの名前、[`NAMED_KEYS`] の要素、または
/// 表示できる小文字 1 文字（"a"、"1"、"/"、"="）のどれか。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key(String);

impl Key {
    /// すでに正規化された名前からキーを作る。正規でないものは `None` を
    /// 返す。自由形式の入力を正規化するには、grammar クレートを使う。
    pub fn canonical(name: &str) -> Option<Self> {
        let is_char = {
            let mut it = name.chars();
            matches!((it.next(), it.next()), (Some(c), None) if !c.is_control() && !c.is_uppercase() && c != ' ')
        };
        let known =
            is_char || NAMED_KEYS.contains(&name) || MODIFIER_KEYS.iter().any(|(n, _)| *n == name);
        known.then(|| Self(name.to_owned()))
    }

    pub fn name(&self) -> &str {
        &self.0
    }

    /// 修飾キーであれば、押している間に立つフラグ。
    pub fn modifier(&self) -> Option<Modifiers> {
        MODIFIER_KEYS
            .iter()
            .find(|(n, _)| *n == self.0)
            .map(|(_, m)| *m)
    }

    pub fn is_modifier(&self) -> bool {
        self.modifier().is_some()
    }

    /// `right` 接頭辞を除いた同じキー（"rightcmd" -> "cmd"）。
    /// ショートカットを照合するルールは、この名前で比べる。
    pub fn base_name(&self) -> &str {
        match self.0.strip_prefix("right") {
            Some(rest) if !rest.is_empty() => rest,
            _ => &self.0,
        }
    }

    /// 文字キーであれば、このキーが入力する 1 文字。
    pub fn character(&self) -> Option<char> {
        let mut it = self.0.chars();
        match (it.next(), it.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

impl fmt::Display for MouseButton {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// `type` のテキストの中で、文字ではなくキーとして送る文字。`\n` と `\r` は Return、
/// `\t` は Tab。`\r\n` は 1 回の Return にする（呼び出し側がまとめる）。
pub fn key_in_text(ch: char) -> Option<Key> {
    match ch {
        '\n' | '\r' => Key::canonical("return"),
        '\t' => Key::canonical("tab"),
        _ => None,
    }
}

/// テキストに、キーとして送る文字（[`key_in_text`]）が含まれるか。
pub fn text_presses_keys(text: &str) -> bool {
    text.chars().any(|c| key_in_text(c).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_accepts_only_canonical_names() {
        assert!(Key::canonical("cmd").is_some());
        assert!(Key::canonical("return").is_some());
        assert!(Key::canonical("a").is_some());
        assert!(Key::canonical("=").is_some());
        assert!(Key::canonical("A").is_none());
        assert!(Key::canonical("enter").is_none());
        assert!(Key::canonical("").is_none());
        assert!(Key::canonical(" ").is_none());
    }

    #[test]
    fn right_variants_share_flag_and_base_name() {
        let k = Key::canonical("rightcmd").unwrap();
        assert_eq!(k.modifier(), Some(Modifiers::CMD));
        assert_eq!(k.base_name(), "cmd");
        assert_eq!(Key::canonical("right").unwrap().base_name(), "right");
    }
}
