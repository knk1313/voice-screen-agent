//! 自律モードの一時停止を省いてよい入力欄の分類。検索欄とブラウザーのアドレスバーに
//! 1行のテキストと Return を1回打つだけなら、送信や破壊にならない。焦点が不明な
//! ときと、本文・コメント・メッセージの欄は、一時停止を残す。

use vsa_types::{AppRef, FocusedField};

const BROWSERS: &[&str] = &[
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

const SEARCH_WORDS: &[&str] = &["search", "検索"];

const ADDRESS_BAR_PHRASES: &[&[&str]] = &[
    &["address", "bar"],
    &["アドレスバー"],
    &["アドレスと検索バー"],
];

const WRITING_WORDS: &[&str] = &[
    "message",
    "compose",
    "comment",
    "reply",
    "replies",
    "chat",
    "post",
    "メッセージ",
    "コメント",
    "返信",
    "投稿",
    "チャット",
];

const FIELD_ROLES: &[&str] = &["AXTextField", "AXComboBox", "AXSearchField"];

fn names(f: &FocusedField) -> Vec<&str> {
    [&f.label, &f.role_description]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect()
}

fn splits_camel(prev: char, c: char) -> bool {
    prev.is_lowercase() && c.is_uppercase()
}

pub(crate) fn tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev: Option<char> = None;
    for c in text.chars() {
        let word = c.is_alphanumeric() && c.is_ascii();
        let boundary = !word || prev.is_some_and(|p| splits_camel(p, c));
        if boundary && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        if word {
            cur.extend(c.to_lowercase());
        }
        prev = Some(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn ascii(word: &str) -> bool {
    word.is_ascii()
}

fn has_word(texts: &[&str], words: &[&str], prefix: bool) -> bool {
    texts.iter().any(|t| {
        let toks = tokens(t);
        words.iter().any(|w| {
            if ascii(w) {
                toks.iter()
                    .any(|k| if prefix { k.starts_with(w) } else { k == w })
            } else {
                t.contains(w)
            }
        })
    })
}

fn has_phrase(texts: &[&str], phrases: &[&[&str]]) -> bool {
    texts.iter().any(|t| {
        let toks = tokens(t);
        phrases.iter().any(|p| match p {
            [one] if !ascii(one) => t.contains(one),
            _ => toks.windows(p.len()).any(|w| w == *p),
        })
    })
}

/// 書類を書くだけのアプリ。本文での Return は、改行にしかならない。
const DOCUMENT_APPS: &[&str] = &[
    "com.apple.TextEdit",
    "com.apple.Notes",
    "com.apple.iWork.Pages",
    "com.microsoft.Word",
];

/// 既知のブラウザーか、書類を書くアプリ。
pub(crate) fn is_page_app(app: &AppRef) -> bool {
    app.bundle_id
        .as_deref()
        .is_some_and(|b| BROWSERS.contains(&b) || DOCUMENT_APPS.contains(&b))
}

/// 書類を書くアプリの本文なら true。
pub(crate) fn in_document(focus: &FocusedField, receiver: Option<&AppRef>) -> bool {
    focus.role == "AXTextArea"
        && receiver
            .and_then(|r| r.bundle_id.as_deref())
            .is_some_and(|b| DOCUMENT_APPS.contains(&b))
}

/// 検索欄か、既知のブラウザーのアドレスバーなら true。
pub(crate) fn is_search_or_address_bar(focus: &FocusedField, receiver: Option<&AppRef>) -> bool {
    if focus.role == "AXTextArea" || !FIELD_ROLES.contains(&focus.role.as_str()) {
        return false;
    }
    let mut writing = names(focus);
    if let Some(id) = &focus.identifier {
        writing.push(id);
    }
    if has_word(&writing, WRITING_WORDS, true) {
        return false;
    }
    if focus.role == "AXSearchField" || focus.subrole.as_deref() == Some("AXSearchField") {
        return true;
    }
    let in_browser = receiver
        .and_then(|r| r.bundle_id.as_deref())
        .is_some_and(|b| BROWSERS.contains(&b));
    let names = names(focus);
    has_word(&names, SEARCH_WORDS, false) || (in_browser && has_phrase(&names, ADDRESS_BAR_PHRASES))
}

/// 本文が空でなく、改行も制御文字もなく、最後に Return が1回だけ付くテキストなら true。
pub(crate) fn is_one_line_then_return(text: &str) -> bool {
    let Some(body) = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
    else {
        return false;
    };
    !body.is_empty()
        && !body
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}
