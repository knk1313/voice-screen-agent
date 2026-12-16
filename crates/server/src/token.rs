//! APIのトークン。OSの乱数32バイトを、パディングなしの base64url(43文字)にしたもの。
//! 状態のフォルダーの `api-token` に置く(所有者だけが読め、まとめて書く)。最初の起動で作り、
//! 形が正しい間は使い回す。[`rotate`] で作り直す。
//!
//! 値は表示しない。[`Token`] は `Display` を持たず、`Debug` は値を隠す。

use std::fmt;
use std::io;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::state::{ensure_dir, write_private};

/// 状態のフォルダーにあるトークンのファイル。
pub const TOKEN_FILE: &str = "api-token";
/// トークンの乱数のバイト数。
const TOKEN_BYTES: usize = 32;
/// 符号化したトークンの文字数。
pub const TOKEN_CHARS: usize = 43;

/// 呼び出し側が `Authorization: Bearer <token>` で送る秘密。
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(hidden)")
    }
}

impl Token {
    /// OSの乱数から作った新しいトークン。
    pub fn generate() -> io::Result<Self> {
        let mut bytes = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes)
            .map_err(|e| io::Error::other(format!("no random numbers from the OS: {e}")))?;
        Ok(Self(URL_SAFE_NO_PAD.encode(bytes)))
    }

    /// トークンのファイルの中身が正しい形のトークンならそれを返す(前後の空白は可)。
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim();
        well_formed(t).then(|| Self(t.to_owned()))
    }

    /// 呼び出し側が送った値と、違う位置によらない時間で比べる。
    pub fn matches(&self, candidate: &str) -> bool {
        crate::guards::constant_time_eq(self.0.as_bytes(), candidate.as_bytes())
    }

    /// `port` のサーバーが vsa のサーバーかを尋ねるリクエストの原文(起動時の確認)。
    /// ループバックのアドレスにだけ送る。
    pub(crate) fn health_request(&self, port: u16) -> String {
        format!(
            "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\n\
             Connection: close\r\n\r\n",
            self.0
        )
    }

    #[cfg(test)]
    pub(crate) fn reveal_for_tests(&self) -> &str {
        &self.0
    }

    fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// base64url の文字で43文字、復号すると32バイトになること。
fn well_formed(t: &str) -> bool {
    t.len() == TOKEN_CHARS
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && URL_SAFE_NO_PAD
            .decode(t)
            .is_ok_and(|b| b.len() == TOKEN_BYTES)
}

/// `dir` のトークン。なければ、または形が違えば作って書く。
pub fn load_or_create(dir: &Path) -> io::Result<Token> {
    ensure_dir(dir)?;
    let path = dir.join(TOKEN_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            if let Some(t) = Token::parse(&text) {
                tighten(&path)?;
                return Ok(t);
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    rotate(dir)
}

/// 新しいトークンを `dir` に書いて返す。
pub fn rotate(dir: &Path) -> io::Result<Token> {
    ensure_dir(dir)?;
    let t = Token::generate()?;
    write_private(dir, TOKEN_FILE, t.as_bytes())?;
    Ok(t)
}

/// ほかの人も読めるようにされたトークンのファイルは、所有者だけに戻す。
#[cfg(unix)]
fn tighten(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
    if mode != 0o600 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn tighten(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::temp_dir;

    #[test]
    fn tokens_are_43_base64url_characters_and_differ() {
        let a = Token::generate().expect("token");
        let b = Token::generate().expect("token");
        assert_eq!(a.0.len(), TOKEN_CHARS);
        assert!(well_formed(&a.0));
        assert_ne!(a, b);
        assert!(!a.0.contains('=') && !a.0.contains('+') && !a.0.contains('/'));
    }

    #[test]
    fn debug_hides_the_value() {
        let t = Token::generate().expect("token");
        let shown = format!("{t:?}");
        assert!(!shown.contains(&t.0), "{shown}");
        assert_eq!(shown, "Token(hidden)");
    }

    #[test]
    fn parse_takes_only_well_formed_tokens() {
        let t = Token::generate().expect("token");
        assert_eq!(Token::parse(&format!("  {}\n", t.0)), Some(t.clone()));
        assert_eq!(Token::parse(""), None);
        assert_eq!(Token::parse(&t.0[..42]), None);
        assert_eq!(Token::parse(&format!("{}A", t.0)), None);
        assert_eq!(Token::parse(&format!("{}=", &t.0[..42])), None);
        assert_eq!(Token::parse(&"+".repeat(43)), None);
    }

    #[test]
    fn matches_needs_the_exact_value() {
        let t = Token::generate().expect("token");
        assert!(t.matches(&t.0));
        assert!(!t.matches(""));
        assert!(!t.matches(&t.0[..42]));
        assert!(!t.matches(&format!("{} ", t.0)));
        let mut other = t.0.clone().into_bytes();
        other[0] = if other[0] == b'A' { b'B' } else { b'A' };
        assert!(!t.matches(&String::from_utf8(other).expect("ascii")));
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_made_once_owner_only_and_reused_then_rotated() {
        use crate::state::tests::mode;
        let dir = temp_dir("token");
        let first = load_or_create(&dir).expect("create");
        let path = dir.join(TOKEN_FILE);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read").len(),
            TOKEN_CHARS
        );
        assert_eq!(load_or_create(&dir).expect("reuse"), first);
        let second = rotate(&dir).expect("rotate");
        assert_ne!(second, first);
        assert_eq!(load_or_create(&dir).expect("reuse"), second);
        assert_eq!(mode(&path), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_malformed_file_is_replaced_and_a_wide_mode_narrowed() {
        use crate::state::tests::mode;
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("token-bad");
        ensure_dir(&dir).expect("dir");
        let path = dir.join(TOKEN_FILE);
        std::fs::write(&path, "short").expect("write");
        let t = load_or_create(&dir).expect("replace");
        assert_eq!(
            Token::parse(&std::fs::read_to_string(&path).expect("read")),
            Some(t.clone())
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(load_or_create(&dir).expect("reuse"), t);
        assert_eq!(mode(&path), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
