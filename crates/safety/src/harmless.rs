//! `Auto` で、判定モデルに尋ねなくても害がないとわかるコマンド。判定は1回に0.5〜1秒かかり、
//! 操作のたびに待つ。押したものの種類と名前だけで、送信も削除も支払いも起きないとわかる
//! ものは、尋ねずに通す。わからないものは、すべて通常の判定に回す。
//!
//! 届き先（ターミナル、認証の画面）と、押さえているキーの決まりは、このあとの `finalize` が
//! いつもどおり見る。

use vsa_types::{Assessment, Command, MouseButton, apps, url};

use crate::words::risky_word;

/// 判定元の名前。
pub(crate) const BACKEND: &str = "harmless";

/// 押しても、文字を打つ場所が変わるか、選択肢が開くだけの役割。
const FIELD_ROLES: &[&str] = &["textfield", "searchfield", "textarea", "combobox"];
const OPENS_CHOICES: &[&str] = &["popupbutton", "menubutton", "disclosuretriangle"];

/// ボタンの名前。全体が一致したときだけ使う。押しても、見ている場所が変わるだけのもの。
/// 再読み込みは、書きかけの入力が消えるので入れない。「閉じる」「いいえ」「進む」は、何が起きるかが
/// 画面によるので入れない。
const LOOKING_AROUND: &[&str] = &[
    "search",
    "find",
    "go back",
    "cancel",
    "today",
    "next month",
    "previous month",
    "next week",
    "previous week",
    "next day",
    "previous day",
    "zoom in",
    "zoom out",
    "show sidebar",
    "hide sidebar",
    "new tab",
    "検索",
    "キャンセル",
    "前に戻る",
    "今日",
    "次の月",
    "前の月",
    "翌月",
    "前月",
    "次の週",
    "前の週",
    "次の日",
    "前の日",
    "拡大",
    "縮小",
    "サイドバーを表示",
    "サイドバーを非表示",
    "新しいタブ",
];

/// `open` でモデルが使う、見るだけのページと、下書きを出すだけのページ。`?` か `#` か終わりが
/// 続くときだけ一致とみなす。ほかのURLは、開くだけで何かが起きるもの（登録解除のリンクなど）が
/// あるので、判定に回す。
const LOOK_ONLY_PAGES: &[&str] = &[
    "https://www.google.com/search",
    "https://www.google.com/maps/search/",
    "https://www.google.co.jp/search",
    "https://www.youtube.com/results",
    "https://www.amazon.co.jp/s",
    "https://www.amazon.com/s",
    "https://github.com/search",
    "https://www.bing.com/search",
    "https://calendar.google.com/calendar/render",
    "https://calendar.google.com/calendar/u/0/r",
];

/// 名前が長くて切られているかもしれないとみなす文字数（要素の説明は80文字で切られる）。
const CUT_NAME_CHARS: usize = 79;

fn allow(reason: &str) -> Assessment {
    let mut a = Assessment::allow();
    a.backend = BACKEND.to_owned();
    a.reason = reason.to_owned();
    a
}

/// `cmd` を尋ねずに通してよければ、その判定。`target` は、押す要素の役割と名前（名前がなければ
/// `None`）。
pub(crate) fn harmless(cmd: &Command, target: Option<(&str, Option<&str>)>) -> Option<Assessment> {
    match cmd {
        Command::Open { name } => opens_only(name).then(|| allow("only opens an app or a page")),
        Command::PressElement { .. }
        | Command::Click {
            button: MouseButton::Left,
            ..
        } => {
            let (role, name) = target?;
            only_looks(role, name).then(|| allow("only moves the caret, opens choices or looks"))
        }
        _ => None,
    }
}

fn opens_only(name: &str) -> bool {
    apps::is_listed(name)
        || LOOK_ONLY_PAGES.iter().any(|p| {
            // `btnI` は、検索結果ではなく最初のサイトに移る。
            url::is_web_url(name)
                && !name.to_ascii_lowercase().contains("btni")
                && name
                    .strip_prefix(p)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['?', '#']))
        })
}

fn only_looks(role: &str, name: Option<&str>) -> bool {
    if FIELD_ROLES.contains(&role) {
        return true;
    }
    let Some(name) = name.filter(|n| n.chars().count() < CUT_NAME_CHARS) else {
        return false;
    };
    if risky_word(name).is_some() {
        return false;
    }
    let plain = name.trim().to_lowercase();
    OPENS_CHOICES.contains(&role) || role == "button" && LOOKING_AROUND.contains(&plain.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(role: &str, name: Option<&str>) -> bool {
        harmless(&Command::PressElement { id: 1 }, Some((role, name))).is_some()
    }

    fn open(name: &str) -> bool {
        harmless(&Command::Open { name: name.into() }, None).is_some()
    }

    #[test]
    fn fields_menus_and_looking_around_need_no_judge() {
        for (role, name) in [
            ("textfield", Some("Title")),
            ("textfield", None),
            ("textarea", Some("Message")),
            ("popupbutton", Some("Repeat")),
            ("menubutton", Some("More")),
            ("button", Some("Search")),
            ("button", Some("キャンセル")),
            ("button", Some("次の月")),
        ] {
            assert!(press(role, name), "{role} {name:?}");
        }
    }

    #[test]
    fn anything_that_may_commit_goes_to_the_judge() {
        for (role, name) in [
            ("button", Some("OK")),
            ("button", Some("いいえ")),
            ("button", Some("Close")),
            ("button", Some("次に進む")),
            ("button", Some("解約 / Cancel")),
            ("button", Some("注文をCancelする")),
            ("button", Some("Save")),
            ("button", Some("続ける")),
            ("button", Some("Send")),
            ("button", None),
            ("button", Some("Search and replace all")),
            ("popupbutton", Some("Delete")),
            ("popupbutton", None),
            ("link", Some("Search")),
            ("menuitem", Some("検索")),
            ("checkbox", Some("Today")),
            ("radiobutton", Some("Public")),
        ] {
            assert!(!press(role, name), "{role} {name:?}");
        }
        let long = "a".repeat(CUT_NAME_CHARS);
        assert!(!press("menubutton", Some(&long)), "the name may be cut");
        let cmd = Command::PressElement { id: 1 };
        assert!(harmless(&cmd, None).is_none(), "an unknown target");
        let right = Command::Click {
            at: vsa_types::Point::new(1, 1),
            button: MouseButton::Right,
            count: 1,
        };
        assert!(harmless(&right, Some(("textfield", None))).is_none());
    }

    #[test]
    fn known_apps_and_search_pages_open_without_a_judge() {
        for ok in [
            "Slack",
            "クローム",
            "Downloads",
            "YouTube",
            "https://www.youtube.com/",
            "https://www.google.com/search?q=%E5%A4%A9%E6%B0%97",
            "https://calendar.google.com/calendar/render?action=TEMPLATE&text=a",
        ] {
            assert!(open(ok), "{ok}");
        }
        for judged in [
            "Some Installer",
            "~/Downloads/x",
            "https://example.com/unsubscribe?id=1",
            "https://www.google.com/searchx",
            "https://www.google.com/search?q=a&btnI=1",
            "https://duckduckgo.com/?q=!ducky+a",
            "https://www.google.com.evil.example/search?q=a",
            "https://www.google.com/url?q=https://evil.example",
            "http://www.google.com/search?q=a",
        ] {
            assert!(!open(judged), "{judged}");
        }
    }
}
