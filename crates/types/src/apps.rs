//! 話された名前から、アプリ・フォルダ・サイトを引く表。
//!
//! 「Chrome」「クローム」のように、話される名前とディスク上の名前（`Google Chrome.app`）が
//! 違うものと、アプリではなくサイトを指すもの（YouTube、GitHub）を並べる。即時コマンド
//! （モデルを呼ばずに開く）と、`open "名前"` の解決の両方が使う。
//!
//! 指すものが人によって分かれる名前は入れない。「カレンダー」「メール」「マップ」は、
//! Macのアプリのことも、ブラウザーで使うサービスのこともあるため、モデルに任せる。

/// 表が指すもの。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    /// ディスク上のアプリの名前（`.app` を除く）。
    App(&'static str),
    /// `open` が知っているフォルダの名前。
    Folder(&'static str),
    /// サイトのURL（https）。
    Site(&'static str),
}

impl Known {
    /// `open "..."` に渡す文字列。
    pub fn target(self) -> &'static str {
        match self {
            Self::App(s) | Self::Folder(s) | Self::Site(s) => s,
        }
    }
}

use Known::{App, Folder, Site};

/// 別名は、小文字で、空白を除いた形で書く（[`fold`]）。
const KNOWN: &[(Known, &[&str])] = &[
    (
        App("Google Chrome"),
        &["chrome", "googlechrome", "クローム", "グーグルクローム"],
    ),
    (App("Safari"), &["safari", "サファリ"]),
    (App("Firefox"), &["firefox", "ファイアフォックス"]),
    (App("Arc"), &["arc"]),
    (App("Finder"), &["finder", "ファインダー"]),
    (App("Notes"), &["notes", "メモ", "メモ帳"]),
    (App("Reminders"), &["reminders", "リマインダー"]),
    (
        App("System Settings"),
        &["systemsettings", "設定", "システム設定", "システム環境設定"],
    ),
    (App("Terminal"), &["terminal", "ターミナル"]),
    (App("TextEdit"), &["textedit", "テキストエディット"]),
    (App("Preview"), &["preview", "プレビュー"]),
    (App("Photos"), &["photos", "写真"]),
    (App("Music"), &["applemusic", "ミュージック"]),
    (App("Calculator"), &["calculator", "計算機", "電卓"]),
    (App("Messages"), &["messages", "メッセージ"]),
    (App("App Store"), &["appstore", "アップストア"]),
    (
        App("Activity Monitor"),
        &[
            "activitymonitor",
            "アクティビティモニタ",
            "アクティビティモニター",
        ],
    ),
    (App("Xcode"), &["xcode", "エックスコード"]),
    (
        App("Visual Studio Code"),
        &["vscode", "visualstudiocode", "ブイエスコード"],
    ),
    (App("Cursor"), &["cursor"]),
    (App("Slack"), &["slack", "スラック"]),
    (App("Discord"), &["discord", "ディスコード"]),
    (App("Notion"), &["notion", "ノーション"]),
    (App("Figma"), &["figma", "フィグマ"]),
    (App("LINE"), &["line", "ライン"]),
    (App("zoom.us"), &["zoom"]),
    (App("Claude"), &["claude", "クロード"]),
    (App("ChatGPT"), &["chatgpt", "チャットgpt"]),
    (App("Obsidian"), &["obsidian", "オブシディアン"]),
    (
        Folder("Downloads"),
        &[
            "ダウンロード",
            "ダウンロードフォルダ",
            "ダウンロードフォルダー",
        ],
    ),
    (
        Folder("Documents"),
        &["書類", "書類フォルダ", "書類フォルダー"],
    ),
    (
        Folder("Desktop"),
        &[
            "デスクトップ",
            "デスクトップフォルダ",
            "デスクトップフォルダー",
        ],
    ),
    (
        Folder("Applications"),
        &["アプリケーションフォルダ", "アプリケーションフォルダー"],
    ),
    (Site("https://www.google.com/"), &["google", "グーグル"]),
    (
        Site("https://www.youtube.com/"),
        &["youtube", "ユーチューブ"],
    ),
    (Site("https://mail.google.com/"), &["gmail", "ジーメール"]),
    (
        Site("https://calendar.google.com/"),
        &["googlecalendar", "googleカレンダー", "グーグルカレンダー"],
    ),
    (
        Site("https://drive.google.com/"),
        &["googledrive", "googleドライブ", "グーグルドライブ"],
    ),
    (Site("https://github.com/"), &["github", "ギットハブ"]),
];

/// アプリやフォルダのことも、いま見ている画面の中のもののこともある名前。
const ON_SCREEN_TOO: &[&str] = &[
    "設定",
    "メッセージ",
    "messages",
    "写真",
    "photos",
    "プレビュー",
    "preview",
    "ダウンロード",
    "書類",
];

/// 小文字にし、空白を除く。
fn fold(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `name` が指すもの。表になければ `None`。末尾の「アプリ」「のアプリ」は落として比べる。
pub fn known(name: &str) -> Option<Known> {
    let n = fold(name);
    let n = n
        .strip_suffix("アプリ")
        .map_or(n.as_str(), |s| s.strip_suffix('の').unwrap_or(s));
    KNOWN
        .iter()
        .find(|(_, aliases)| aliases.contains(&n))
        .map(|(k, _)| *k)
}

/// `open` に渡す `name` が、表にあるアプリ、フォルダ、サイトの入口か。
pub fn is_listed(name: &str) -> bool {
    known(name).is_some()
        || KNOWN
            .iter()
            .any(|(k, _)| k.target().eq_ignore_ascii_case(name))
}

/// 利用者の言葉の中の `name` が、画面を見なくても指すものがはっきりしているときの [`known`]。
/// 「設定を開いて」は、いま使っているアプリの設定のこともあるので `None`(「設定アプリ」なら
/// 受ける)。
pub fn spoken(name: &str) -> Option<Known> {
    if ON_SCREEN_TOO.contains(&fold(name).as_str()) {
        return None;
    }
    known(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoken_names_resolve_whatever_the_case_spacing_or_script() {
        for n in [
            "Chrome",
            "chrome",
            "Google Chrome",
            "クローム",
            "グーグル クローム",
            "Chromeアプリ",
            "Chromeのアプリ",
        ] {
            assert_eq!(known(n), Some(App("Google Chrome")), "{n}");
        }
        assert_eq!(known("VS Code"), Some(App("Visual Studio Code")));
        assert_eq!(known("設定"), Some(App("System Settings")));
        assert_eq!(known("ダウンロードフォルダ"), Some(Folder("Downloads")));
        assert_eq!(known("YouTube"), Some(Site("https://www.youtube.com/")));
    }

    #[test]
    fn names_that_mean_different_things_to_different_people_are_left_to_the_model() {
        for n in [
            "カレンダー",
            "メール",
            "マップ",
            "calendar",
            "mail",
            "",
            "アプリ",
            "Chromeの設定",
        ] {
            assert_eq!(known(n), None, "{n}");
        }
    }

    #[test]
    fn names_of_things_on_screen_are_clear_only_when_the_request_says_app_or_folder() {
        for n in ON_SCREEN_TOO {
            assert!(known(n).is_some(), "{n}: the opener still finds it");
            assert_eq!(spoken(n), None, "{n}");
        }
        assert_eq!(spoken("設定アプリ"), Some(App("System Settings")));
        assert_eq!(spoken("写真のアプリ"), Some(App("Photos")));
        assert_eq!(spoken("ダウンロードフォルダ"), Some(Folder("Downloads")));
        assert_eq!(spoken("Chrome"), Some(App("Google Chrome")));
    }

    #[test]
    fn the_table_is_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for (k, aliases) in KNOWN {
            if let Site(url) = k {
                assert_eq!(crate::url::check_web_url(url), Ok(()), "{url}");
            }
            for a in *aliases {
                assert_eq!(fold(a), *a, "written folded");
                assert!(seen.insert(*a), "{a} appears twice");
            }
        }
    }
}
