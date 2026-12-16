//! API keys: a secret type that never prints, the store interface (the
//! macOS Keychain in the app, memory in tests) and the lookup the agent
//! runtime calls with an environment-variable name.
//!
//! Keys are stored per account, the account being the variable name the
//! model's vendor uses (`ANTHROPIC_API_KEY`). A key is read from the store
//! when a task starts and kept in memory only for the runtime's lookups.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

/// The Keychain service every key is stored under.
pub const KEYCHAIN_SERVICE: &str = "com.knk1313.voice-screen-agent";

/// Longest key accepted (keys are well under 1 KiB).
pub const MAX_KEY_CHARS: usize = 4096;

/// A secret. `Debug` and `Display` never show the value.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// A key from what the user typed: trimmed; `None` when blank.
    pub fn new(typed: &str) -> Option<Self> {
        let t = typed.trim();
        if t.is_empty() {
            None
        } else {
            Some(Self(t.to_owned()))
        }
    }

    /// The secret itself: only for the store and the model's request.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(..)")
    }
}

impl fmt::Display for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(hidden)")
    }
}

/// Why a typed key cannot be saved.
pub fn check_typed_key(typed: &str) -> Result<ApiKey, String> {
    let Some(key) = ApiKey::new(typed) else {
        return Err("The key is empty.".into());
    };
    if key.expose().chars().count() > MAX_KEY_CHARS {
        return Err("That key is too long.".into());
    }
    if key
        .expose()
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("A key is one word: no spaces or line breaks.".into());
    }
    Ok(key)
}

/// A store error, in words that never contain the secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyError(pub String);

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where keys are kept.
pub trait KeyStore: Send + Sync {
    /// `Ok(None)` when there is no key for `account`.
    fn get(&self, account: &str) -> Result<Option<ApiKey>, KeyError>;
    /// Create or replace.
    fn set(&self, account: &str, key: &ApiKey) -> Result<(), KeyError>;
    /// Removing a key that is not there is fine.
    fn delete(&self, account: &str) -> Result<(), KeyError>;
}

/// Keys in memory, for tests.
#[cfg(test)]
#[derive(Debug, Default)]
pub struct MemoryStore {
    keys: Mutex<HashMap<String, ApiKey>>,
}

#[cfg(test)]
impl MemoryStore {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, ApiKey>> {
        self.keys.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
impl KeyStore for MemoryStore {
    fn get(&self, account: &str) -> Result<Option<ApiKey>, KeyError> {
        Ok(self.lock().get(account).cloned())
    }

    fn set(&self, account: &str, key: &ApiKey) -> Result<(), KeyError> {
        self.lock().insert(account.to_owned(), key.clone());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), KeyError> {
        self.lock().remove(account);
        Ok(())
    }
}

/// Keys read for the runtime: filled at task start, read by the lookup.
/// Never printed.
#[derive(Default)]
pub struct KeyCache {
    keys: Mutex<HashMap<String, ApiKey>>,
}

impl fmt::Debug for KeyCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeyCache(..)")
    }
}

impl KeyCache {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, ApiKey>> {
        self.keys.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forget every key, then keep `account`'s.
    pub fn replace(&self, account: &str, key: ApiKey) {
        let mut keys = self.lock();
        keys.clear();
        keys.insert(account.to_owned(), key);
    }

    pub fn clear(&self) {
        self.lock().clear();
    }

    /// The runtime's key lookup: the cached key for `env`, else the process
    /// environment (useful when the binary is started from a terminal).
    pub fn lookup(&self, env: &str) -> Option<String> {
        if let Some(k) = self.lock().get(env) {
            return Some(k.expose().to_owned());
        }
        std::env::var(env).ok().filter(|v| !v.trim().is_empty())
    }
}

/// What a task start needs from the store: the key for `account`, or why
/// not. `None` account (a keyless model): nothing to read.
pub fn key_for_task(
    store: &dyn KeyStore,
    account: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<(String, ApiKey)>, crate::errors::StartError> {
    let Some(account) = account else {
        return Ok(None);
    };
    match store.get(account) {
        Ok(Some(key)) => Ok(Some((account.to_owned(), key))),
        Ok(None) => match env(account).as_deref().and_then(ApiKey::new) {
            Some(key) => Ok(Some((account.to_owned(), key))),
            None => Err(crate::errors::StartError::MissingKey {
                env: account.to_owned(),
            }),
        },
        Err(e) => Err(crate::errors::StartError::Keychain(e.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::StartError;

    #[test]
    fn a_key_never_prints() {
        let k = ApiKey::new("  sk-secret-123 ").unwrap_or_else(|| ApiKey(String::new()));
        assert_eq!(k.expose(), "sk-secret-123");
        assert!(!format!("{k:?} {k}").contains("secret"));
        let cache = KeyCache::default();
        cache.replace("X", k);
        assert!(!format!("{cache:?}").contains("secret"));
    }

    #[test]
    fn typed_keys_are_checked() {
        assert!(check_typed_key("   ").is_err());
        assert!(check_typed_key("two words").is_err());
        assert!(check_typed_key(&"k".repeat(MAX_KEY_CHARS + 1)).is_err());
        assert_eq!(
            check_typed_key(" sk-1 ").map(|k| k.expose().to_owned()),
            Ok("sk-1".into())
        );
    }

    #[test]
    fn the_memory_store_sets_gets_and_deletes() {
        let s = MemoryStore::default();
        assert_eq!(s.get("A"), Ok(None));
        let k = check_typed_key("v1").unwrap_or_else(|_| ApiKey("x".into()));
        assert!(s.set("A", &k).is_ok());
        assert_eq!(s.get("A"), Ok(Some(k)));
        assert!(s.delete("A").is_ok());
        assert!(s.delete("A").is_ok());
        assert_eq!(s.get("A"), Ok(None));
    }

    #[test]
    fn the_cache_serves_the_runtime_and_forgets_old_keys() {
        let cache = KeyCache::default();
        cache.replace("VSA_TEST_KEY_A", ApiKey("one".into()));
        assert_eq!(cache.lookup("VSA_TEST_KEY_A").as_deref(), Some("one"));
        cache.replace("VSA_TEST_KEY_B", ApiKey("two".into()));
        assert_eq!(cache.lookup("VSA_TEST_KEY_A"), None);
        assert_eq!(cache.lookup("VSA_TEST_KEY_B").as_deref(), Some("two"));
        cache.clear();
        assert_eq!(cache.lookup("VSA_TEST_KEY_B"), None);
    }

    #[test]
    fn a_task_gets_the_stored_key_or_a_plain_reason() {
        let s = MemoryStore::default();
        let no_env = |_: &str| None;
        assert_eq!(key_for_task(&s, None, no_env), Ok(None));
        assert_eq!(
            key_for_task(&s, Some("ANTHROPIC_API_KEY"), no_env),
            Err(StartError::MissingKey {
                env: "ANTHROPIC_API_KEY".into()
            })
        );
        let from_env = key_for_task(&s, Some("ANTHROPIC_API_KEY"), |_| Some(" envkey ".into()));
        assert!(matches!(from_env, Ok(Some((_, ref k))) if k.expose() == "envkey"));
        let _ = s.set("ANTHROPIC_API_KEY", &ApiKey("stored".into()));
        let stored = key_for_task(&s, Some("ANTHROPIC_API_KEY"), |_| Some("envkey".into()));
        assert!(
            matches!(stored, Ok(Some((ref a, ref k))) if a == "ANTHROPIC_API_KEY" && k.expose() == "stored")
        );
    }

    struct Broken;
    impl KeyStore for Broken {
        fn get(&self, _: &str) -> Result<Option<ApiKey>, KeyError> {
            Err(KeyError("locked".into()))
        }
        fn set(&self, _: &str, _: &ApiKey) -> Result<(), KeyError> {
            Err(KeyError("locked".into()))
        }
        fn delete(&self, _: &str) -> Result<(), KeyError> {
            Err(KeyError("locked".into()))
        }
    }

    #[test]
    fn a_store_failure_is_a_keychain_error() {
        assert_eq!(
            key_for_task(&Broken, Some("A"), |_| None),
            Err(StartError::Keychain("locked".into()))
        );
    }
}
