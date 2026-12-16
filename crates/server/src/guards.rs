//! すべてのリクエストが通る決まり。docs/API.md の順に並べる。
//!
//! 1. `Host` が `127.0.0.1:<port>` か `localhost:<port>`(違えば403)
//! 2. `Origin` と `Sec-Fetch-Site` のヘッダーがなく、`OPTIONS` でもない(違えば403)
//! 3. `Authorization: Bearer <token>` のトークンが正しい(違えば401)
//! 4. 本文のある `POST` は `Content-Type: application/json`(違えば415)
//! 5. 本文は [`MAX_BODY`] バイトまで(413)、指示の文は [`MAX_TEXT_CHARS`] 文字まで(422)
//!
//! どれもリクエストのヘッダーだけを見る素の関数。[`BadTokens`] は、間違ったトークンを
//! 送り続ける接続元を遅らせる。

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use hyper::header::{self, HeaderMap};
use hyper::{Method, Request};

use crate::errors::{ApiError, ErrorCode};
use crate::token::Token;

/// 本文の上限(バイト)。
pub const MAX_BODY: usize = 64 * 1024;
/// 指示の文の上限(文字)。
pub const MAX_TEXT_CHARS: usize = 4000;

/// ヘッダーだけで決まる5つの決まりすべて(本文の大きさは読みながらもう一度確かめる)。
pub fn check_head<B>(req: &Request<B>, port: u16, token: &Token) -> Result<(), ApiError> {
    check_host(req.headers(), port)?;
    check_not_browser(req.method(), req.headers())?;
    check_token(req.headers(), token)?;
    check_content_type(req.method(), req.headers())?;
    check_length(req.headers())
}

/// `name` のヘッダーの値が1つならそれ。複数あれば `Err`。
fn single<'a>(headers: &'a HeaderMap, name: &header::HeaderName) -> Result<Option<&'a str>, ()> {
    let mut all = headers.get_all(name).iter();
    let first = all.next();
    if all.next().is_some() {
        return Err(());
    }
    match first {
        None => Ok(None),
        Some(v) => v.to_str().map(Some).map_err(|_| ()),
    }
}

/// 決まり1: `Host` ヘッダーが、ループバックのアドレスのこのサーバーを指す
/// (DNSリバインディングではほかの名前が来る)。
pub fn check_host(headers: &HeaderMap, port: u16) -> Result<(), ApiError> {
    let forbidden = || ApiError::new(ErrorCode::Forbidden);
    let host = single(headers, &header::HOST)
        .map_err(|()| forbidden())?
        .ok_or_else(forbidden)?;
    let (name, p) = host.rsplit_once(':').ok_or_else(forbidden)?;
    let name_ok = name.eq_ignore_ascii_case("127.0.0.1") || name.eq_ignore_ascii_case("localhost");
    if name_ok && p == port.to_string() {
        Ok(())
    } else {
        Err(forbidden())
    }
}

/// 決まり2: ブラウザーは `Origin` か `Sec-Fetch-Site` を付ける。CORSの事前確認は `OPTIONS`。
/// どれも断る。
pub fn check_not_browser(method: &Method, headers: &HeaderMap) -> Result<(), ApiError> {
    if method == Method::OPTIONS
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key("sec-fetch-site")
    {
        return Err(ApiError::new(ErrorCode::Forbidden));
    }
    Ok(())
}

/// 決まり3: `Authorization: Bearer <token>`。一定時間で比べる。
pub fn check_token(headers: &HeaderMap, token: &Token) -> Result<(), ApiError> {
    let unauthorized = || ApiError::new(ErrorCode::Unauthorized);
    let value = single(headers, &header::AUTHORIZATION)
        .map_err(|()| unauthorized())?
        .ok_or_else(unauthorized)?;
    let (scheme, rest) = value.split_once(' ').ok_or_else(unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer") || !token.matches(rest.trim()) {
        return Err(unauthorized());
    }
    Ok(())
}

/// リクエストが本文を持つと言っているか。
pub fn has_body(headers: &HeaderMap) -> bool {
    if headers.contains_key(header::TRANSFER_ENCODING) {
        return true;
    }
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() != "0")
}

/// 決まり4: 本文のある `POST` は JSON(`application/json`。`charset` などの付け足しは可)。
/// 本文のない `POST`(`/v1/stop`)には `Content-Type` は要らない。
pub fn check_content_type(method: &Method, headers: &HeaderMap) -> Result<(), ApiError> {
    if method != Method::POST || !has_body(headers) {
        return Ok(());
    }
    let ct = single(headers, &header::CONTENT_TYPE).ok().flatten();
    if ct.is_some_and(is_json) {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::UnsupportedMediaType))
    }
}

/// 大文字小文字を問わない `application/json`。付け足しがあってもよい。
pub fn is_json(content_type: &str) -> bool {
    let media = content_type.split(';').next().unwrap_or_default().trim();
    media.eq_ignore_ascii_case("application/json")
}

/// 決まり5の前半: [`MAX_BODY`] を超える長さの宣言は、読む前に断る
/// (読むときにも上限を守らせる)。
pub fn check_length(headers: &HeaderMap) -> Result<(), ApiError> {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    match declared {
        Some(n) if n > MAX_BODY as u64 => Err(ApiError::new(ErrorCode::TooLarge)),
        _ => Ok(()),
    }
}

/// 決まり5の後半: 前後の空白を除いた指示の文。空ではなく、[`MAX_TEXT_CHARS`] 文字まで。
pub fn check_text(text: &str) -> Result<String, ApiError> {
    let t = text.trim();
    if t.is_empty() {
        return Err(ApiError::invalid("指示の文が空です"));
    }
    if t.chars().count() > MAX_TEXT_CHARS {
        return Err(ApiError::invalid("指示の文が長すぎます(4000文字まで)"));
    }
    Ok(t.to_owned())
}

/// かかる時間が長さだけで決まる等値の比較。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = u8::from(a.len() != b.len());
    // 期待する長さの分だけ比べ、手間が候補の値によらないようにする。
    for (i, x) in a.iter().enumerate() {
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// [`BadTokens::WINDOW`] の間に、応答を遅らせ始めるまでに許す失敗の数。
const FREE_FAILURES: usize = 5;
/// 一度に覚えておく接続元の数。
const MAX_SOURCES: usize = 64;

/// 接続元のアドレスごとの間違ったトークン。1分以内に [`FREE_FAILURES`] 回を超えると、
/// それ以降の401は [`BadTokens::DELAY`] 待たせる。メモリーには上限がある
/// (接続元は [`MAX_SOURCES`] まで、それぞれ数個の時刻)。
#[derive(Debug, Default)]
pub struct BadTokens {
    seen: HashMap<IpAddr, VecDeque<Instant>>,
}

impl BadTokens {
    pub const WINDOW: Duration = Duration::from_secs(60);
    pub const DELAY: Duration = Duration::from_secs(1);

    /// `now` に `source` から間違ったトークンが来たことを記録し、答えるまで待つ時間を返す。
    pub fn failed(&mut self, source: IpAddr, now: Instant) -> Duration {
        self.forget_old(now);
        if !self.seen.contains_key(&source) && self.seen.len() >= MAX_SOURCES {
            // 最後の失敗がいちばん古い接続元を忘れる。
            let oldest = self
                .seen
                .iter()
                .min_by_key(|(_, q)| q.back().copied())
                .map(|(ip, _)| *ip);
            if let Some(ip) = oldest {
                self.seen.remove(&ip);
            }
        }
        let q = self.seen.entry(source).or_default();
        q.push_back(now);
        while q.len() > FREE_FAILURES + 1 {
            q.pop_front();
        }
        if q.len() > FREE_FAILURES {
            Self::DELAY
        } else {
            Duration::ZERO
        }
    }

    fn forget_old(&mut self, now: Instant) {
        self.seen.retain(|_, q| {
            while q
                .front()
                .is_some_and(|t| now.saturating_duration_since(*t) > Self::WINDOW)
            {
                q.pop_front();
            }
            !q.is_empty()
        });
    }

    #[cfg(test)]
    fn sources(&self) -> usize {
        self.seen.len()
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use hyper::header::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(
                header::HeaderName::from_bytes(k.as_bytes()).expect("name"),
                HeaderValue::from_str(v).expect("value"),
            );
        }
        h
    }

    fn code(r: Result<(), ApiError>) -> Option<u16> {
        r.err().map(|e| e.status().as_u16())
    }

    #[test]
    fn host_must_be_loopback_with_this_port() {
        for ok in ["127.0.0.1:47821", "localhost:47821", "LocalHost:47821"] {
            assert_eq!(
                code(check_host(&headers(&[("host", ok)]), 47821)),
                None,
                "{ok}"
            );
        }
        for bad in [
            "127.0.0.1:47822",
            "127.0.0.1",
            "localhost",
            "evil.example:47821",
            "localhost.:47821",
            "127.0.0.2:47821",
            "[::1]:47821",
            "0.0.0.0:47821",
            "localhost:047821",
            "localhost:47821 ",
            "",
        ] {
            assert_eq!(
                code(check_host(&headers(&[("host", bad)]), 47821)),
                Some(403),
                "{bad:?}"
            );
        }
        assert_eq!(code(check_host(&HeaderMap::new(), 47821)), Some(403));
        let two = headers(&[("host", "localhost:1"), ("host", "localhost:1")]);
        assert_eq!(code(check_host(&two, 1)), Some(403));
    }

    #[test]
    fn browsers_and_preflights_are_refused() {
        let get = Method::GET;
        assert_eq!(code(check_not_browser(&get, &HeaderMap::new())), None);
        assert_eq!(
            code(check_not_browser(&get, &headers(&[("origin", "null")]))),
            Some(403)
        );
        assert_eq!(
            code(check_not_browser(
                &get,
                &headers(&[("sec-fetch-site", "same-origin")])
            )),
            Some(403)
        );
        assert_eq!(
            code(check_not_browser(&Method::OPTIONS, &HeaderMap::new())),
            Some(403)
        );
    }

    #[test]
    fn the_bearer_token_must_match() {
        let t = Token::generate().expect("token");
        let good = format!("Bearer {}", token_text(&t));
        assert_eq!(
            code(check_token(&headers(&[("authorization", &good)]), &t)),
            None
        );
        let lower = format!("bearer {}", token_text(&t));
        assert_eq!(
            code(check_token(&headers(&[("authorization", &lower)]), &t)),
            None
        );
        let other = Token::generate().expect("token");
        for bad in [
            format!("Bearer {}", token_text(&other)),
            format!("Basic {}", token_text(&t)),
            token_text(&t),
            "Bearer".to_owned(),
            "Bearer ".to_owned(),
        ] {
            assert_eq!(
                code(check_token(&headers(&[("authorization", &bad)]), &t)),
                Some(401),
                "{bad}"
            );
        }
        assert_eq!(code(check_token(&HeaderMap::new(), &t)), Some(401));
        let twice = headers(&[("authorization", &good), ("authorization", &good)]);
        assert_eq!(code(check_token(&twice, &t)), Some(401));
    }

    fn token_text(t: &Token) -> String {
        t.reveal_for_tests().to_owned()
    }

    #[test]
    fn posts_with_a_body_must_be_json() {
        let post = Method::POST;
        for ok in [
            "application/json",
            "application/json; charset=utf-8",
            "Application/JSON",
        ] {
            let h = headers(&[("content-type", ok), ("content-length", "2")]);
            assert_eq!(code(check_content_type(&post, &h)), None, "{ok}");
        }
        for bad in [
            "application/x-www-form-urlencoded",
            "text/plain",
            "application/jsonx",
            "multipart/form-data; boundary=x",
        ] {
            let h = headers(&[("content-type", bad), ("content-length", "2")]);
            assert_eq!(code(check_content_type(&post, &h)), Some(415), "{bad}");
        }
        let missing = headers(&[("content-length", "2")]);
        assert_eq!(code(check_content_type(&post, &missing)), Some(415));
        let chunked = headers(&[("transfer-encoding", "chunked")]);
        assert_eq!(code(check_content_type(&post, &chunked)), Some(415));
        // 本文がない(curl -X POST /v1/stop)か、POST でなければ、型は要らない。
        let empty = headers(&[("content-length", "0")]);
        assert_eq!(code(check_content_type(&post, &empty)), None);
        assert_eq!(code(check_content_type(&post, &HeaderMap::new())), None);
        assert_eq!(code(check_content_type(&Method::GET, &missing)), None);
    }

    #[test]
    fn a_declared_length_over_64_kib_is_refused() {
        let at = headers(&[("content-length", "65536")]);
        assert_eq!(code(check_length(&at)), None);
        let over = headers(&[("content-length", "65537")]);
        assert_eq!(code(check_length(&over)), Some(413));
    }

    #[test]
    fn text_is_trimmed_not_blank_and_at_most_4000_characters() {
        assert_eq!(check_text("  hi \n").ok().as_deref(), Some("hi"));
        assert!(check_text(" \t\n").is_err());
        let max = "あ".repeat(MAX_TEXT_CHARS);
        assert!(check_text(&max).is_ok(), "counted in characters, not bytes");
        let over = "a".repeat(MAX_TEXT_CHARS + 1);
        let e = check_text(&over).expect_err("too long");
        assert_eq!(e.status().as_u16(), 422);
    }

    #[test]
    fn constant_time_eq_is_plain_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"ab", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abc\0"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn repeated_wrong_tokens_slow_down_only_that_source_for_a_minute() {
        let mut bad = BadTokens::default();
        let a = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let b = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
        let t0 = Instant::now();
        for i in 0..5 {
            assert_eq!(bad.failed(a, t0 + Duration::from_secs(i)), Duration::ZERO);
        }
        assert_eq!(bad.failed(a, t0 + Duration::from_secs(5)), BadTokens::DELAY);
        assert_eq!(bad.failed(b, t0 + Duration::from_secs(5)), Duration::ZERO);
        // 続けて間違えてから1分たてば許す。
        let later = t0 + Duration::from_secs(5) + BadTokens::WINDOW + Duration::from_secs(1);
        assert_eq!(bad.failed(a, later), Duration::ZERO);
    }

    #[test]
    fn bad_token_memory_is_bounded() {
        let mut bad = BadTokens::default();
        let t0 = Instant::now();
        for i in 0..1000u32 {
            let ip = IpAddr::V4(Ipv4Addr::from(0x7f00_0000 + i));
            for _ in 0..20 {
                bad.failed(ip, t0);
            }
        }
        assert!(bad.sources() <= MAX_SOURCES);
        assert!(bad.seen.values().all(|q| q.len() <= FREE_FAILURES + 1));
    }
}
