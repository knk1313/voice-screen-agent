//! Why a task could not start, and what to tell the user about it.
//!
//! [`StartError`] mirrors `vsa_runtime::RuntimeError` (the adapter in
//! `runner.rs` converts) plus the app's own failures, so the messages are
//! decided and tested here without the runtime.

use crate::text::one_line;

/// Longest error message shown.
pub const MAX_MESSAGE_CHARS: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The model needs a key and none is stored (or it is blank).
    MissingKey {
        env: String,
    },
    /// A privacy grant is missing: `what` names it, `fix` says where.
    Permission {
        what: String,
        fix: String,
    },
    Unsupported(String),
    /// The Keychain could not be read (locked, access refused).
    Keychain(String),
    Other(String),
}

/// One plain sentence for the panel.
pub fn message(e: &StartError) -> String {
    let text = match e {
        StartError::MissingKey { env } => {
            format!("Add your API key in Settings (the model needs {env}).")
        }
        StartError::Permission { what, fix } => {
            let fix = fix.trim();
            if fix.is_empty() {
                format!(
                    "Turn on {what} for VoiceScreenAgent in System Settings > Privacy & Security, then reopen the app."
                )
            } else {
                format!("Turn on {what} for VoiceScreenAgent: {fix}")
            }
        }
        StartError::Unsupported(why) => format!("This cannot run here: {why}"),
        StartError::Keychain(why) => {
            format!(
                "Could not read the API key from the Keychain ({why}). Open Settings and save it again."
            )
        }
        StartError::Other(why) => format!("Could not start: {why}"),
    };
    one_line(&text, MAX_MESSAGE_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_key_points_to_settings() {
        let m = message(&StartError::MissingKey {
            env: "ANTHROPIC_API_KEY".into(),
        });
        assert!(m.starts_with("Add your API key in Settings"), "{m}");
        assert!(m.contains("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn a_missing_permission_says_what_to_turn_on() {
        let m = message(&StartError::Permission {
            what: "Screen Recording".into(),
            fix: "System Settings > Privacy & Security > Screen & System Audio Recording".into(),
        });
        assert!(
            m.starts_with("Turn on Screen Recording for VoiceScreenAgent"),
            "{m}"
        );
        assert!(m.contains("Screen & System Audio Recording"));
        let bare = message(&StartError::Permission {
            what: "Accessibility".into(),
            fix: " ".into(),
        });
        assert!(bare.contains("Privacy & Security"), "{bare}");
    }

    #[test]
    fn messages_are_one_capped_line() {
        let m = message(&StartError::Other(format!(
            "line\nbreak {}",
            "x".repeat(1000)
        )));
        assert!(!m.contains('\n'));
        assert_eq!(m.chars().count(), MAX_MESSAGE_CHARS);
        assert!(message(&StartError::Unsupported("needs macOS".into())).contains("needs macOS"));
        assert!(message(&StartError::Keychain("locked".into())).contains("Keychain"));
    }
}
