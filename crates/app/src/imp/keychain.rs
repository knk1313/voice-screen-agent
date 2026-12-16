//! The macOS Keychain as a [`KeyStore`]: generic passwords under the
//! service [`KEYCHAIN_SERVICE`], one per account (the key's variable name).
//!
//! Uses the Security framework (`SecItemAdd`, `SecItemCopyMatching`,
//! `SecItemUpdate`, `SecItemDelete`) through the `security-framework`
//! crate, so the secret never appears on a command line. Error messages
//! carry the status code and Apple's description, never the secret.

use security_framework::base::Error;
use security_framework::passwords::{
    PasswordOptions, delete_generic_password, generic_password, set_generic_password,
};

use crate::keys::{ApiKey, KEYCHAIN_SERVICE, KeyError, KeyStore};

/// `errSecItemNotFound`.
const ITEM_NOT_FOUND: i32 = -25300;

#[derive(Debug, Default)]
pub struct Keychain;

fn describe(e: Error) -> KeyError {
    let text = e.message().unwrap_or_else(|| "unknown error".to_owned());
    KeyError(crate::text::one_line(
        &format!("Keychain error {}: {text}", e.code()),
        200,
    ))
}

impl KeyStore for Keychain {
    fn get(&self, account: &str) -> Result<Option<ApiKey>, KeyError> {
        match generic_password(PasswordOptions::new_generic_password(
            KEYCHAIN_SERVICE,
            account,
        )) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Ok(ApiKey::new(&text)),
                Err(_) => Err(KeyError("the stored key is not text".into())),
            },
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(describe(e)),
        }
    }

    fn set(&self, account: &str, key: &ApiKey) -> Result<(), KeyError> {
        set_generic_password(KEYCHAIN_SERVICE, account, key.expose().as_bytes()).map_err(describe)
    }

    fn delete(&self, account: &str) -> Result<(), KeyError> {
        match delete_generic_password(KEYCHAIN_SERVICE, account) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(()),
            Err(e) => Err(describe(e)),
        }
    }
}
