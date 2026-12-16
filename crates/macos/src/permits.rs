//! 実行にまだ足りないプライバシーの許可を、一度にまとめて挙げる(そうしないと、最初の
//! live 実行は最初に足りない許可で失敗し、次の許可でまた失敗し、そのたびに
//! ターミナルの再起動が要る)。プラットフォーム非依存。

use crate::Permissions;

/// 実行が使おうとするもの。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PermissionNeeds {
    /// ScreenCaptureKit または `screencapture` のフレーム。
    pub screen_recording: bool,
    /// 入力の post と、他のアプリの accessibility ツリーの読み取り。
    pub accessibility: bool,
    /// キルスイッチの裏にある listen-only の tap。
    pub input_monitoring: bool,
    /// 音声入力。
    pub microphone: bool,
}

/// vsa が使うプライバシーの許可。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PermissionKind {
    ScreenRecording,
    Accessibility,
    InputMonitoring,
    Microphone,
}

/// 不足している許可1つ。ターミナル向けの言葉で表す。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MissingPermission {
    pub kind: PermissionKind,
    /// "Screen Recording"、"Accessibility" など。
    pub name: &'static str,
    /// 許可する場所。
    pub settings_pane: &'static str,
    /// この許可は、ターミナル(またはこのアプリ)を終了して開き直した後でないと
    /// 有効にならない。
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

/// `needs` のうち `have` に足りない許可すべてを、固定の順序で返す。マイクは、
/// 拒否されたときだけ不足として数える。未決定のマイクは、音声入力が始まるときに
/// 要求される(そして答えを待つ)。Input Monitoring の状態が不明な場合は、不足として
/// 数える。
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
    fn every_missing_grant_is_listed_at_once() {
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
        // 未決定のマイクは後で要求するので、挙げない。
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
    fn only_what_the_run_needs_is_listed() {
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
