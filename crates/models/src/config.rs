//! Model configuration: which environment variable holds each vendor's key,
//! where each vendor lives, and how long to wait.
//!
//! The config never holds a key. It holds the *name* of the variable, and the
//! providers read the value at call time, so a key rotated while the agent is
//! running is picked up and a `Debug` print of anything here is safe.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use vsa_types::ModelError;

type KeyFn = dyn Fn(&str) -> Option<String> + Send + Sync;

/// Resolves an environment-variable name to its value.
///
/// The default reads the process environment. Embedders and tests can swap in
/// another source with [`ModelConfig::with_key_lookup`]; this is the only way
/// a key value enters this crate. It prints as `KeySource(..)`.
#[derive(Clone)]
pub(crate) struct KeySource(Arc<KeyFn>);

impl KeySource {
    /// Read from the process environment.
    pub(crate) fn env() -> Self {
        Self(Arc::new(|name| std::env::var(name).ok()))
    }

    /// Read from a custom function.
    pub(crate) fn from_fn(f: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// The trimmed value of `name`; `None` when unset or blank.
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

/// Key environment variables, base-URL overrides and the request timeout.
///
/// `ModelConfig::default()` reads nothing: environment variables are looked up
/// only when a request is made.
///
/// One HTTP client is built lazily, on the first request, and shared by every
/// provider, decider and speech-to-text backend created from this config or a
/// clone of it, so they reuse connections and TLS sessions. The client never
/// follows redirects: a key must not travel to a host the user did not name.
/// Changing the timeout starts a fresh client for the returned config.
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
    /// Use environment variable `env` for `vendor`'s key instead of the default.
    pub fn with_key_env(mut self, vendor: &str, env: &str) -> Self {
        self.key_envs.insert(norm(vendor), env.to_owned());
        self
    }

    /// Send `vendor`'s requests to `url` instead of its default endpoint.
    ///
    /// Anthropic's base is the host (`https://api.anthropic.com`); the
    /// OpenAI-style vendors' bases include the version (`.../v1`).
    pub fn with_base_url(mut self, vendor: &str, url: &str) -> Self {
        self.base_urls
            .insert(norm(vendor), url.trim_end_matches('/').to_owned());
        self
    }

    /// How long to wait for response headers and between streamed chunks.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        // The connect timeout is part of the client.
        self.client = Arc::default();
        self
    }

    /// Resolve key names to values with `f` instead of the process environment.
    pub fn with_key_lookup(
        mut self,
        f: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.keys = KeySource::from_fn(f);
        self
    }

    /// The request timeout.
    pub(crate) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The key source (a handle; it holds no key).
    pub(crate) fn key_source(&self) -> KeySource {
        self.keys.clone()
    }

    /// The shared HTTP client, built on first use.
    pub(crate) fn client(&self) -> Result<reqwest::Client, ModelError> {
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        let built = crate::http::build_client(self.timeout)?;
        // Two threads may both build one; the first stored wins and both
        // callers get the same client.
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

    /// Name of the environment variable that holds `vendor`'s key, or `None`
    /// for vendors that do not need one (local servers).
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

    /// The endpoint for `vendor`: the override, else the default, else `None`
    /// (`openai-compatible` has no default).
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
