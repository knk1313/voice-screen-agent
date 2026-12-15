//! Scrubbing of credentials from text that may be shown or logged.
//!
//! Gateways sometimes echo a request back inside an error body: the key in a
//! header, in a `?key=` query, or as a bare `sk-...` token. Everything that
//! leaves this crate in an error message goes through [`scrub`].

use std::sync::OnceLock;

use regex::Regex;

/// What a removed secret is replaced with.
pub(crate) const MARK: &str = "[redacted]";

/// Secrets shorter than this are not removed by value: they are not keys and
/// would eat ordinary words.
const MIN_SECRET_LEN: usize = 4;

fn patterns() -> &'static [(Regex, &'static str)] {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let table: [(&str, &str); 6] = [
            (r"(?i-u)\b(bearer|basic)\s+[A-Za-z0-9._~+/=\-]{6,}", "$1 [redacted]"),
            (
                r#"(?i-u)((?:x-goog-api-key|x-api-key|api[_-]?key|access[_-]?token|authorization)"?\s*[:=]\s*"?)(?u-i:[^ \t\r\n"',;&}]){6,}"#,
                "$1[redacted]",
            ),
            (
                r#"(?i-u)([?&;](?:key|api[_-]?key|apikey|access[_-]?token|token|secret)=)(?u-i:[^& \t\r\n"'<>])+"#,
                "$1[redacted]",
            ),
            (r"(?-u)\bsk-[A-Za-z0-9_\-]{8,}", MARK),
            (r"(?-u)\bAIza[0-9A-Za-z_\-]{30,}", MARK),
            (r"(?-u)\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{4,}\.[A-Za-z0-9_\-]{4,}", MARK),
        ];
        table
            .into_iter()
            .filter_map(|(re, to)| Regex::new(re).ok().map(|r| (r, to)))
            .collect()
    })
}

/// `text` with every value in `secrets` and every common token shape replaced
/// by [`MARK`].
pub(crate) fn scrub(text: &str, secrets: &[&str]) -> String {
    let mut known: Vec<&str> = secrets
        .iter()
        .copied()
        .filter(|s| s.len() >= MIN_SECRET_LEN)
        .collect();
    // Longest first, so a secret that is a prefix of another does not leave
    // the longer one's tail visible.
    known.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = text.to_owned();
    for secret in known {
        out = out.replace(secret, MARK);
    }
    for (re, to) in patterns() {
        out = re.replace_all(&out, *to).into_owned();
    }
    out
}

/// A short, scrubbed, single-line description of an HTTP error body.
///
/// Keeps the provider's error message (or type) and drops everything else
/// (echoed request fields, account ids). Scrubbing happens before the cut so
/// a key is never left half visible at the limit.
pub(crate) fn error_text(body: &[u8], secrets: &[&str], limit: usize) -> String {
    let raw = String::from_utf8_lossy(body);
    let mut text = raw.trim().to_owned();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
        let err = value.get("error").unwrap_or(&value);
        let pick = |key: &str| err.get(key).and_then(|v| v.as_str()).map(str::to_owned);
        let message = pick("message")
            .or_else(|| pick("type"))
            .or_else(|| err.as_str().map(str::to_owned));
        if let Some(message) = message {
            text = message;
        }
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let scrubbed = scrub(&text, secrets);
    truncate_chars(&scrubbed, limit)
}

/// At most `limit` characters of `text`, with an ellipsis when cut.
pub(crate) fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(limit).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_l7_every_scrub_pattern_compiles_without_unicode_tables() {
        assert_eq!(patterns().len(), 6);
    }

    #[test]
    fn removes_known_secret_and_token_shapes() {
        let s = scrub(
            "bad key my-real-key-123 and sk-ant-abcdefghijk1234 end",
            &["my-real-key-123"],
        );
        assert!(!s.contains("my-real-key-123"));
        assert!(!s.contains("abcdefghijk"));
        assert!(s.contains("end"));
    }

    #[test]
    fn removes_header_and_query_forms() {
        let s = scrub(
            "Authorization: Bearer abcdef123456 x-api-key: zzzzzzzz9 GET /v1?key=qqqq1111&a=b",
            &[],
        );
        assert!(!s.contains("abcdef123456"), "{s}");
        assert!(!s.contains("zzzzzzzz9"), "{s}");
        assert!(!s.contains("qqqq1111"), "{s}");
        assert!(s.contains("a=b"));
    }

    #[test]
    fn longest_secret_first() {
        let s = scrub("value abcd-efgh-ijkl", &["abcd", "abcd-efgh-ijkl"]);
        assert_eq!(s, "value [redacted]");
    }

    #[test]
    fn error_text_prefers_message_and_scrubs_before_cutting() {
        let body = br#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key sk-live-ABCDEFGHIJ"}}"#;
        let t = error_text(body, &[], 400);
        assert!(t.starts_with("invalid x-api-key"));
        assert!(!t.contains("ABCDEFGHIJ"));
        let long = format!("{{\"error\":{{\"message\":\"{}\"}}}}", "x".repeat(1000));
        assert_eq!(error_text(long.as_bytes(), &[], 50).chars().count(), 51);
        assert_eq!(error_text(b"plain  text\nbody", &[], 50), "plain text body");
    }

    #[test]
    fn error_text_cut_never_leaves_part_of_a_secret() {
        let secret = "SECRETSECRETSECRET";
        let body = format!("{}{}", "a".repeat(10), secret);
        let t = error_text(body.as_bytes(), &[secret], 14);
        assert!(!t.contains("SECRET"), "{t}");
    }
}
