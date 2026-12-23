//! サイトを名指しした検索の即時コマンド。検索結果のURLを組み立てて、`open` に渡す。
//!
//! ```text
//! <サイト>で<語>を検索して | <語>をググって | YouTubeで<語>を探して
//! search <site> for <query> | google <query>
//! ```
//!
//! サイトを名指ししない「〜を検索して」は、いまのアプリの中の検索のことがあるので受けない。
//! 続きのある指示、画面や前の話を指す語、言い直しもモデルに回す。

use vsa_types::apps::known;
use vsa_types::text::is_hidden_or_control;
use vsa_types::url::MAX_URL_CHARS;

use super::Intent;

#[derive(Clone, Copy, PartialEq)]
enum Engine {
    Google,
    YouTube,
    Amazon,
    GitHub,
    Maps,
}

impl Engine {
    const ALL: [Self; 5] = [
        Self::Google,
        Self::YouTube,
        Self::Amazon,
        Self::GitHub,
        Self::Maps,
    ];

    /// 検索語を後ろに足すと、検索結果になるURL。
    fn base(self) -> &'static str {
        match self {
            Self::Google => "https://www.google.com/search?q=",
            Self::YouTube => "https://www.youtube.com/results?search_query=",
            Self::Amazon => "https://www.amazon.co.jp/s?k=",
            Self::GitHub => "https://github.com/search?q=",
            Self::Maps => "https://www.google.com/maps/search/?api=1&query=",
        }
    }
}

/// `name` が、このモジュールが組み立てる検索結果のURLなら true。
pub fn is_search_url(name: &str) -> bool {
    Engine::ALL.iter().any(|e| name.starts_with(e.base()))
}

/// 日本語のサイトの呼び方。小文字で、空白を除いた形で書く。長いものを先に並べる。
const JA_SITES: &[(&str, Engine)] = &[
    ("googleマップ", Engine::Maps),
    ("グーグルマップ", Engine::Maps),
    ("google", Engine::Google),
    ("グーグル", Engine::Google),
    ("youtube", Engine::YouTube),
    ("ユーチューブ", Engine::YouTube),
    ("amazon", Engine::Amazon),
    ("アマゾン", Engine::Amazon),
    ("github", Engine::GitHub),
    ("ギットハブ", Engine::GitHub),
    ("インターネット", Engine::Google),
    ("ネット", Engine::Google),
    ("ウェブ", Engine::Google),
    ("web", Engine::Google),
];

const JA_SEARCH: &[&str] = &["を検索して", "を検索する", "を検索"];
const JA_LOOK_FOR: &[&str] = &["を探して", "をさがして"];
const JA_GOOGLE_IT: &[&str] = &["をググって", "をぐぐって", "をググる"];

/// 検索語に含まれていると、画面や前の話を指すか、言い直しか、続きのある指示とみなす。
const JA_NOT_LITERAL: &[&str] = &[
    "この",
    "その",
    "あの",
    "これ",
    "それ",
    "あれ",
    "ここ",
    "そこ",
    "こいつ",
    "そいつ",
    "さっき",
    "先ほど",
    "例の",
    "自分の",
    "私の",
    "わたしの",
    "僕の",
    "俺の",
    "うちの",
    "前に",
    "昨日",
    "検索結果",
    "今の",
    "いまの",
    "同じ",
    "選択",
    "コピーした",
    "クリップボード",
    "画面",
    "上記",
    "下記",
    "じゃなく",
    "ではなく",
    "でなく",
    "して",
    "てから",
    "ってから",
    "開いて",
    "閉じて",
    "調べて",
    "検索し",
    "ググっ",
    "。",
    "、",
];

/// `s` の先頭が `pat`（小文字）なら、その後ろ。大文字と小文字、`s` の側の空白は無視する。
fn after<'a>(s: &'a str, pat: &str) -> Option<&'a str> {
    let mut want = pat.chars();
    let mut next = want.next();
    for (i, c) in s.char_indices() {
        let Some(w) = next else {
            return s.get(i..);
        };
        if c.is_whitespace() {
            continue;
        }
        if !c.to_lowercase().eq([w]) {
            return None;
        }
        next = want.next();
    }
    next.is_none().then_some("")
}

/// `s` の末尾が `pat` なら、その前。`s` の側の空白は無視する。
fn before<'a>(s: &'a str, pat: &str) -> Option<&'a str> {
    let mut want = pat.chars().rev().peekable();
    for (i, c) in s.char_indices().rev() {
        if c.is_whitespace() {
            continue;
        }
        if want.next() != Some(c) {
            return None;
        }
        if want.peek().is_none() {
            return s.get(..i);
        }
    }
    None
}

fn site_and_rest(s: &str) -> Option<(Engine, &str)> {
    JA_SITES.iter().find_map(|(name, engine)| {
        let rest = after(after(s, name)?, "で")?;
        Some((*engine, rest))
    })
}

/// 「Chromeで猫をググって」の「Chromeで」のように、アプリやサイトを指定しているか。
fn names_a_place(query: &str) -> bool {
    query
        .split_once('で')
        .is_some_and(|(head, _)| known(head).is_some())
}

/// `s`（前後の丁寧な言い方を落とした文）が、日本語の検索の指示なら、その `open`。
pub(super) fn ja(s: &str) -> Option<Intent> {
    let google_it = JA_GOOGLE_IT.iter().find_map(|v| before(s, v));
    let (engine, query) = match google_it {
        Some(head) => match site_and_rest(head) {
            Some((Engine::Google, query)) => (Engine::Google, query),
            Some(_) => return None,
            None if names_a_place(head) => return None,
            None => (Engine::Google, head),
        },
        None => {
            let (engine, rest) = site_and_rest(s)?;
            let look_for: &[&str] = if engine == Engine::YouTube {
                JA_LOOK_FOR
            } else {
                &[]
            };
            let query = JA_SEARCH
                .iter()
                .chain(look_for)
                .find_map(|v| before(rest, v))?;
            (engine, query)
        }
    };
    let query = query.trim_start_matches(|c: char| c.is_whitespace() || "、,".contains(c));
    let query = query.trim();
    if JA_NOT_LITERAL.iter().any(|w| query.contains(w)) {
        return None;
    }
    let unquoted = query
        .strip_prefix('「')
        .and_then(|q| q.strip_suffix('」'))
        .unwrap_or(query);
    // 「「猫」と「犬」」のように、囲みが残るもの。
    if unquoted.contains(['「', '」']) {
        return None;
    }
    open_search(engine, unquoted.trim())
}

const EN_SITES: &[(&str, Engine)] = &[
    ("google maps", Engine::Maps),
    ("google", Engine::Google),
    ("the web", Engine::Google),
    ("youtube", Engine::YouTube),
    ("amazon", Engine::Amazon),
    ("github", Engine::GitHub),
];

/// "google drive" のように、検索ではなく製品の名前になる、"google" の次の語。
const GOOGLE_PRODUCTS: &[&str] = &[
    "account",
    "calendar",
    "chat",
    "chrome",
    "doc",
    "docs",
    "drive",
    "earth",
    "keep",
    "mail",
    "map",
    "maps",
    "meet",
    "news",
    "photos",
    "search",
    "sheet",
    "sheets",
    "slides",
    "translate",
    "workspace",
];

/// 検索語に含まれていると、画面や前の話を指すか、言い直しか、続きのある指示とみなす語。
const EN_NOT_LITERAL: &[&str] = &[
    "and",
    "then",
    "this",
    "that",
    "these",
    "those",
    "it",
    "them",
    "him",
    "her",
    "me",
    "my",
    "here",
    "there",
    "selected",
    "selection",
    "clipboard",
    "screen",
    "above",
    "instead",
    "tab",
    "window",
    "safari",
    "chrome",
];

/// `s`（丁寧な言い方を落とした文）が、英語の検索の指示なら、その `open`。
pub(super) fn en(s: &str) -> Option<Intent> {
    let words: Vec<&str> = s.split_whitespace().collect();
    let is = |w: Option<&&str>, want: &str| w.is_some_and(|w| w.eq_ignore_ascii_case(want));
    let (engine, query) = if is(words.first(), "search") {
        EN_SITES.iter().find_map(|(site, engine)| {
            let n = site.split(' ').count();
            let named = words.get(1..=n)?.join(" ").eq_ignore_ascii_case(site);
            (named && is(words.get(n + 1), "for"))
                .then(|| Some((*engine, words.get(n + 2..)?)))
                .flatten()
        })?
    } else if is(words.first(), "google") {
        let query = words.get(1..)?;
        let product = query
            .first()
            .is_some_and(|w| GOOGLE_PRODUCTS.contains(&w.to_ascii_lowercase().as_str()));
        // 「Google で猫を調べて」のような、日本語の形に合わなかった文を検索しない。
        if product || !query.iter().all(|w| w.is_ascii()) {
            return None;
        }
        (Engine::Google, query)
    } else {
        return None;
    };
    let refers = query.iter().any(|w| {
        w.ends_with([',', ';']) || EN_NOT_LITERAL.contains(&w.to_ascii_lowercase().as_str())
    });
    if refers {
        return None;
    }
    let query = query.join(" ");
    let query = super::quoted_body(&query).unwrap_or(&query);
    open_search(engine, query.trim())
}

/// `query` を検索する `open`。空、制御文字や不可視文字がある、URLが長すぎるときは `None`。
fn open_search(engine: Engine, query: &str) -> Option<Intent> {
    if query.is_empty() || query.chars().any(is_hidden_or_control) {
        return None;
    }
    let mut url = engine.base().to_owned();
    for b in query.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            url.push(char::from(b));
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    (url.len() <= MAX_URL_CHARS).then_some(Intent::Open { name: url })
}

#[cfg(test)]
mod tests {
    use super::super::{Intent, match_intent};
    use super::*;

    fn opened(text: &str) -> Option<String> {
        match match_intent(text, None, 0.0)? {
            Intent::Open { name } => Some(name),
            other => panic!("{text}: {other:?}"),
        }
    }

    fn url(engine: Engine, encoded: &str) -> Option<String> {
        Some(format!("{}{encoded}", engine.base()))
    }

    #[test]
    fn a_search_that_names_its_site_opens_the_result_page() {
        use Engine::{Amazon, GitHub, Google, Maps, YouTube};
        // 「猫」
        const CAT: &str = "%E7%8C%AB";
        for (t, engine) in [
            ("Googleで猫を検索して", Google),
            ("グーグルで猫を検索", Google),
            ("google で 猫 を 検索して", Google),
            ("Googleで、猫を検索してください。", Google),
            ("えっと、Googleで猫を検索してくれる？", Google),
            ("Googleで猫を検索する", Google),
            ("猫をググって", Google),
            ("猫をぐぐってください", Google),
            ("Googleで猫をググって", Google),
            ("ネットで猫を検索して", Google),
            ("インターネットで猫を検索して", Google),
            ("ウェブで猫を検索して", Google),
            ("Webで猫を検索して", Google),
            ("YouTubeで猫を検索して", YouTube),
            ("ユーチューブで猫を探して", YouTube),
            ("You Tubeで「猫」を検索して", YouTube),
            ("Amazonで猫を検索して", Amazon),
            ("アマゾンで猫を検索して", Amazon),
            ("GitHubで猫を検索して", GitHub),
            ("ギットハブで猫を検索して", GitHub),
            ("Googleマップで猫を検索して", Maps),
            ("Google マップで猫を検索して", Maps),
            ("グーグルマップで猫を検索して", Maps),
            ("search YouTube for 猫", YouTube),
        ] {
            assert_eq!(opened(t), url(engine, CAT), "{t}");
        }
        for (t, engine, q) in [
            ("search YouTube for cats", YouTube, "cats"),
            ("Search Google for rust traits.", Google, "rust%20traits"),
            ("please search the web for rust", Google, "rust"),
            ("search google maps for ramen", Maps, "ramen"),
            ("search amazon for usb hub please", Amazon, "usb%20hub"),
            ("search GitHub for tokio", GitHub, "tokio"),
            ("google rust traits", Google, "rust%20traits"),
            ("can you google \"rust\"", Google, "rust"),
        ] {
            assert_eq!(opened(t), url(engine, q), "{t}");
        }
    }

    #[test]
    fn the_query_is_percent_encoded_as_utf8_and_keeps_its_spaces() {
        for (t, q) in [
            (
                "Googleで東京の天気を検索して",
                "%E6%9D%B1%E4%BA%AC%E3%81%AE%E5%A4%A9%E6%B0%97",
            ),
            (
                "Googleで Visual Studio Code を検索",
                "Visual%20Studio%20Code",
            ),
            (
                "Googleで東京 天気を検索",
                "%E6%9D%B1%E4%BA%AC%20%E5%A4%A9%E6%B0%97",
            ),
            ("google a&b", "a%26b"),
            ("google c#", "c%23"),
            ("google c++", "c%2B%2B"),
            ("google 100%", "100%25"),
            ("google a=b?/x", "a%3Db%3F%2Fx"),
            ("google a-b_c.d~e", "a-b_c.d~e"),
        ] {
            let got = opened(t);
            assert_eq!(got, url(Engine::Google, q), "{t}");
            assert_eq!(
                vsa_types::url::check_web_url(got.as_deref().unwrap_or("")),
                Ok(()),
                "{t}"
            );
        }
    }

    #[test]
    fn searches_that_are_unclear_or_go_on_are_left_to_the_model() {
        for t in [
            // サイトを名指ししていない
            "猫を検索して",
            "検索して",
            "search for cats",
            "search cats",
            "ここで猫を検索して",
            "Slackで猫を検索して",
            "Googleドライブで猫を検索して",
            // 検索語がない
            "Googleで検索して",
            "Googleで「」を検索して",
            "をググって",
            "ググって",
            "google",
            "search google for",
            // 画面や前の話を指す
            "これをググって",
            "Googleで「猫」と「犬」を検索して",
            "Googleで自分の名前を検索して",
            "GitHubで私のリポジトリを検索して",
            "Amazonで前に買った洗剤を検索して",
            "Googleで検索結果の2番目を検索して",
            "それをググって",
            "Googleでこの文を検索して",
            "Googleで選択した部分を検索して",
            "Googleでさっきの店を検索して",
            "画面の単語をググって",
            "google this",
            "google that error",
            "google it",
            "search google for the selected text",
            "google my name",
            // 言い直し
            "Googleで犬じゃなくて猫を検索して",
            "google dogs instead",
            // 続きがある
            "Googleで猫を検索して一番上を開いて",
            "Googleで猫を検索して、画像を保存して",
            "Googleで猫を検索して、犬を検索して",
            "Googleで猫を開いて犬を検索して",
            "Googleで天気を見て、ニュースを検索して",
            "Googleで猫。犬を検索して",
            "Googleで東京の天気を調べて",
            "Googleで東京の天気を教えて",
            "YouTubeで猫の動画を検索して一番上を再生して",
            "search google for cats and open the first result",
            "google cats then close the tab",
            "google cats, please open one",
            "google cats in a new tab",
            "google cats in safari",
            // 別のアプリやサイトでの検索
            "YouTubeで猫をググって",
            "Chromeで猫をググって",
            // 検索以外の形
            "Googleで猫を探して",
            "Googleで画像検索して",
            "Googleを開いて猫を検索して",
            "google drive",
            "Google Chrome",
            "google maps",
            "google calendar",
            "Google で 猫を調べて",
            "Google マップで猫を探して",
            "google 猫を検索して",
        ] {
            assert_eq!(match_intent(t, None, 0.0), None, "{t}");
        }
    }

    #[test]
    fn control_characters_and_oversized_queries_are_refused() {
        for t in [
            "google a\nb",
            "Googleで猫\n犬を検索して",
            "google a\u{7}b",
            "google a\u{200b}b",
            "Googleで猫\t犬を検索して",
        ] {
            assert_eq!(match_intent(t, None, 0.0), None, "{t:?}");
        }
        let room = MAX_URL_CHARS - Engine::Google.base().len();
        let fits = format!("google {}", "a".repeat(room));
        assert!(
            match_intent(&fits, None, 0.0).is_none(),
            "longer than a command"
        );
        assert!(open_search(Engine::Google, &"a".repeat(room)).is_some());
        assert!(open_search(Engine::Google, &"a".repeat(room + 1)).is_none());
        let wide = format!("{}をググって", "猫".repeat(300));
        assert_eq!(match_intent(&wide, None, 0.0), None);
    }

    #[test]
    fn only_built_search_urls_count_as_search_urls() {
        assert!(is_search_url("https://www.google.com/search?q=a"));
        assert!(!is_search_url("https://www.google.com/"));
        assert!(!is_search_url("YouTube"));
    }
}
