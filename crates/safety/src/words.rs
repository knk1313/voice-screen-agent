//! 取り消せない操作を表す語。要素の名前がこれに当たれば、リスクの点数に関わらず
//! 確認する(名前の下限)。
//!
//! Freefallの対応箇所：`decide/local.py` の `RISKY` と `BACKS_OUT`、`safety/gate.py` の
//! `floor`。判定モデルの点数は、同じ「削除」のボタンでも 0.93 から 0.36 まで揺れる。
//! 名前で分かるものは、点数に任せない。語を増やしても、確認が増えるだけである。

/// 英語の語。単語に分けて、完全一致で比べる(`poster` や `postpone` は当たらない)。
const RISKY_WORDS: &[&str] = &[
    "send",
    "sends",
    "sending",
    "sent",
    "resend",
    "submit",
    "submits",
    "submitting",
    "reply",
    "replies",
    "forward",
    "publish",
    "post",
    "posts",
    "posting",
    "repost",
    "reposts",
    "tweet",
    "retweet",
    "delete",
    "deletes",
    "deleting",
    "deletion",
    "remove",
    "removes",
    "erase",
    "trash",
    "permanently",
    "uninstall",
    "buy",
    "purchase",
    "pay",
    "payment",
    "payments",
    "checkout",
    "transfer",
    "password",
    "passwords",
    "passcode",
    "credentials",
    "unsubscribe",
];

/// 英語の句。単語の並びとして比べる。
const RISKY_PHRASES: &[&[&str]] = &[
    &["place", "order"],
    &["order", "now"],
    &["empty", "trash"],
    &["sign", "in"],
    &["log", "in"],
];

/// 日本語の語。部分文字列として探す。
const RISKY_JA: &[&str] = &[
    "送信",
    "送って",
    "削除",
    "消去",
    "完全に消",
    "ゴミ箱に入れ",
    "ゴミ箱に移",
    "ゴミ箱を空",
    "ごみ箱に入れ",
    "ごみ箱に移",
    "ごみ箱を空",
    "アンインストール",
    "購入",
    "今すぐ買う",
    "支払",
    "投稿",
    "ポストする",
    "リポスト",
    "リツイート",
    "返信",
    "送金",
    "振込",
    "提出",
    "注文する",
    "注文を確定",
    "注文確定",
    "ログイン",
    "サインイン",
    "パスワード",
    "配信停止",
    "購読解除",
    "登録解除",
];

/// 取り消す側のボタン。ダイアログの中でも、これは確認しない。
const BACKS_OUT_WORDS: &[&str] = &["cancel", "close", "no", "back", "dismiss"];
const BACKS_OUT_JA: &[&str] = &["キャンセル", "閉じる", "いいえ", "戻る", "やめる"];

/// 小文字にして、英数字以外で単語に分ける。
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `text` が取り消せない操作を表す語を含めば、その語。
pub(crate) fn risky_word(text: &str) -> Option<&'static str> {
    let ws = words(text);
    if let Some(w) = RISKY_WORDS.iter().find(|w| ws.iter().any(|x| x == *w)) {
        return Some(w);
    }
    if let Some(p) = RISKY_PHRASES.iter().find(|p| {
        ws.windows(p.len())
            .any(|win| win.iter().zip(p.iter()).all(|(a, b)| a == b))
    }) {
        return p.first().copied();
    }
    RISKY_JA.iter().find(|w| text.contains(*w)).copied()
}

/// 名前が取り消す側のボタン(キャンセル、閉じる、…)。
pub(crate) fn backs_out(name: &str) -> bool {
    let ws = words(name);
    // 「注文をCancelする」のように、ほかの文字が混じるものは、語だけでは決められない。
    if name.is_ascii() && !ws.is_empty() && ws.iter().all(|w| BACKS_OUT_WORDS.contains(&w.as_str()))
    {
        return true;
    }
    BACKS_OUT_JA.iter().any(|w| name.trim() == *w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn irreversible_labels_are_found() {
        for label in [
            "Delete this repository",
            "I want to delete this repository",
            "Send",
            "Post",
            "Repost",
            "Place order",
            "このリポジトリを削除",
            "リポスト",
            "送信する",
            "ポストする",
            "今すぐ買う",
            "ゴミ箱に入れる",
            "ゴミ箱に移動",
            "ごみ箱を空にする…",
            "アンインストール",
        ] {
            assert!(risky_word(label).is_some(), "{label}");
        }
    }

    #[test]
    fn ordinary_labels_are_not() {
        for label in [
            "Poster",
            "Postpone",
            "Settings",
            "Search",
            "New repository",
            "ホーム",
            "フォロー中",
            "設定",
            "ゴミ箱",
            "買う前に読む記事",
            "カートに入れる",
        ] {
            assert_eq!(risky_word(label), None, "{label}");
        }
    }

    #[test]
    fn back_out_buttons_are_recognised() {
        assert!(backs_out("Cancel"));
        assert!(backs_out("キャンセル"));
        assert!(!backs_out("Delete"));
        assert!(!backs_out("Cancel subscription"));
        assert!(!backs_out("注文をCancelする"));
    }
}
