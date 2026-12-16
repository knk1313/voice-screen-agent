//! エージェントが開いてよい URL（`open "https://..."`）の唯一の規則。
//! grammar、opener、brain がこの規則で一致する。

/// `open` が受け付ける URL の最大長（文字数）。
pub const MAX_URL_CHARS: usize = 2048;

/// URL スキームを名乗るテキスト（`https:`、`mailto:`、`file:` など）。英字で始まり、
/// 英字、数字、`+`、`-`、`.` が続き、そのあとにコロンが来て、コロンの
/// 直後が空白でないもの。アプリ名やフォルダ名がこの形になることはない。
/// この形のテキストは URL として判定し、[`check_web_url`] を通らなければならない。
pub fn looks_like_url(text: &str) -> bool {
    let t = text.trim();
    let Some((scheme, rest)) = t.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    first_ok
        && scheme.len() >= 2
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && rest.chars().next().is_some_and(|c| !c.is_whitespace())
}

/// ホストを持つ http または https の URL で、[`MAX_URL_CHARS`] 文字以内、
/// 空白・制御文字・不可視文字を含まなければ `Ok`。
/// `Err` は、モデルが対処できる言葉で理由を伝える。
pub fn check_web_url(url: &str) -> Result<(), &'static str> {
    let lower = url.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return Err("open only opens http:// and https:// URLs");
    };
    if rest.is_empty() || rest.starts_with(['/', '?', '#', ':', '@']) {
        return Err("the URL has no host");
    }
    if url.chars().count() > MAX_URL_CHARS {
        return Err("the URL is longer than 2048 characters");
    }
    if url
        .chars()
        .any(|c| c.is_whitespace() || crate::text::is_hidden_or_control(c))
    {
        return Err("the URL has a space or a control character (URL-encode it: %20)");
    }
    Ok(())
}

/// `open` が Web の URL として受け取るテキストなら true（[`check_web_url`] を通る）。
pub fn is_web_url(text: &str) -> bool {
    check_web_url(text).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_urls_pass_and_everything_else_is_named() {
        for ok in [
            "https://calendar.google.com/calendar/render?action=TEMPLATE&text=Lunch",
            "http://example.com",
            "HTTPS://Example.com/a%20b",
        ] {
            assert_eq!(check_web_url(ok), Ok(()), "{ok}");
            assert!(looks_like_url(ok));
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_CHARS));
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "ftp://x.org",
            "https://",
            "https:///path",
            "https://exa mple.com",
            "https://example.com/\u{7}",
            "https://example.com/\u{200b}",
            "-a https://x.org",
            long.as_str(),
        ] {
            assert!(check_web_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_do_not_look_like_urls() {
        for name in [
            "Safari",
            "Google Chrome",
            "Notes: groceries",
            "~/Desktop",
            "a",
        ] {
            assert!(!looks_like_url(name), "{name}");
        }
        for url in ["file:///tmp", "mailto:x", "x-apple.systempreferences:com"] {
            assert!(looks_like_url(url), "{url}");
        }
    }
}
