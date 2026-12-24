//! 日本語の即時コマンド。
//!
//! ```text
//! <アプリ・フォルダ・サイト>を開いて      下に(少し|たくさん|N回)スクロールして
//! 次の|前のタブ                          拡大して | 縮小して
//! 新しいタブを開いて | タブを閉じて      もう一回 | もっと | もう少し（スクロールのあと）
//! 最小化して | 全画面にして             一番下まで|一番上までスクロールして
//! <キー>を押して                         クリックして | ダブルクリックして | 右クリックして
//! 「<文>」と入力して                     コピーして | 貼り付けて | 元に戻して | 全部選択して
//! Googleで<語>を検索して | <語>をググって（[`super::search`]）
//! ```
//!
//! 文のすべてがこの形のときだけ一致する。開くものは [`vsa_types::apps`] の表にある名前だけで、
//! 「メニューを開いて」のような画面への指示はモデルに回す。「保存して」「送信して」「戻って」は、
//! 画面のボタンを指すことがあるため、ここには入れない。

use vsa_types::apps::{Known, spoken};
use vsa_types::{Key, MouseButton};

use super::{
    Intent, LastScroll, MAX_NOTCHES, NOTCH_PX, Repeat, chord, press_intent, repeat_of, search,
};
use crate::keys::normalize_key;
use crate::parse::MAX_TYPE_CHARS;

const FILLERS: &[&str] = &["えーっと", "えっと", "えーと"];
/// 読点が続くときだけ、つなぎの言葉とみなす。「あのタブを閉じて」の「あの」は、
/// どのタブかを指している。
const FILLERS_BEFORE_COMMA: &[&str] = &["あの", "じゃあ", "では"];
const POLITE_TAILS: &[&str] = &[
    "お願いします",
    "お願い",
    "ください",
    "下さい",
    "くれる",
    "もらえる",
    "ね",
    "よ",
];
const OPEN_VERBS: &[&str] = &[
    "開いて",
    "ひらいて",
    "開く",
    "起動して",
    "起動",
    "立ち上げて",
];
const PRESS_VERBS: &[&str] = &["押して", "おして"];
const TYPE_VERBS: &[&str] = &["入力して", "打って", "打ち込んで", "書いて", "タイプして"];

const KEY_WORDS: &[(&str, &str)] = &[
    ("コマンド", "cmd"),
    ("シフト", "shift"),
    ("オプション", "option"),
    ("コントロール", "control"),
    ("エンター", "return"),
    ("リターン", "return"),
    ("改行", "return"),
    ("エスケープ", "escape"),
    ("スペース", "space"),
    ("タブ", "tab"),
    ("デリート", "delete"),
    ("バックスペース", "delete"),
    ("上矢印", "up"),
    ("下矢印", "down"),
    ("左矢印", "left"),
    ("右矢印", "right"),
];

/// 「キー」と言わなくても、キーのこととわかるもの。
const CLEAR_KEYS: &[&str] = &["return", "escape", "space"];

fn strip_any<'a>(s: &'a str, tails: &[&str]) -> Option<&'a str> {
    tails.iter().find_map(|t| s.strip_suffix(t))
}

/// 前のつなぎの言葉と、末尾の句点・丁寧な言い方を落とす。
pub(super) fn tidy(text: &str) -> &str {
    const MARKS: &[char] = &['。', '、', '．', '.', '!', '！', '?', '？', ' ', '\u{3000}'];
    let mut s = text.trim_matches(MARKS);
    while let Some(rest) = FILLERS.iter().find_map(|f| s.strip_prefix(f)).or_else(|| {
        FILLERS_BEFORE_COMMA.iter().find_map(|f| {
            s.strip_prefix(f)
                .filter(|r| r.trim_start().starts_with(['、', ',']))
        })
    }) {
        s = rest.trim_start_matches(MARKS);
    }
    while let Some(rest) = strip_any(s, POLITE_TAILS) {
        s = rest.trim_end_matches(MARKS);
    }
    s
}

/// `text` が求める即時コマンド。
pub(super) fn match_intent(text: &str, last: Option<LastScroll>, now: f64) -> Option<Intent> {
    let s = tidy(text);
    if let Some(intent) = type_intent(s).or_else(|| search::ja(s)) {
        return Some(intent);
    }
    // ここから先の形に、意味のある空白はない（音声認識が数字の前などに入れる）。
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let s = compact.as_str();
    fixed_intent(s)
        .or_else(|| open_intent(s))
        .or_else(|| scroll_intent(s))
        .or_else(|| key_intent(s))
        .or_else(|| repeat_of(repeat_word(s)?, last, now))
}

/// 「Chromeを開いて、…」のように、先に開くものがはっきりしている指示の、開く先。
///
/// 続きがあるときだけ返す（それだけの指示は [`match_intent`] が受ける）。「開いている」
/// 「開いてある」のような状態の言い方と取り違えないよう、すぐあとが、ひらがなのときは
/// 「から」だけを認める。
pub(super) fn head_open(text: &str) -> Option<&'static str> {
    let text = text.trim();
    let (at, verb) = ["開いて", "ひらいて", "起動して", "立ち上げて"]
        .iter()
        .filter_map(|v| text.find(v).map(|i| (i, *v)))
        .min()?;
    let rest = text.get(at + verb.len()..)?;
    let next = rest.chars().next()?;
    let hiragana = ('\u{3041}'..='\u{309F}').contains(&next);
    if hiragana && !rest.starts_with("から") || rest.starts_with(['無', '居', '有']) {
        return None;
    }
    let after = rest
        .trim_start_matches("から")
        .trim_matches(|c: char| c.is_whitespace() || "、。,.!！".contains(c));
    let corrected = ["じゃなく", "ではなく", "でなく"]
        .iter()
        .any(|w| after.starts_with(w));
    if after.is_empty() || corrected {
        return None;
    }
    let name = tidy(text.get(..at)?);
    super::head_target(name.strip_suffix('を').unwrap_or(name))
}

fn open_intent(s: &str) -> Option<Intent> {
    let name = strip_any(s, OPEN_VERBS)?;
    let name = name.strip_suffix('を').unwrap_or(name);
    Some(Intent::Open {
        name: match spoken(name)? {
            // 同じ名前のアプリがあれば、そちらを開く。URLにするのは、開く側に任せる。
            Known::Site(_) => name.to_owned(),
            k => k.target().to_owned(),
        },
    })
}

/// 「」か『』で囲まれた文だけを、そのまま打つ。囲みがない文は、どこまでが打つ文かを
/// 決められないのでモデルに回す。
fn type_intent(s: &str) -> Option<Intent> {
    let quoted = strip_any(s, TYPE_VERBS)?
        .trim_end()
        .strip_suffix(['と', 'を'])?;
    let quoted = quoted.trim_end();
    let body = quoted
        .strip_prefix('「')
        .and_then(|b| b.strip_suffix('」'))
        .or_else(|| quoted.strip_prefix('『')?.strip_suffix('』'))?;
    let plain = !body.is_empty()
        && body.chars().count() <= MAX_TYPE_CHARS
        && !body
            .chars()
            .any(|c| c.is_control() || "「」『』".contains(c));
    plain.then(|| Intent::Type {
        text: body.to_owned(),
    })
}

fn fixed_intent(s: &str) -> Option<Intent> {
    let press = |names: &[&str]| {
        Some(Intent::Press {
            keys: chord(names)?,
        })
    };
    let bare = s
        .strip_suffix("して")
        .or_else(|| strip_any(s, &["に移動", "へ移動", "に切り替えて", "に行って"]))
        .unwrap_or(s);
    let bare = strip_any(bare, &["に移動", "へ移動"]).unwrap_or(bare);
    match bare {
        "次のタブ" => return press(&["control", "tab"]),
        "前のタブ" | "一つ前のタブ" | "1つ前のタブ" => {
            return press(&["control", "shift", "tab"]);
        }
        "拡大" | "ズームイン" => return press(&["cmd", "="]),
        "縮小" | "ズームアウト" => return press(&["cmd", "-"]),
        "コピー" => return press(&["cmd", "c"]),
        "ペースト" => return press(&["cmd", "v"]),
        "全選択" | "すべて選択" | "全部選択" | "全て選択" => {
            return press(&["cmd", "a"]);
        }
        "リロード" | "再読み込み" | "ページを更新" | "ページを再読み込み" =>
        {
            return press(&["cmd", "r"]);
        }
        _ => {}
    }
    match s {
        "貼り付けて" | "貼って" => return press(&["cmd", "v"]),
        "元に戻して" => return press(&["cmd", "z"]),
        "新しいタブを開いて" | "新しいタブ" | "新規タブ" | "新規タブを開いて" =>
        {
            return press(&["cmd", "t"]);
        }
        "タブを閉じて" | "このタブを閉じて" => return press(&["cmd", "w"]),
        "閉じたタブを開いて" | "閉じたタブを開き直して" | "閉じたタブを戻して" =>
        {
            return press(&["cmd", "shift", "t"]);
        }
        "最小化して" | "ウィンドウを最小化して" | "ウインドウを最小化して" =>
        {
            return press(&["cmd", "m"]);
        }
        "全画面にして"
        | "フルスクリーンにして"
        | "全画面を解除して"
        | "フルスクリーンを解除して" => {
            return press(&["control", "cmd", "f"]);
        }
        "一番下までスクロールして"
        | "一番下に行って"
        | "一番下まで行って"
        | "ページの一番下に行って" => {
            return press(&["end"]);
        }
        "一番上までスクロールして"
        | "一番上に行って"
        | "一番上まで行って"
        | "一番上に戻って"
        | "ページの一番上に行って"
        | "ページの一番上に戻って" => {
            return press(&["home"]);
        }
        _ => {}
    }
    let (button, count) = match bare {
        "クリック" | "ここをクリック" | "これをクリック" | "そこをクリック" => {
            (MouseButton::Left, 1)
        }
        "ダブルクリック" => (MouseButton::Left, 2),
        "右クリック" => (MouseButton::Right, 1),
        _ => return None,
    };
    Some(Intent::Click { button, count })
}

/// 量の言葉をノッチの数にする。空なら既定の量。
fn notches(amount: &str) -> Option<i32> {
    match amount {
        "" | "もっと" => return Some(super::DEFAULT_NOTCHES),
        "少し" | "ちょっと" | "少しだけ" | "ちょっとだけ" | "もう少し" | "もうちょっと" =>
        {
            return Some(1);
        }
        "たくさん" | "いっぱい" | "大きく" | "かなり" | "一気に" => {
            return Some(8);
        }
        _ => {}
    }
    let digits = amount.strip_suffix('回')?;
    let digits: String = digits
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from_digit(u32::from(c) - u32::from('０'), 10).unwrap_or(c),
            c => c,
        })
        .collect();
    if digits.is_empty() || digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i32 = digits.parse().ok()?;
    (1..=MAX_NOTCHES).contains(&n).then_some(n)
}

/// 「(量)下に(量)スクロール(して)」。
fn scroll_intent(s: &str) -> Option<Intent> {
    let body = s
        .strip_suffix("して")
        .unwrap_or(s)
        .strip_suffix("スクロール")?;
    let (at, len, sign) = [("下に", 1), ("下へ", 1), ("上に", -1), ("上へ", -1)]
        .iter()
        .find_map(|(w, sign)| body.find(w).map(|i| (i, w.len(), *sign)))?;
    let (before, after) = (body.get(..at)?, body.get(at + len..)?);
    let amount = match (before, after) {
        (b, "") => b,
        ("", a) => a,
        ("もっと" | "もう", a) => a,
        _ => return None,
    };
    Some(Intent::Scroll {
        dx: 0,
        dy: sign * notches(amount)? * NOTCH_PX,
    })
}

/// 「コマンド C を押して」「エンターキーを押して」「cmd+shift+T を押して」。
fn key_intent(s: &str) -> Option<Intent> {
    let named = strip_any(s, PRESS_VERBS)?;
    let named = named.strip_suffix('を').unwrap_or(named);
    let (named, says_key) = match named.strip_suffix("キー") {
        Some(n) => (n, true),
        None => (named, false),
    };
    // 「Deleteを押して」「右矢印を押して」は、画面のボタンのこともある。「キー」と言わない
    // 1つのキーは、まぎれないものだけを受ける。
    let clear = |i: &Intent| {
        says_key
            || matches!(i, Intent::Press { keys }
                if keys.len() > 1 || keys.iter().all(|k| CLEAR_KEYS.contains(&k.name())))
    };
    if named.is_ascii() {
        return press_intent(named).filter(clear);
    }
    let mut rest = named;
    let mut keys: Vec<Key> = Vec::new();
    while !rest.is_empty() {
        rest = rest.trim_start_matches(['+', '＋', 'と', '・']);
        let (key, len) = KEY_WORDS
            .iter()
            .find(|(w, _)| rest.starts_with(w))
            .map(|(w, k)| (*k, w.len()))
            .or_else(|| {
                let c = rest.chars().next().filter(char::is_ascii_alphanumeric)?;
                rest.get(..c.len_utf8()).map(|k| (k, c.len_utf8()))
            })?;
        keys.push(normalize_key(key)?);
        rest = rest.get(len..)?;
    }
    // 修飾キーは、最後の1つを除くすべて。「A B を押して」のような並びは受けない。
    let (last, mods) = keys.split_last()?;
    (!last.is_modifier() && mods.iter().all(Key::is_modifier))
        .then_some(Intent::Press { keys })
        .filter(clear)
}

/// 「`name`キーを押して」が、1つのキーか組み合わせになるか。
pub(super) fn is_key_name(name: &str) -> bool {
    key_intent(&format!("{name}キーを押して")).is_some()
}

fn repeat_word(s: &str) -> Option<Repeat> {
    let s = s.strip_suffix("スクロールして").unwrap_or(s);
    match s {
        "もう一回" | "もう1回" | "もう一度" | "もっと" => Some(Repeat::Full),
        "もう少し" | "もうちょっと" | "もう少しだけ" | "もうちょっとだけ" => {
            Some(Repeat::Half)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Intent, LastScroll, head_open, match_intent};
    use vsa_types::{Key, MouseButton};

    fn m(text: &str) -> Option<Intent> {
        match_intent(text, None, 0.0)
    }

    fn pressed(text: &str) -> Option<String> {
        match m(text)? {
            Intent::Press { keys } => {
                Some(keys.iter().map(Key::name).collect::<Vec<_>>().join("+"))
            }
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn opening_a_known_name_needs_no_model() {
        for (t, want) in [
            ("Chromeを開いて", "Google Chrome"),
            ("クロームを開いてください。", "Google Chrome"),
            ("えっと、Slack を起動して", "Slack"),
            ("システム設定開いて", "System Settings"),
            ("設定アプリを開いて", "System Settings"),
            ("VS Codeを立ち上げて", "Visual Studio Code"),
            ("ダウンロードフォルダを開いてくれる？", "Downloads"),
            ("YouTubeを開いて", "YouTube"),
            ("Google カレンダーを開いて。", "Googleカレンダー"),
            ("あの、Slackを開いて", "Slack"),
        ] {
            assert_eq!(m(t), Some(Intent::Open { name: want.into() }), "{t}");
        }
    }

    #[test]
    fn requests_about_the_screen_go_to_the_model() {
        for t in [
            "メニューを開いて",
            "カレンダーを開いて",
            "Chromeの設定を開いて",
            "Chromeを開いて東京の天気を調べて",
            "Chromeで開いて",
            "最初のメールを開いて",
            "開いて",
            "保存して",
            "送信して",
            "戻って",
            "閉じて",
            "この画像を拡大して",
            "送信ボタンをクリックして",
            "この文をコピーして",
            "3つ目のタブ",
            "スクロールして",
            "下に31回スクロールして",
            "下に0回スクロールして",
            "下にあるボタンを押して",
            "送信を押して",
            "Deleteを押して",
            "Homeを押して",
            "1を押して",
            "右矢印を押して",
            "タブを押して",
            "あそこをクリックして",
            "画面右上のそこをクリックして",
            "メールを送信してからここをクリックして",
            "ログインボタンじゃなくてここをクリックして",
            "あのタブを閉じて",
            "あの写真を開いて",
            "あのメモを開いて",
            "設定を開いて",
            "メッセージを開いて",
            "プレビューを開いて",
            "続けて",
            "コマンドを押して",
            "AとBを押して",
            "こんにちはと入力して",
            "検索欄に「東京」と入力して",
            "「東京」と「大阪」と入力して",
            "「」と入力して",
            "ください",
            "えっと",
            "。",
        ] {
            assert_eq!(m(t), None, "{t}");
        }
    }

    #[test]
    fn scrolling_takes_a_direction_and_an_amount_in_either_order() {
        for (t, dy) in [
            ("下にスクロールして", 360),
            ("下にスクロール", 360),
            ("上へスクロールしてください", -360),
            ("少し下にスクロールして", 120),
            ("下に少しスクロールして", 120),
            ("ちょっと上にスクロールして。", -120),
            ("もっと下にスクロールして", 360),
            ("下にたくさんスクロールして", 960),
            ("下に 5回スクロールして", 600),
            ("上に３回スクロールして", -360),
        ] {
            assert_eq!(m(t), Some(Intent::Scroll { dx: 0, dy }), "{t}");
        }
    }

    #[test]
    fn keys_tabs_and_editing_words_map_to_one_chord() {
        for (t, want) in [
            ("次のタブ", "control+tab"),
            ("次のタブに移動して", "control+tab"),
            ("次のタブに切り替えて", "control+tab"),
            ("前のタブに行って", "control+shift+tab"),
            ("新しいタブを開いて", "cmd+t"),
            ("タブを閉じて", "cmd+w"),
            ("閉じたタブを開いて", "cmd+shift+t"),
            ("最小化して", "cmd+m"),
            ("全画面にしてください", "control+cmd+f"),
            ("一番下までスクロールして", "end"),
            ("一番上に戻って。", "home"),
            ("拡大して", "cmd+="),
            ("縮小", "cmd+-"),
            ("コピーして", "cmd+c"),
            ("貼り付けて", "cmd+v"),
            ("ペーストして", "cmd+v"),
            ("元に戻して", "cmd+z"),
            ("全部選択して", "cmd+a"),
            ("リロードして", "cmd+r"),
            ("エンターを押して", "return"),
            ("エスケープキーを押して", "escape"),
            ("Enterを押して", "return"),
            ("deleteキーを押して", "delete"),
            ("右矢印キーを押して", "right"),
            ("コマンドCを押して", "cmd+c"),
            ("コマンド シフト T を押して", "cmd+shift+t"),
            ("コマンドとSを押して", "cmd+s"),
            ("cmd+shift+T を押して", "cmd+shift+t"),
        ] {
            assert_eq!(pressed(t).as_deref(), Some(want), "{t}");
        }
    }

    #[test]
    fn clicks_and_quoted_text() {
        let c = |button, count| Some(Intent::Click { button, count });
        assert_eq!(m("クリックして"), c(MouseButton::Left, 1));
        assert_eq!(m("ここをクリックして"), c(MouseButton::Left, 1));
        assert_eq!(m("ダブルクリック"), c(MouseButton::Left, 2));
        assert_eq!(m("右クリックして"), c(MouseButton::Right, 1));
        assert_eq!(
            m("「お疲れ さまです。」と入力して"),
            Some(Intent::Type {
                text: "お疲れ さまです。".into()
            })
        );
    }

    #[test]
    fn repeats_need_a_recent_scroll() {
        let last = Some(LastScroll {
            t: 10.0,
            dx: 0,
            dy: 360,
        });
        let repeat = |half| {
            Some(Intent::Repeat {
                dx: 0,
                dy: 360,
                half,
            })
        };
        assert_eq!(match_intent("もう一回", last, 12.0), repeat(false));
        assert_eq!(match_intent("もっと。", last, 12.0), repeat(false));
        assert_eq!(match_intent("もう少し", last, 12.0), repeat(true));
        assert_eq!(match_intent("もう一回", last, 26.0), None);
        assert_eq!(m("もう一回"), None);
    }

    #[test]
    fn a_request_that_starts_by_opening_something_known_names_it() {
        for (t, want) in [
            ("Chromeを開いて、東京の天気を調べて", "Google Chrome"),
            ("Chromeを開いてから天気を調べて", "Google Chrome"),
            (
                "えっと、クロームを開いて東京の天気を調べて",
                "Google Chrome",
            ),
            ("メモを開いて。新しいメモに買い物リストを書いて", "Notes"),
            ("open Chrome and search for cats", "Google Chrome"),
            ("open Chrome and search for 東京", "Google Chrome"),
            ("Please open Safari, then go to the news", "Safari"),
        ] {
            assert_eq!(head_open(t), Some(want), "{t}");
        }
        for t in [
            "Chromeを開いて",
            "Chromeを開いて。",
            "Chromeを開いているタブを閉じて",
            "Chromeを開いてあるか確かめて",
            "Chromeを開いて無いか確かめて",
            "Chromeを開いて居るか見て",
            "Chromeを開いて、じゃなくてSafariで調べて",
            "あの写真を開いて、明るくして",
            "設定を開いて、通知をオフにして",
            "open messages and reply to Anna",
            "Chromeで新しいタブを開いて、天気を調べて",
            "YouTubeを開いて、猫の動画を探して",
            "最初のメールを開いて、返信して",
            "天気を調べてChromeを開いて、読み上げて",
            "open the menu and pick the first item",
            "open Safari",
            "",
        ] {
            assert_eq!(head_open(t), None, "{t}");
        }
    }
}
