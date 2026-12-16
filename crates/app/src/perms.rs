//! The Settings window's permission lines.

use vsa_macos::{PermissionNeeds, Permissions};

/// What the app uses: frames, input, and the tap behind the stop key. No
/// microphone yet.
pub const NEEDS: PermissionNeeds = PermissionNeeds {
    screen_recording: true,
    accessibility: true,
    input_monitoring: true,
    microphone: false,
};

fn word(state: Option<bool>) -> &'static str {
    match state {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown (Request asks for it)",
    }
}

/// One line per permission the app needs, e.g. `Screen Recording: on`.
pub fn permission_lines(p: &Permissions) -> Vec<String> {
    vec![
        format!("Screen Recording: {}", word(Some(p.screen_recording))),
        format!("Accessibility: {}", word(Some(p.accessibility))),
        format!("Input Monitoring: {}", word(p.input_monitoring)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_say_on_off_or_unknown() {
        let p = Permissions {
            screen_recording: true,
            accessibility: false,
            input_monitoring: None,
            microphone: None,
        };
        assert_eq!(
            permission_lines(&p),
            vec![
                "Screen Recording: on".to_owned(),
                "Accessibility: off".to_owned(),
                "Input Monitoring: unknown (Request asks for it)".to_owned(),
            ]
        );
        assert!(!vsa_macos::missing_permissions(&p, &NEEDS).is_empty());
    }

    #[test]
    fn everything_granted_without_a_microphone_is_enough() {
        let p = Permissions {
            screen_recording: true,
            accessibility: true,
            input_monitoring: Some(true),
            microphone: None,
        };
        assert!(vsa_macos::missing_permissions(&p, &NEEDS).is_empty());
    }
}
