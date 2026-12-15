//! Which app is the terminal that runs this process. Platform-free: the
//! macOS side gathers the clues (the parent-process chain, the environment,
//! the running apps) and this module decides.
//!
//! Terminals are identified by bundle identifier, never by display name:
//! `localizedName` is translated (Apple's Terminal is `ターミナル` on a
//! Japanese system), bundle identifiers are not.

use crate::AppInfo;

/// Most parent links followed before giving up (a loop guard).
const MAX_ANCESTORS: usize = 64;

/// `TERM_PROGRAM` values -> bundle identifiers of the apps that set them.
/// Only a fallback: the parent-process chain and `__CFBundleIdentifier`
/// come first. `vscode` is set by Visual Studio Code and its forks.
const TERM_PROGRAM_BUNDLES: &[(&str, &[&str])] = &[
    ("Apple_Terminal", &["com.apple.Terminal"]),
    ("iTerm.app", &["com.googlecode.iterm2"]),
    (
        "vscode",
        &[
            "com.microsoft.VSCode",
            "com.microsoft.VSCodeInsiders",
            "com.todesktop.230313mzl4w4u92",
            "com.vscodium",
            "com.exafunction.windsurf",
        ],
    ),
    ("WezTerm", &["com.github.wez.wezterm"]),
    ("ghostty", &["com.mitchellh.ghostty"]),
    ("WarpTerminal", &["dev.warp.Warp-Stable"]),
    ("Hyper", &["co.zeit.hyper"]),
    ("Tabby", &["org.tabby"]),
];

/// Bundle identifiers for a `TERM_PROGRAM` value we know.
pub fn term_program_bundles(term_program: &str) -> &'static [&'static str] {
    let t = term_program.trim();
    TERM_PROGRAM_BUNDLES
        .iter()
        .find(|(name, _)| *name == t)
        .map_or(&[], |(_, ids)| *ids)
}

/// True when both name a bundle and the bundles are the same app
/// (bundle identifiers compare case-insensitively).
pub fn same_bundle(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()),
        _ => false,
    }
}

/// The first ancestor of `start` (its parent, the parent's parent, ...)
/// that `app_of` recognises as a regular app: the "responsible" app a
/// shell runs under. Stops at launchd (pid 1), on a loop, or after
/// [`MAX_ANCESTORS`] steps. Under tmux or ssh the chain ends at launchd or
/// sshd without passing an app, and the answer is `None`.
pub fn first_app_ancestor(
    start: i32,
    parent_of: impl Fn(i32) -> Option<i32>,
    app_of: impl Fn(i32) -> Option<AppInfo>,
) -> Option<AppInfo> {
    let mut pid = start;
    let mut seen = Vec::new();
    for _ in 0..MAX_ANCESTORS {
        let parent = parent_of(pid)?;
        if parent <= 1 || seen.contains(&parent) {
            return None;
        }
        if let Some(app) = app_of(parent) {
            return Some(app);
        }
        seen.push(parent);
        pid = parent;
    }
    None
}

/// What is known about where this process runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostClues {
    /// The first regular app among our ancestors.
    pub ancestor_app: Option<AppInfo>,
    /// `__CFBundleIdentifier`: LaunchServices sets it for every app it
    /// starts, and the shells inside a terminal inherit it.
    pub cf_bundle_id: Option<String>,
    /// `TERM_PROGRAM`.
    pub term_program: Option<String>,
    /// `SSH_CONNECTION` is set: the environment describes the remote
    /// client's terminal, which is not an app on this Mac.
    pub over_ssh: bool,
}

/// The terminal app that runs this process: the ancestor app first, then
/// the app whose bundle identifier `__CFBundleIdentifier` names, then the
/// first running app for `TERM_PROGRAM`. `running` looks up a running app
/// by bundle identifier. Over ssh only the ancestor counts.
pub fn host_terminal_from(
    clues: &HostClues,
    running: impl Fn(&str) -> Option<AppInfo>,
) -> Option<AppInfo> {
    if let Some(app) = &clues.ancestor_app {
        return Some(app.clone());
    }
    if clues.over_ssh {
        return None;
    }
    let from_env = clues
        .cf_bundle_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(&running);
    if from_env.is_some() {
        return from_env;
    }
    let term = clues.term_program.as_deref()?;
    term_program_bundles(term).iter().find_map(|id| running(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(pid: i32, name: &str, bundle: &str) -> AppInfo {
        AppInfo {
            pid,
            name: name.to_owned(),
            bundle_id: Some(bundle.to_owned()),
        }
    }

    fn running(apps: Vec<AppInfo>) -> impl Fn(&str) -> Option<AppInfo> {
        move |id: &str| {
            apps.iter()
                .find(|a| same_bundle(a.bundle_id.as_deref(), Some(id)))
                .cloned()
        }
    }

    #[test]
    fn r2_h1_terminal_is_matched_by_bundle_id() {
        // A Japanese system: the display name is translated, the bundle
        // identifier is not.
        let terminal = app(300, "ターミナル", "com.apple.Terminal");
        let clues = HostClues {
            cf_bundle_id: Some("com.apple.Terminal".to_owned()),
            term_program: Some("Apple_Terminal".to_owned()),
            ..HostClues::default()
        };
        let found = host_terminal_from(&clues, running(vec![terminal.clone()]));
        assert_eq!(found, Some(terminal.clone()));
        let front = app(300, "Terminal", "COM.APPLE.TERMINAL");
        assert!(front.same_app(&terminal));
        let other = app(301, "ターミナル", "com.apple.TextEdit");
        assert!(!other.same_app(&terminal));
    }

    #[test]
    fn r2_h1_term_program_is_only_a_fallback_and_maps_to_bundle_ids() {
        assert_eq!(
            term_program_bundles("Apple_Terminal"),
            &["com.apple.Terminal"]
        );
        assert!(term_program_bundles("vscode").contains(&"com.microsoft.VSCode"));
        assert!(term_program_bundles("tmux").is_empty());
        let iterm = app(5, "iTerm2", "com.googlecode.iterm2");
        let code = app(6, "Code", "com.microsoft.VSCode");
        let clues = HostClues {
            term_program: Some("vscode".to_owned()),
            ..HostClues::default()
        };
        assert_eq!(
            host_terminal_from(&clues, running(vec![iterm.clone(), code.clone()])),
            Some(code)
        );
        // __CFBundleIdentifier wins over TERM_PROGRAM (tmux started from
        // one terminal, attached from another, keeps a stale TERM_PROGRAM).
        let clues = HostClues {
            cf_bundle_id: Some("com.googlecode.iterm2".to_owned()),
            term_program: Some("vscode".to_owned()),
            ..HostClues::default()
        };
        assert_eq!(
            host_terminal_from(&clues, running(vec![iterm.clone()])),
            Some(iterm)
        );
        let unknown = HostClues {
            term_program: Some("kitty-unknown".to_owned()),
            ..HostClues::default()
        };
        assert_eq!(host_terminal_from(&unknown, running(Vec::new())), None);
    }

    #[test]
    fn r2_h1_the_ancestor_app_wins_and_ssh_ignores_the_environment() {
        let ghostty = app(40, "Ghostty", "com.mitchellh.ghostty");
        let clues = HostClues {
            ancestor_app: Some(ghostty.clone()),
            cf_bundle_id: Some("com.apple.Terminal".to_owned()),
            ..HostClues::default()
        };
        let terminal = app(300, "Terminal", "com.apple.Terminal");
        assert_eq!(
            host_terminal_from(&clues, running(vec![terminal.clone()])),
            Some(ghostty)
        );
        let ssh = HostClues {
            cf_bundle_id: Some("com.apple.Terminal".to_owned()),
            term_program: Some("Apple_Terminal".to_owned()),
            over_ssh: true,
            ..HostClues::default()
        };
        assert_eq!(host_terminal_from(&ssh, running(vec![terminal])), None);
    }

    #[test]
    fn r2_h1_ancestor_walk_finds_the_responsible_app_and_stops_safely() {
        // vsa (100) <- zsh (90) <- login (80) <- Terminal (70) <- launchd.
        let parents = |p: i32| match p {
            100 => Some(90),
            90 => Some(80),
            80 => Some(70),
            70 => Some(1),
            _ => None,
        };
        let apps = |p: i32| (p == 70).then(|| app(70, "Terminal", "com.apple.Terminal"));
        assert_eq!(
            first_app_ancestor(100, parents, apps).map(|a| a.pid),
            Some(70)
        );
        // tmux: the server's parent is launchd, no app on the way.
        let tmux = |p: i32| match p {
            100 => Some(90),
            90 => Some(1),
            _ => None,
        };
        assert_eq!(first_app_ancestor(100, tmux, |_| None), None);
        // A loop in the table never hangs.
        let looped = |p: i32| Some(if p == 10 { 11 } else { 10 });
        assert_eq!(first_app_ancestor(10, looped, |_| None), None);
        // An unreadable parent ends the walk.
        assert_eq!(first_app_ancestor(100, |_| None, |_| None), None);
    }

    #[test]
    fn r2_h1_same_bundle_needs_two_identifiers() {
        assert!(same_bundle(
            Some("com.apple.Terminal"),
            Some("com.apple.terminal")
        ));
        assert!(!same_bundle(None, Some("com.apple.Terminal")));
        assert!(!same_bundle(Some(""), Some("")));
        assert!(!same_bundle(None, None));
    }
}
