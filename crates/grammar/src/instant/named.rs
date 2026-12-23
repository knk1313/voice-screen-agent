//! 画面の要素を名前で押す指示（「保存をクリックして」「click the Save button」）。
//!
//! ここでは、押す要素の名前の候補だけを取り出す。画面に同じ名前の押せる要素が1つだけ
//! あるかは、要素の表を見る側が決め、なければモデルに任せる。そのため、候補は広めに返す。

use super::ja;

/// 候補の名前の最大長。長いものは、名前ではなく説明のことが多い。
const MAX_NAME_CHARS: usize = 40;

/// 押すと言われたものの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Button,
    Link,
}

/// 押す要素の、言われたとおりの名前と、「ボタン」などを除いた名前。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub names: Vec<String>,
    pub kind: Option<Kind>,
}

const KINDS: &[(&str, Kind)] = &[
    ("ボタン", Kind::Button),
    ("リンク", Kind::Link),
    (" button", Kind::Button),
    (" link", Kind::Link),
];

/// 画面ではなくメニューバーのメニューを指すことが多い名前。メニューバーは要素の表に載らない
/// ので、ウィンドウの中の同じ名前のボタンと取り違える。
const MENUS: &[&str] = &[
    "ファイル",
    "編集",
    "表示",
    "挿入",
    "フォーマット",
    "履歴",
    "ブックマーク",
    "ウインドウ",
    "ウィンドウ",
    "ヘルプ",
    "file",
    "edit",
    "view",
    "insert",
    "format",
    "history",
    "bookmarks",
    "window",
    "help",
];

/// `text` が、名前で指した1つの要素を押す指示なら、その名前と種類。
pub fn named_press(text: &str) -> Option<Named> {
    let polite = super::tidy(text);
    let name = if text.is_ascii() {
        english(&polite)
    } else {
        japanese(ja::tidy(text))
    }?;
    let split = KINDS.iter().find_map(|(word, kind)| {
        let at = name.len().checked_sub(word.len())?;
        let tail = name.get(at..)?;
        let head = name.get(..at)?;
        tail.eq_ignore_ascii_case(word)
            .then(|| (head.strip_suffix('の').unwrap_or(head).trim(), *kind))
    });
    let kind = split.map(|(_, k)| k);
    let names: Vec<String> = [Some(name), split.map(|(n, _)| n)]
        .into_iter()
        .flatten()
        .map(unquote)
        .filter(|n| !n.is_empty() && n.chars().count() <= MAX_NAME_CHARS)
        .map(str::to_owned)
        .collect();
    let menu = kind.is_none()
        && names
            .iter()
            .any(|n| MENUS.iter().any(|m| n.eq_ignore_ascii_case(m)));
    (!names.is_empty() && !menu).then_some(Named { names, kind })
}

fn unquote(name: &str) -> &str {
    [('「', '」'), ('『', '』'), ('"', '"')]
        .iter()
        .find_map(|(a, b)| name.strip_prefix(*a)?.strip_suffix(*b))
        .unwrap_or(name)
        .trim()
}

fn japanese(s: &str) -> Option<&str> {
    let name = ["クリックして", "クリック", "タップして", "押して", "おして"]
        .iter()
        .find_map(|v| s.strip_suffix(v))?
        .trim_end();
    let name = name.strip_suffix('を').unwrap_or(name).trim();
    // 「Deleteを押して」は、キーのこともボタンのこともある。
    if ja::is_key_name(name) {
        return None;
    }
    let other_click = ["ダブル", "右"].iter().any(|w| {
        name.strip_suffix(w)
            .is_some_and(|n| n.is_empty() || n.ends_with('を'))
    });
    (!name.contains(['、', '。']) && !other_click).then_some(name)
}

fn english(s: &str) -> Option<&str> {
    let (verb, rest) = s.split_once(' ')?;
    let rest = rest.trim();
    let is_button = rest.to_ascii_lowercase().ends_with(" button");
    let name = match verb.to_ascii_lowercase().as_str() {
        "click" => rest.strip_prefix("on ").unwrap_or(rest).trim(),
        // "press enter" はキー。ボタンと言ったときだけ受ける。
        "press" if is_button => rest,
        _ => return None,
    };
    Some(name.strip_prefix("the ").unwrap_or(name))
}

#[cfg(test)]
mod tests {
    use super::{Kind, named_press};

    #[test]
    fn the_name_is_taken_as_said_and_without_the_word_for_its_kind() {
        let (button, link) = (Some(Kind::Button), Some(Kind::Link));
        for (t, names, kind) in [
            ("保存をクリックして", vec!["保存"], None),
            ("えっと、「次へ」を押してください。", vec!["次へ"], None),
            ("送信ボタンを押して", vec!["送信ボタン", "送信"], button),
            (
                "ホームのリンクをタップして",
                vec!["ホームのリンク", "ホーム"],
                link,
            ),
            ("プロフィールをクリックして", vec!["プロフィール"], None),
            ("編集ボタンを押して", vec!["編集ボタン", "編集"], button),
            ("click Save", vec!["Save"], None),
            (
                "Click the Sign In button",
                vec!["Sign In button", "Sign In"],
                button,
            ),
            ("press the OK button", vec!["OK button", "OK"], button),
        ] {
            let got = named_press(t).unwrap_or_else(|| panic!("{t}"));
            assert_eq!(got.names, names, "{t}");
            assert_eq!(got.kind, kind, "{t}");
        }
    }

    #[test]
    fn other_requests_name_nothing() {
        for t in [
            "",
            "保存して",
            "ダブルクリックして",
            "右クリックして",
            "保存を右クリックして",
            "クリックして",
            "メールを送って、保存をクリックして",
            // キーのこともある。
            "Deleteを押して",
            "右矢印を押して",
            // メニューバーのこともある。
            "編集をクリックして",
            "click File",
            "press enter",
            "scroll down",
            "click",
        ] {
            assert_eq!(named_press(t), None, "{t}");
        }
    }
}
