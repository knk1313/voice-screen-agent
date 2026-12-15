//! Which privacy grants a run still lacks, all at once (review round 2,
//! L10: a first live run used to fail at the first missing grant, then at
//! the next, each time after a terminal restart). Platform-free.

use crate::Permissions;

/// What a run is going to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PermissionNeeds {
    /// ScreenCaptureKit or `screencapture` frames.
    pub screen_recording: bool,
    /// Posting input, reading other apps' accessibility trees.
    pub accessibility: bool,
    /// The listen-only tap behind the kill switch.
    pub input_monitoring: bool,
    /// Voice input.
    pub microphone: bool,
}

/// The privacy grants vsa uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionKind {
    ScreenRecording,
    Accessibility,
    InputMonitoring,
    Microphone,
}

/// One grant that is missing, in words for the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MissingPermission {
    pub kind: PermissionKind,
    /// "Screen Recording", "Accessibility", ...
    pub name: &'static str,
    /// Where to grant it.
    pub settings_pane: &'static str,
    /// The grant only takes effect after the terminal (or this app) is
    /// quit and reopened.
    pub needs_restart: bool,
}

const SCREEN: MissingPermission = MissingPermission {
    kind: PermissionKind::ScreenRecording,
    name: "Screen Recording",
    settings_pane: "System Settings > Privacy & Security > Screen & System Audio Recording",
    needs_restart: true,
};
const ACCESSIBILITY: MissingPermission = MissingPermission {
    kind: PermissionKind::Accessibility,
    name: "Accessibility",
    settings_pane: "System Settings > Privacy & Security > Accessibility",
    needs_restart: false,
};
const INPUT: MissingPermission = MissingPermission {
    kind: PermissionKind::InputMonitoring,
    name: "Input Monitoring",
    settings_pane: "System Settings > Privacy & Security > Input Monitoring",
    needs_restart: true,
};
const MICROPHONE: MissingPermission = MissingPermission {
    kind: PermissionKind::Microphone,
    name: "Microphone",
    settings_pane: "System Settings > Privacy & Security > Microphone",
    needs_restart: false,
};

/// Every grant in `needs` that `have` lacks, in a fixed order. The
/// microphone counts as missing only when it was refused: an undecided
/// microphone is asked for when the voice input starts (and waits for the
/// answer). An unknown Input Monitoring state counts as missing.
pub fn missing_permissions(have: &Permissions, needs: &PermissionNeeds) -> Vec<MissingPermission> {
    let mut out = Vec::new();
    if needs.screen_recording && !have.screen_recording {
        out.push(SCREEN);
    }
    if needs.accessibility && !have.accessibility {
        out.push(ACCESSIBILITY);
    }
    if needs.input_monitoring && have.input_monitoring != Some(true) {
        out.push(INPUT);
    }
    if needs.microphone && have.microphone == Some(false) {
        out.push(MICROPHONE);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r2_l10_every_missing_grant_is_listed_at_once() {
        let have = Permissions::default();
        let all = PermissionNeeds {
            screen_recording: true,
            accessibility: true,
            input_monitoring: true,
            microphone: true,
        };
        let names: Vec<&str> = missing_permissions(&have, &all)
            .iter()
            .map(|m| m.name)
            .collect();
        // An undecided microphone is asked for later, not listed.
        assert_eq!(
            names,
            vec!["Screen Recording", "Accessibility", "Input Monitoring"]
        );
        let refused_mic = Permissions {
            microphone: Some(false),
            ..Permissions::default()
        };
        assert!(
            missing_permissions(&refused_mic, &all)
                .iter()
                .any(|m| m.name == "Microphone")
        );
    }

    #[test]
    fn r2_l10_only_what_the_run_needs_is_listed() {
        let have = Permissions {
            screen_recording: true,
            accessibility: false,
            input_monitoring: Some(true),
            microphone: None,
        };
        let drive = PermissionNeeds {
            screen_recording: true,
            accessibility: true,
            input_monitoring: true,
            microphone: false,
        };
        assert_eq!(missing_permissions(&have, &drive), vec![ACCESSIBILITY]);
        assert!(missing_permissions(&have, &PermissionNeeds::default()).is_empty());
        let restart: Vec<PermissionKind> = missing_permissions(
            &Permissions::default(),
            &PermissionNeeds {
                screen_recording: true,
                accessibility: true,
                input_monitoring: true,
                microphone: false,
            },
        )
        .iter()
        .filter(|m| m.needs_restart)
        .map(|m| m.kind)
        .collect();
        assert_eq!(
            restart,
            vec![
                PermissionKind::ScreenRecording,
                PermissionKind::InputMonitoring
            ]
        );
    }
}
