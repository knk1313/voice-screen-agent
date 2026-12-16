//! 1つの返信の中で、画面を変えるコマンドのあとに続けて実行してよいコマンドと、
//! 画面が落ち着くのを待つ時間の決まり。ここが唯一の定義である。
//!
//! - `open`（Drive で操作する実行）が成功したあとは、新しいスクリーンショットを
//!   見ずに続けてよいコマンドだけを実行する。ほかは返信の残りごと捨てる
//! - キー入力（`press`、`type`）は、さらに2つが揃うときだけ続ける。`open` のあとで画面が
//!   変わったことを見たこと、いま最前面のアプリが開いたアプリ（URL ならブラウザー）であること。
//!   Return（`press return`、`type` の改行）は続けず、次のターンに回す
//! - コマンドが失敗したあとは、何も続けない

use std::time::Duration;

use vsa_types::{AppRef, Command};

/// 画面がこの時間、変わらず、かつ変化なしの取得が [`QUIET_GRABS`] 回続けば
/// 「落ち着いた」とみなす。
pub(crate) const QUIET: Duration = Duration::from_millis(600);

/// 落ち着いたとみなすのに要る、変化なしの取得の連続回数（取得が確認できるとき）。
pub(crate) const QUIET_GRABS: usize = 2;

/// `open` のあとの自動の待ちの上限。
pub(crate) const OPEN_SETTLE_MAX: Duration = Duration::from_secs(2);

/// 開いたアプリがすでに最前面のとき、最初の変化を待つ時間。
pub(crate) const FRONT_FIRST_WINDOW: Duration = Duration::from_millis(400);

/// 落ち着きの待ちの結果。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Settled {
    pub spent: Duration,
    /// 待ちの間に、変化したフレームを1枚でも見たか。
    pub saw_change: bool,
}

const BROWSER_BUNDLES: &[&str] = &[
    "com.apple.Safari",
    "com.apple.SafariTechnologyPreview",
    "com.google.Chrome",
    "com.google.Chrome.beta",
    "com.google.Chrome.canary",
    "org.mozilla.firefox",
    "com.microsoft.edgemac",
    "com.brave.Browser",
    "company.thebrowser.Browser",
    "com.vivaldi.Vivaldi",
    "com.operasoftware.Opera",
];

const BROWSER_NAMES: &[&str] = &[
    "safari", "chrome", "firefox", "edge", "brave", "arc", "vivaldi", "opera",
];

/// `open` のあとに、キー入力を続けてよいか。`Err` は、続けない理由（モデルに返す）。
/// `front` は最前面のアプリ名、`receiver` は入力の届き先。どちらも分からなければ続けない。
pub(crate) fn keys_after_open(
    opened: &str,
    saw_change: bool,
    front: Option<&str>,
    receiver: Option<&AppRef>,
) -> Result<(), String> {
    if !saw_change {
        return Err("the screen did not change after open (the app may still be launching)".into());
    }
    if vsa_types::url::is_web_url(opened) {
        let by_bundle = receiver
            .and_then(|r| r.bundle_id.as_deref())
            .is_some_and(|b| BROWSER_BUNDLES.contains(&b));
        let by_name = front
            .map(str::to_lowercase)
            .is_some_and(|f| BROWSER_NAMES.iter().any(|n| f.contains(n)));
        return if by_bundle || by_name {
            Ok(())
        } else {
            Err("the frontmost app is not a browser, or is unknown".into())
        };
    }
    let name = front.or_else(|| receiver.map(|r| r.name.as_str()));
    match name {
        // Finder を前面とみなしてよいのは、フォルダーやファイルを開いたときだけ。
        // アプリの起動に失敗して Finder が前に残った場合に、キーを Finder へ送らない。
        Some(f)
            if f.trim().eq_ignore_ascii_case("finder")
                && !opened
                    .trim()
                    .trim_end_matches(".app")
                    .eq_ignore_ascii_case("finder")
                && !looks_like_path(opened) =>
        {
            Err("the opened app is not the frontmost app".into())
        }
        Some(f) if crate::util::same_app(opened, f) => Ok(()),
        Some(_) => Err("the opened app is not the frontmost app".into()),
        None => Err("the frontmost app is unknown".into()),
    }
}

/// フォルダーやファイルのパスらしいか（`/`・`~` で始まる、または `/` を含む）。
fn looks_like_path(opened: &str) -> bool {
    let t = opened.trim();
    t.starts_with('/') || t.starts_with('~') || t.contains('/')
}

/// 続きに置かれたキー入力か（`press`、`type`）。
pub(crate) fn is_keyboard(next: &Command) -> bool {
    matches!(next, Command::Type { .. } | Command::Press { .. })
}

/// `press return`（`enter` も同じキー）か。
pub(crate) fn is_return_press(next: &Command) -> bool {
    next.is_combo(&["return"])
}

/// `type` のテキストのうち、最初の改行より前。改行がなければ `None`。
pub(crate) fn before_newline(text: &str) -> Option<&str> {
    text.find(['\n', '\r']).map(|i| &text[..i])
}

/// `wait` の早い返りのあと、返信の残りに置いてよいコマンド。
pub(crate) fn may_follow_idle_wait(next: &Command) -> bool {
    matches!(
        next,
        Command::Say { .. } | Command::Note { .. } | Command::Done { .. }
    )
}

/// `open` が成功したあと、同じ返信で続けてよいコマンドか。
///
/// 続けてよいのは、画面の位置や要素の番号に頼らないもの。キー入力（ショートカット、
/// 同じ欄への `type`、`press return`）、別の `open`、`wait`、`say`、`done` など。
/// 座標のクリックや `#N` の要素コマンド、`inspect`、表示のコマンドは、
/// 開いた先の画面を見てからでなければ書けないので続けない。
pub(crate) fn may_follow_open(next: &Command) -> bool {
    matches!(
        next,
        Command::Open { .. }
            | Command::Type { .. }
            | Command::Press { .. }
            | Command::Release(_)
            | Command::Wait { .. }
            | Command::Say { .. }
            | Command::Note { .. }
            | Command::Task(_)
            | Command::Done { .. }
    )
}

/// 成功した `open` のあとに、続きを制限するか。操作する Drive の実行だけ。
pub(crate) fn open_needs_look(prev: &Command, drive: bool, acts: bool) -> bool {
    drive && acts && matches!(prev, Command::Open { .. })
}

#[cfg(test)]
mod tests {

    #[test]
    fn finder_in_front_after_an_app_open_is_not_the_opened_app() {
        assert!(super::keys_after_open("Slack", true, Some("Finder"), None).is_err());
        assert!(super::keys_after_open("~/Downloads", true, Some("Finder"), None).is_ok());
        assert!(super::keys_after_open("Finder", true, Some("Finder"), None).is_ok());
    }
    use super::*;
    use vsa_types::{Point, Rect};

    fn p() -> Point {
        Point::new(1, 1)
    }

    #[test]
    fn chains_keyboard_open_wait_say_and_done_after_open() {
        for c in [
            Command::Open { name: "x".into() },
            Command::Type { text: "x".into() },
            Command::Wait { ms: 5 },
            Command::Say { text: "x".into() },
            Command::Done {
                summary: "x".into(),
            },
        ] {
            assert!(may_follow_open(&c), "{c:?}");
        }
    }

    #[test]
    fn stops_before_commands_that_need_a_fresh_look_after_open() {
        for c in [
            Command::Click {
                at: p(),
                button: vsa_types::MouseButton::Left,
                count: 1,
            },
            Command::Double { at: p() },
            Command::Drag { from: p(), to: p() },
            Command::Scroll {
                at: p(),
                dx: 0,
                dy: 1,
            },
            Command::Move { at: p() },
            Command::PressElement { id: 1 },
            Command::TypeElement {
                id: 1,
                text: "x".into(),
            },
            Command::FocusElement { id: 1 },
            Command::Inspect {
                rect: Rect {
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 1,
                },
            },
            Command::PointAt {
                at: p(),
                label: None,
            },
        ] {
            assert!(!may_follow_open(&c), "{c:?}");
        }
    }

    #[test]
    fn only_a_live_drive_open_limits_the_rest_of_the_reply() {
        let open = Command::Open { name: "x".into() };
        assert!(open_needs_look(&open, true, true));
        assert!(!open_needs_look(&open, false, true));
        assert!(!open_needs_look(&open, true, false));
        assert!(!open_needs_look(&Command::Wait { ms: 1 }, true, true));
    }

    fn app(name: &str, bundle: &str) -> AppRef {
        AppRef {
            pid: 1,
            name: name.to_owned(),
            bundle_id: Some(bundle.to_owned()),
        }
    }

    #[test]
    fn keys_after_open_need_a_seen_change_and_the_right_app_in_front() {
        let notes = Some("Notes");
        assert_eq!(keys_after_open("Notes", true, notes, None), Ok(()));
        assert!(keys_after_open("Notes", false, notes, None).is_err());
        assert!(keys_after_open("Notes", true, Some("Mail"), None).is_err());
        assert!(keys_after_open("Notes", true, None, None).is_err());
        let calendar = Some("Calendar (カレンダー)");
        assert_eq!(keys_after_open("Calendar", true, calendar, None), Ok(()));
        assert_eq!(keys_after_open("カレンダー", true, calendar, None), Ok(()));
        let receiver = app("Notes", "com.apple.Notes");
        assert_eq!(
            keys_after_open("Notes", true, None, Some(&receiver)),
            Ok(())
        );
    }

    #[test]
    fn keys_after_open_url_need_a_known_browser_in_front() {
        let url = "https://example.com";
        let chrome = app("Google Chrome", "com.google.Chrome");
        assert_eq!(keys_after_open(url, true, None, Some(&chrome)), Ok(()));
        assert_eq!(keys_after_open(url, true, Some("Safari"), None), Ok(()));
        assert!(keys_after_open(url, true, Some("Notes"), None).is_err());
        assert!(keys_after_open(url, true, None, None).is_err());
        assert!(keys_after_open(url, false, Some("Safari"), None).is_err());
    }

    #[test]
    fn the_text_before_the_first_newline_is_found() {
        assert_eq!(before_newline("q\n"), Some("q"));
        assert_eq!(before_newline("a\r\nb"), Some("a"));
        assert_eq!(before_newline("\n"), Some(""));
        assert_eq!(before_newline("plain"), None);
    }

    #[test]
    fn only_say_note_and_done_follow_an_idle_wait() {
        assert!(may_follow_idle_wait(&Command::Done {
            summary: "x".into()
        }));
        assert!(may_follow_idle_wait(&Command::Say { text: "x".into() }));
        assert!(!may_follow_idle_wait(&Command::Wait { ms: 1 }));
        assert!(!may_follow_idle_wait(&Command::Type { text: "x".into() }));
    }
}
