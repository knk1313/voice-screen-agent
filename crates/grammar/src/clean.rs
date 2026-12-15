//! Text-level helpers shared by the parser: line decoration, quoted strings.
//! Quoting (the inverse) is `vsa_types::quote`.

const BULLETS: &str = "-*\u{2022}>";

/// Remove what models wrap around a command: bullets, numbering, backticks
/// and `verb(args)` call syntax. Smart quotes are left alone here; string
/// arguments accept them as delimiters (see [`read_string`]).
pub(crate) fn clean_line(line: &str) -> String {
    let mut s = line.trim();
    let mut wrapped = false;
    // Each pass peels one layer ("1. `click 3 4`"); the length strictly
    // shrinks, so the loop ends.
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
    // After `press` or `cmd+` a backtick is the key itself (`press ``); with
    // an opening backtick the last one is the closing fence.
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

/// Whether `s` ends where a key name is expected (`press`, `cmd+`).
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

/// `click(10, 20);` -> `click 10, 20`.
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

/// The verb word at the start of a cleaned line and what follows it.
/// `None` when the line does not start with letters (or the letters run
/// straight into a digit, as in `click10`).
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

/// How a string argument was written.
#[derive(Debug, PartialEq)]
pub(crate) enum Str {
    /// Not in quotes: taken as written (trimmed).
    Bare(String),
    /// In quotes, escapes resolved.
    Quoted(String),
    /// Opens a quote that never closes (a cut-off line).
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

/// Read a string argument. Straight and curly quotes both delimit; a quoted
/// string must end the argument (anything after the closing quote makes it
/// bare text, like the reference).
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
    // Index of the last unescaped closing quote in the body.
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
