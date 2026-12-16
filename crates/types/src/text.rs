//! 信頼できないテキスト（モデルの返信、アプリのラベル、書き起こし）を
//! 人に見せるときの、唯一のサニタイザ。
//!
//! そのようなテキストを見せるクレートは、すべてこの関数を使う。
//! 文字の一覧を、クレートごとに持ってはならない。

use std::fmt::Write as _;

/// 表示したテキストの見え方を、実際の中身と違うものにできる不可視の
/// 書式文字。bidi の上書きとマーク、ゼロ幅文字、行区切りと段落区切り、
/// タグ、そして何も描画されないその他の Unicode `Cf` 文字。
pub fn is_hidden_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE007F
    )
}

/// 制御文字（C0、DEL、C1。ESC と CSI も含む）、または不可視の
/// 書式文字。
pub fn is_hidden_or_control(c: char) -> bool {
    c.is_control() || is_hidden_format(c)
}

/// ターミナルの 1 行に安全に出せる `text`。[`is_hidden_or_control`] が成り立つ
/// 文字は、すべて目に見える `\u{..}` のエスケープ（16 進は小文字）として表示する。
/// エスケープシーケンスも改行も残らない。それでも読む人は、テキストに
/// そのような文字が含まれていたことが分かる。
pub fn escape_hidden(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden_or_control(c) {
            // String への書き込みは失敗しない。
            let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// `c` のターミナル上の桁数。東アジアの全角・半角幅の文字（CJK、かな、ハングル、
/// 全角形、大半の絵文字）は 2、それ以外は 1。
/// 範囲を簡単に調べるだけだが、表の位置合わせには十分な精度である。
pub fn char_width(c: char) -> usize {
    let wide = matches!(u32::from(c),
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F900..=0x1F9FF
        | 0x20000..=0x2FFFD
        | 0x30000..=0x3FFFD);
    if wide { 2 } else { 1 }
}

/// `text` のターミナル上の桁数（[`char_width`] を参照）。
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_text_is_unchanged() {
        assert_eq!(
            escape_hidden("café 日本 \"q\" \\n 👩‍💻"),
            "café 日本 \"q\" \\n 👩\\u{200d}💻"
        );
        assert_eq!(escape_hidden(""), "");
    }

    #[test]
    fn controls_and_format_characters_are_escaped() {
        assert_eq!(
            escape_hidden("a\u{1b}]0;x\u{7}\u{9b}31m\nb\u{202e}c\u{200b}\u{feff}\u{e0041}"),
            "a\\u{1b}]0;x\\u{7}\\u{9b}31m\\u{a}b\\u{202e}c\\u{200b}\\u{feff}\\u{e0041}"
        );
        let out = escape_hidden("\u{0}\u{7f}\u{2028}\u{2029}\u{ad}\u{61c}");
        assert!(!out.chars().any(is_hidden_or_control), "{out:?}");
    }

    #[test]
    fn classification() {
        for c in ['\u{1b}', '\u{9b}', '\u{7f}', '\n', '\t'] {
            assert!(is_hidden_or_control(c) && !is_hidden_format(c), "{c:?}");
        }
        for c in ['\u{200b}', '\u{202e}', '\u{2066}', '\u{2028}', '\u{e0001}'] {
            assert!(is_hidden_format(c), "{c:?}");
        }
        for c in ['a', 'é', '日', ' ', '😀', '\u{fe0f}'] {
            assert!(!is_hidden_or_control(c), "{c:?}");
        }
    }

    #[test]
    fn display_width_counts_east_asian_wide_characters_twice() {
        assert_eq!(display_width("type \"hi\""), 9);
        assert_eq!(display_width("日本語"), 6);
        assert_eq!(display_width("ｶ"), 1, "halfwidth katakana");
        assert_eq!(display_width("Ａ"), 2, "fullwidth A");
        assert_eq!(display_width("한글"), 4);
        assert_eq!(char_width('é'), 1);
    }
}
