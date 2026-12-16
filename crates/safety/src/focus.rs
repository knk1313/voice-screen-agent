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

const ADDRESS_BAR_PHRASES: &[&str] = &["address bar", "アドレスバー", "アドレスと検索バー"];

const WRITING_WORDS: &[&str] = &[
    "message",
    "compose",
    "comment",
    "reply",
    "chat",
    "post",
    "メッセージ",
    "コメント",
    "返信",
    "投稿",
    "チャット",
];

const FIELD_ROLES: &[&str] = &["AXTextField", "AXComboBox", "AXSearchField"];

fn texts(f: &FocusedField) -> Vec<String> {
    [&f.label, &f.identifier, &f.role_description]
        .into_iter()
        .flatten()
        .map(|s| s.to_lowercase())
        .collect()
}

fn mentions(texts: &[String], words: &[&str]) -> bool {
    texts.iter().any(|t| words.iter().any(|w| t.contains(w)))
}

/// 検索欄か、既知のブラウザーのアドレスバーなら true。
pub(crate) fn is_search_or_address_bar(focus: &FocusedField, receiver: Option<&AppRef>) -> bool {
    if focus.role == "AXTextArea" || !FIELD_ROLES.contains(&focus.role.as_str()) {
        return false;
    }
    let texts = texts(focus);
    if mentions(&texts, WRITING_WORDS) {
        return false;
    }
    if focus.role == "AXSearchField" || focus.subrole.as_deref() == Some("AXSearchField") {
        return true;
    }
    let in_browser = receiver
        .and_then(|r| r.bundle_id.as_deref())
        .is_some_and(|b| BROWSERS.contains(&b));
    mentions(&texts, SEARCH_WORDS) || (in_browser && mentions(&texts, ADDRESS_BAR_PHRASES))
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
