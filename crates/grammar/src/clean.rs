//! パーサーが共有する、テキストレベルの補助。行の装飾と、引用符で囲んだ文字列。
//! 引用符で囲む処理（逆変換）は `vsa_types::quote`。

const BULLETS: &str = "-*\u{2022}>";

/// モデルがコマンドの周りに付けるものを取り除く。箇条書き、番号、バッククォート、
/// `verb(args)` という呼び出し構文。ここでは、スマートクォートには手を付けない。
/// 文字列引数は、それを区切りとして受け付ける（[`read_string`] を参照）。
pub(crate) fn clean_line(line: &str) -> String {
    let mut s = line.trim();
    let mut wrapped = false;
    // 1 回のパスで 1 層をはがす（"1. `click 3 4`"）。長さは必ず
    // 短くなるので、ループは終わる。
    loop {
        let next = strip_prefix_once(s).trim_start();
        if next.len() == s.len() {
            break;
        }
        wrapped |= s.starts_with('`');
        s = next;
    }
    let trimmed = s.trim_end();
    let base = trimmed.trim_end_matches('`').trim();
    let ticks = trimmed.len() - trimmed.trim_end_matches('`').len();
    // `press` や `cmd+` のあとのバッククォートは、キーそのもの（press ``）。
    // 開きのバッククォートがあるときは、最後の 1 つが閉じのフェンスになる。
    let key_ticks = if wrapped {
        ticks.saturating_sub(1)
    } else {
        ticks
    };
    if key_ticks >= 1 && expects_key(base) {
        let tail = trimmed.get(base.len()..).unwrap_or("");
        let end = base.len() + tail.find('`').unwrap_or(0) + 1;
        return unwrap_call(trimmed.get(..end).unwrap_or(base));
    }
    unwrap_call(base)
}

/// `s` が、キー名が来るはずの位置で終わっているか（`press`、`cmd+`）。
fn expects_key(s: &str) -> bool {
    if s.ends_with('+') {
        return true;
    }
    let verb = s.rsplit(char::is_whitespace).next().unwrap_or("");
    matches!(
        verb.to_ascii_lowercase().as_str(),
        "press" | "key" | "hotkey" | "keypress" | "hold" | "release"
    )
}

fn strip_prefix_once(s: &str) -> &str {
    match s.chars().next() {
        Some(c) if BULLETS.contains(c) => s.trim_start_matches(|c| BULLETS.contains(c)),
        Some('`') => s.trim_start_matches('`'),
        Some(c) if c.is_ascii_digit() => {
            let rest = s.trim_start_matches(|c: char| c.is_ascii_digit());
            match rest.strip_prefix(['.', ')']) {
                Some(after) if after.starts_with(char::is_whitespace) => after,
                _ => s,
            }
        }
        _ => s,
    }
}

/// `click(10, 20);` -> `click 10, 20`。
fn unwrap_call(s: &str) -> String {
    let end = s
        .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
        .unwrap_or(s.len());
    if let Some((verb, args)) = s.split_at_checked(end)
        && !verb.is_empty()
    {
        let args = args.trim_end();
        let args = args.strip_suffix(';').map_or(args, str::trim_end);
        if let Some(inner) = args.strip_prefix('(').and_then(|a| a.strip_suffix(')')) {
            return format!("{verb} {}", inner.trim());
        }
    }
    s.to_owned()
}

/// 整形した行の先頭にある動詞と、その続き。
/// 行が英字で始まらないとき（英字がそのまま数字につながる `click10` も同じ）は
/// `None`。
pub(crate) fn split_verb(s: &str) -> Option<(&str, &str)> {
    let end = s
        .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
        .unwrap_or(s.len());
    if end == 0 {
        return None;
    }
    let (word, rest) = s.split_at_checked(end)?;
    if rest.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    Some((word, rest.trim()))
}

/// 文字列引数がどう書かれていたか。
#[derive(Debug, PartialEq)]
pub(crate) enum Str {
    /// 引用符なし。書かれたまま（前後の空白は除く）受け取る。
    Bare(String),
    /// 引用符あり。エスケープは解決済み。
    Quoted(String),
    /// 閉じない引用符で始まっている（途中で切れた行）。
    Unterminated,
}

#[derive(Clone, Copy, PartialEq)]
enum QuoteClass {
    Double,
    Single,
}

fn quote_class(c: char) -> Option<QuoteClass> {
    match c {
        '"' | '\u{201C}' | '\u{201D}' | '\u{201E}' => Some(QuoteClass::Double),
        '\'' | '\u{2018}' | '\u{2019}' => Some(QuoteClass::Single),
        _ => None,
    }
}

/// 文字列引数を読む。まっすぐな引用符も曲がった引用符も、区切りになる。
/// 引用符で囲んだ文字列は、引数の最後でなければならない（閉じ引用符の
/// あとに何かあれば、リファレンスと同じく、引用符なしのテキストとして扱う）。
pub(crate) fn read_string(arg: &str) -> Str {
    let s = arg.trim();
    let mut chars = s.chars();
    let Some(open) = chars.next() else {
        return Str::Bare(String::new());
    };
    let Some(class) = quote_class(open) else {
        return Str::Bare(s.to_owned());
    };
    let body: Vec<char> = chars.collect();
    // 本体の中で、エスケープされていない最後の閉じ引用符の位置。
    let mut last_close = None;
    let mut i = 0;
    while let Some(&c) = body.get(i) {
        if c == '\\' {
            i += 2;
            continue;
        }
        if quote_class(c) == Some(class) {
            last_close = Some(i);
        }
        i += 1;
    }
    match last_close {
        None => Str::Unterminated,
        Some(n) if n + 1 == body.len() => Str::Quoted(unescape(body.iter().take(n))),
        Some(_) => Str::Bare(s.to_owned()),
    }
}

fn unescape<'a>(chars: impl Iterator<Item = &'a char>) -> String {
    let mut out = String::new();
    let mut it = chars.copied();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(e @ ('"' | '\'' | '\\')) => out.push(e),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::quote;

    #[test]
    fn quote_escapes() {
        assert_eq!(quote(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(quote("x\ny\tz\r"), r#""x\ny\tz\r""#);
    }

    #[test]
    fn clean_strips_decoration() {
        assert_eq!(clean_line("  - click 1 2"), "click 1 2");
        assert_eq!(clean_line("* click 1 2"), "click 1 2");
        assert_eq!(clean_line("\u{2022} click 1 2"), "click 1 2");
        assert_eq!(clean_line("3. click 1 2"), "click 1 2");
        assert_eq!(clean_line("3) click 1 2"), "click 1 2");
        assert_eq!(clean_line("`click 1 2`"), "click 1 2");
        assert_eq!(clean_line("1. `click 1 2`"), "click 1 2");
        assert_eq!(clean_line("click(10, 20)"), "click 10, 20");
        assert_eq!(clean_line("click(10, 20);"), "click 10, 20");
        assert_eq!(clean_line("1.5 click"), "1.5 click");
    }

    #[test]
    fn split_verb_cases() {
        assert_eq!(split_verb("click 1 2"), Some(("click", "1 2")));
        assert_eq!(split_verb("clear"), Some(("clear", "")));
        assert_eq!(split_verb("click10"), None);
        assert_eq!(split_verb("1 click"), None);
        assert_eq!(split_verb("click\u{e9}"), None);
    }

    #[test]
    fn read_string_forms() {
        assert_eq!(read_string(r#""a b""#), Str::Quoted("a b".into()));
        assert_eq!(read_string("'a'"), Str::Quoted("a".into()));
        assert_eq!(read_string("\u{201C}hi\u{201D}"), Str::Quoted("hi".into()));
        assert_eq!(read_string(r#""a\"b""#), Str::Quoted("a\"b".into()));
        assert_eq!(read_string(r#""a\nb""#), Str::Quoted("a\nb".into()));
        assert_eq!(read_string(r#""a\qb""#), Str::Quoted("a\\qb".into()));
        assert_eq!(read_string(r#""""#), Str::Quoted(String::new()));
        assert_eq!(read_string("hello"), Str::Bare("hello".into()));
        assert_eq!(read_string(r#""open"#), Str::Unterminated);
        assert_eq!(read_string(r#"""#), Str::Unterminated);
        assert_eq!(read_string(r#""a\""#), Str::Unterminated);
        assert_eq!(
            read_string(r#""a" and more"#),
            Str::Bare(r#""a" and more"#.into())
        );
    }

    #[test]
    fn curly_quotes_inside_text_survive() {
        assert_eq!(
            read_string("\"it\u{2019}s\""),
            Str::Quoted("it\u{2019}s".into())
        );
    }

    #[test]
    fn quote_then_read_round_trips() {
        for t in [
            "plain",
            "a\"b",
            "back\\slash",
            "nl\nx",
            "tab\t",
            "\u{201D}x\u{201C}",
            "'",
        ] {
            assert_eq!(read_string(&quote(t)), Str::Quoted(t.to_owned()), "{t:?}");
        }
    }
}
