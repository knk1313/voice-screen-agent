//! このプロセスを動かしているターミナルがどのアプリか。プラットフォーム非依存。
//! macOS 側が手がかり(親プロセスのチェーン、環境変数、実行中のアプリ)を集め、
//! このモジュールが判断する。
//!
//! ターミナルは bundle identifier で識別し、表示名では決して識別しない。
//! `localizedName` は翻訳される(Apple の Terminal は日本語のシステムでは `ターミナル`)が、
//! bundle identifier は翻訳されない。

use crate::AppInfo;

/// 諦めるまでにたどる親リンクの最大数(ループ防止)。
const MAX_ANCESTORS: usize = 64;

/// `TERM_PROGRAM` の値から、それを設定するアプリの bundle identifier へ。
/// あくまでフォールバックで、親プロセスのチェーンと `__CFBundleIdentifier` が先に
/// 来る。`vscode` は Visual Studio Code とそのフォークが設定する。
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

/// 既知の `TERM_PROGRAM` の値に対応する bundle identifier。
pub fn term_program_bundles(term_program: &str) -> &'static [&'static str] {
    let t = term_program.trim();
    TERM_PROGRAM_BUNDLES
        .iter()
        .find(|(name, _)| *name == t)
        .map_or(&[], |(_, ids)| *ids)
}

/// 両方が bundle を指していて、同じアプリの bundle であれば true
/// (bundle identifier は大文字小文字を区別せずに比べる)。
pub fn same_bundle(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()),
        _ => false,
    }
}

/// `start` の最初の祖先(親、親の親、...)のうち、`app_of` が通常のアプリと認識する
/// もの。シェルが属する「責任を持つ」アプリである。launchd(pid 1)、ループ、
/// [`MAX_ANCESTORS`] ステップのいずれかで止まる。tmux や ssh の下では、チェーンは
/// アプリを通らずに launchd や sshd で終わり、答えは `None` になる。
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

/// このプロセスがどこで動いているかについて分かっていること。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostClues {
    /// 祖先のうち最初の通常アプリ。
    pub ancestor_app: Option<AppInfo>,
    /// `__CFBundleIdentifier`。LaunchServices が起動するすべてのアプリに設定し、
    /// ターミナルの中のシェルがそれを継承する。
    pub cf_bundle_id: Option<String>,
    /// `TERM_PROGRAM`。
    pub term_program: Option<String>,
    /// `SSH_CONNECTION` が設定されている。環境変数が表すのはリモートクライアントの
    /// ターミナルで、この Mac 上のアプリではない。
    pub over_ssh: bool,
}

/// このプロセスを動かしているターミナルアプリ。まず祖先のアプリ、次に
/// `__CFBundleIdentifier` が指す bundle identifier のアプリ、次に `TERM_PROGRAM` に
/// 対応する最初の実行中のアプリ。`running` は bundle identifier で実行中のアプリを
/// 探す。ssh 越しでは、祖先だけを見る。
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
    fn terminal_is_matched_by_bundle_id() {
        // 日本語のシステム。表示名は翻訳されるが、bundle identifier は翻訳されない。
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
    fn term_program_is_only_a_fallback_and_maps_to_bundle_ids() {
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
        // __CFBundleIdentifier は TERM_PROGRAM に優先する(あるターミナルから起動した
        // tmux に別のターミナルから attach すると、古い TERM_PROGRAM が残る)。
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
    fn the_ancestor_app_wins_and_ssh_ignores_the_environment() {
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
    fn ancestor_walk_finds_the_responsible_app_and_stops_safely() {
        // vsa (100) <- zsh (90) <- login (80) <- Terminal (70) <- launchd。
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
        // tmux: サーバーの親は launchd で、途中にアプリはない。
        let tmux = |p: i32| match p {
            100 => Some(90),
            90 => Some(1),
            _ => None,
        };
        assert_eq!(first_app_ancestor(100, tmux, |_| None), None);
        // テーブルにループがあっても、ハングしない。
        let looped = |p: i32| Some(if p == 10 { 11 } else { 10 });
        assert_eq!(first_app_ancestor(10, looped, |_| None), None);
        // 読めない親があれば、そこで走査は終わる。
        assert_eq!(first_app_ancestor(100, |_| None, |_| None), None);
    }

    #[test]
    fn same_bundle_needs_two_identifiers() {
        assert!(same_bundle(
            Some("com.apple.Terminal"),
            Some("com.apple.terminal")
        ));
        assert!(!same_bundle(None, Some("com.apple.Terminal")));
        assert!(!same_bundle(Some(""), Some("")));
        assert!(!same_bundle(None, None));
    }
}
