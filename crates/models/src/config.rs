//! モデルの設定: ベンダーごとのキーを入れる環境変数、各ベンダーの接続先、待ち時間。
//!
//! config はキーを持たない。持つのは変数の*名前*だけで、値は provider が呼び出しの
//! 時点で読む。そのため、エージェントの実行中にキーをローテーションしても反映され、
//! ここにあるものを `Debug` で出力しても安全である。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use vsa_types::ModelError;

type KeyFn = dyn Fn(&str) -> Option<String> + Send + Sync;

/// 環境変数の名前を値に解決する。
///
/// デフォルトではプロセスの環境を読む。組み込み側とテストは
/// [`ModelConfig::with_key_lookup`] で別の取得元に差し替えられる。キーの値がこの
/// crate に入る経路はここだけである。出力すると `KeySource(..)` と表示される。
#[derive(Clone)]
pub(crate) struct KeySource(Arc<KeyFn>);

impl KeySource {
    /// プロセスの環境から読む。
    pub(crate) fn env() -> Self {
        Self(Arc::new(|name| std::env::var(name).ok()))
    }

    /// 任意の関数から読む。
    pub(crate) fn from_fn(f: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// `name` の値を trim したもの。未設定または空白のみなら `None`。
    pub(crate) fn get(&self, name: &str) -> Option<String> {
        let value = (self.0)(name)?;
        let value = value.trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_owned())
        }
    }
}

impl fmt::Debug for KeySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeySource(..)")
    }
}

/// キーの環境変数、base URL の上書き、リクエストのタイムアウト。
///
/// `ModelConfig::default()` は何も読まない。環境変数は、リクエストを送るときに
/// 初めて参照する。
///
/// HTTP クライアントは最初のリクエスト時に遅延して1つだけ作り、この config
/// またはそのクローンから作った provider、decider、speech-to-text バックエンドの
/// すべてで共有する。これにより、接続と TLS セッションを使い回せる。クライアントは
/// リダイレクトを決して辿らない。キーを、ユーザーが指定していないホストに送っては
/// ならないためである。タイムアウトを変えると、返される config のために新しい
/// クライアントを作り直す。
#[derive(Clone, Debug)]
pub struct ModelConfig {
    key_envs: BTreeMap<String, String>,
    base_urls: BTreeMap<String, String>,
    timeout: Duration,
    keys: KeySource,
    client: Arc<OnceLock<reqwest::Client>>,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            key_envs: BTreeMap::new(),
            base_urls: BTreeMap::new(),
            timeout: Duration::from_secs(60),
            keys: KeySource::env(),
            client: Arc::default(),
        }
    }
}

fn norm(vendor: &str) -> String {
    vendor.trim().to_ascii_lowercase()
}

impl ModelConfig {
    /// `vendor` のキーに、デフォルトの代わりに環境変数 `env` を使う。
    pub fn with_key_env(mut self, vendor: &str, env: &str) -> Self {
        self.key_envs.insert(norm(vendor), env.to_owned());
        self
    }

    /// `vendor` のリクエストを、デフォルトのエンドポイントの代わりに `url` へ送る。
    ///
    /// Anthropic の base はホスト(`https://api.anthropic.com`)で、OpenAI 形式の
    /// ベンダーの base はバージョンまで含む(`.../v1`)。
    pub fn with_base_url(mut self, vendor: &str, url: &str) -> Self {
        self.base_urls
            .insert(norm(vendor), url.trim_end_matches('/').to_owned());
        self
    }

    /// レスポンスヘッダと、ストリームのチャンクの間を、どれだけ待つか。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        // 接続のタイムアウトはクライアントの一部である。
        self.client = Arc::default();
        self
    }

    /// キー名を、プロセスの環境の代わりに `f` で値に解決する。
    pub fn with_key_lookup(
        mut self,
        f: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.keys = KeySource::from_fn(f);
        self
    }

    /// リクエストのタイムアウト。
    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// キーの取得元(ハンドルであり、キーは持たない)。
    pub(crate) fn key_source(&self) -> KeySource {
        self.keys.clone()
    }

    /// 共有の HTTP クライアント。初めて使うときに作る。
    pub(crate) fn client(&self) -> Result<reqwest::Client, ModelError> {
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        let built = crate::http::build_client(self.timeout)?;
        // 2つのスレッドが同時に作ることがある。先に保存された方が採用され、両方の
        // 呼び出し側が同じクライアントを受け取る。
        let _ = self.client.set(built);
        self.client
            .get()
            .cloned()
            .ok_or_else(|| ModelError::Transport("HTTP client unavailable".into()))
    }

    #[cfg(test)]
    pub(crate) fn client_built(&self) -> bool {
        self.client.get().is_some()
    }

    #[cfg(test)]
    pub(crate) fn shares_client_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.client, &other.client)
    }

    /// `vendor` のキーを入れる環境変数の名前。キーが不要なベンダー(ローカルサーバー)
    /// では `None`。
    pub(crate) fn key_env(&self, vendor: &str) -> Option<String> {
        let vendor = norm(vendor);
        if let Some(env) = self.key_envs.get(&vendor) {
            return Some(env.clone());
        }
        let default = match vendor.as_str() {
            "anthropic" => "ANTHROPIC_API_KEY",
            "openai" => "OPENAI_API_KEY",
            "openrouter" => "OPENROUTER_API_KEY",
            "groq" => "GROQ_API_KEY",
            "openai-compatible" => "OPENAI_COMPATIBLE_API_KEY",
            _ => return None,
        };
        Some(default.to_owned())
    }

    /// `vendor` のエンドポイント。上書きがあればそれ、なければデフォルト、それも
    /// なければ `None`(`openai-compatible` にはデフォルトがない)。
    pub(crate) fn base_url(&self, vendor: &str) -> Option<String> {
        let vendor = norm(vendor);
        if let Some(url) = self.base_urls.get(&vendor) {
            return Some(url.clone());
        }
        let default = match vendor.as_str() {
            "anthropic" => "https://api.anthropic.com",
            "openai" => "https://api.openai.com/v1",
            "openrouter" => "https://openrouter.ai/api/v1",
            "groq" => "https://api.groq.com/openai/v1",
            "ollama" => "http://localhost:11434/v1",
            "lmstudio" => "http://localhost:1234/v1",
            _ => return None,
        };
        Some(default.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_overrides() {
        let cfg = ModelConfig::default();
        assert_eq!(
            cfg.key_env("anthropic").as_deref(),
            Some("ANTHROPIC_API_KEY")
        );
        assert_eq!(cfg.key_env("OpenAI").as_deref(), Some("OPENAI_API_KEY"));
        assert_eq!(cfg.key_env("ollama"), None);
        assert_eq!(
            cfg.base_url("ollama").as_deref(),
            Some("http://localhost:11434/v1")
        );
        assert_eq!(cfg.base_url("openai-compatible"), None);
        let cfg = cfg
            .with_key_env("anthropic", "MY_KEY")
            .with_base_url("openai-compatible", "http://h:1/v1/");
        assert_eq!(cfg.key_env("anthropic").as_deref(), Some("MY_KEY"));
        assert_eq!(
            cfg.base_url("openai-compatible").as_deref(),
            Some("http://h:1/v1")
        );
    }

    #[test]
    fn default_key_source_reads_the_environment_and_trims() {
        assert!(ModelConfig::default().key_source().get("PATH").is_some());
        assert!(
            ModelConfig::default()
                .key_source()
                .get("VSA_SURELY_UNSET_VAR_7731")
                .is_none()
        );
        let keys = KeySource::from_fn(|n| {
            Some(if n == "A" {
                " k \n".into()
            } else {
                "  ".into()
            })
        });
        assert_eq!(keys.get("A").as_deref(), Some("k"));
        assert_eq!(keys.get("B"), None);
    }

    #[test]
    fn debug_shows_no_key_values() {
        let cfg = ModelConfig::default().with_key_lookup(|_| Some("sk-secret-secret".into()));
        assert!(!format!("{cfg:?}").contains("secret"));
    }
}
