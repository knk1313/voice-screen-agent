//! どのアプリがエージェントの入力を受け取ることになるかを、vsa を動かしている端末
//! と比べる。
//!
//! アプリは、pid と bundle identifier で識別する(`vsa_macos::AppInfo::same_app`)。
//! 表示名では決して識別しない。名前は翻訳されるためである(Apple の Terminal は、
//! 日本語のシステムでは「ターミナル」になる)。ホスト端末は
//! `vsa_macos::host_terminal()`(親プロセスの連鎖、次に `__CFBundleIdentifier`、
//! 次に `TERM_PROGRAM`)から、live の実行ではさらに、開始時の "yes" を入力したとき
//! に最前面にあったアプリから求める。「判別できない」は、常に「端末が最前面にある」
//! と同じに扱う。
//!
//! 安全ゲートは、同じ端末のルールをすべてのコマンドに適用する
//! (`GateConfig::own_terminal` と `BrainDeps::receiver`)。ここでの検査は、実行の
//! 開始時、background の対象、確認後にアプリへ戻るときのためのものである。

use vsa_macos::AppInfo;
use vsa_safety::is_terminal_app;
use vsa_types::AppRef;

use crate::term::shown;

/// vsa を動かしている端末について分かっていること。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostTerminal {
    /// 端末のアプリ。見つかった場合のみ。
    pub app: Option<AppInfo>,
    /// 開始時の "yes" を入力したときに最前面にあったアプリ(ユーザーが回答した端末)の
    /// pid。分かっている場合のみ。
    pub answered_in: Option<i32>,
}

/// エージェントの入力が、vsa を動かしている端末に入るかどうか。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    /// 別のアプリで、正体不明の端末ではない。
    Clear,
    /// vsa を動かしている端末(表示名で示す)。
    Terminal(String),
    /// 判別できない。その理由。`Terminal` と同じに扱う。
    Unknown(String),
}

impl HostTerminal {
    /// このプロセスのホスト端末(まだ "yes" はない)。
    pub fn detect() -> Self {
        Self {
            app: vsa_macos::host_terminal(),
            answered_in: None,
        }
    }

    /// 開始時の "yes" が来たときに最前面にあったアプリを記録する。ssh 越しでは無視する。
    /// ユーザーは別のマシンの端末で答えているため。
    pub fn answered(&mut self, front: Option<&AppInfo>, over_ssh: bool) {
        if !over_ssh {
            self.answered_in = front.map(|a| a.pid);
        }
    }

    /// ゲートが決して入力を送ってはならない pid(`GateConfig::own_terminal`): ホスト端末と、
    /// "yes" を入力したアプリ(tmux を別の端末からアタッチしているときは、両者が異なる)。
    /// `--allow-terminal-focus` のときは空。
    pub fn own_pids(&self, allow_terminal_focus: bool) -> Vec<i32> {
        if allow_terminal_focus {
            return Vec::new();
        }
        let mut pids: Vec<i32> = self.app.iter().map(|a| a.pid).collect();
        if let Some(pid) = self.answered_in
            && !pids.contains(&pid)
        {
            pids.push(pid);
        }
        pids
    }

    fn is_host(&self, app: &AppInfo) -> bool {
        self.answered_in == Some(app.pid) || self.app.as_ref().is_some_and(|h| h.same_app(app))
    }

    /// `front`(入力を受け取るアプリ)を、ホスト端末と比べる。
    pub fn focus(&self, front: Option<&AppInfo>) -> Focus {
        let Some(front) = front else {
            return Focus::Unknown("the frontmost app is unknown".to_owned());
        };
        if self.is_host(front) {
            return Focus::Terminal(front.name.clone());
        }
        let known = self.app.is_some() || self.answered_in.is_some();
        if !known && is_terminal_app(&AppRef::from(front.clone())) {
            return Focus::Unknown(format!(
                "{} is a terminal, and the terminal that runs vsa is unknown",
                shown(&front.name)
            ));
        }
        Focus::Clear
    }
}

/// live の drive の実行の開始時(カウントダウンのあと): 端末(または、端末と区別
/// できないアプリ)が最前面にあるなら拒否する。`--allow-terminal-focus` があれば、
/// 拒否は警告に変わる。
pub fn start_check(focus: Focus, allow_terminal_focus: bool) -> Result<Option<String>, String> {
    let why = match focus {
        Focus::Clear => return Ok(None),
        Focus::Terminal(name) => format!(
            "{} (the terminal that runs vsa) is in front, so the agent's keys would go into \
             your shell",
            shown(&name)
        ),
        Focus::Unknown(why) => format!("{why}, so the agent's keys might go into your shell"),
    };
    if allow_terminal_focus {
        Ok(Some(format!("warning: {why} (--allow-terminal-focus)")))
    } else {
        Err(format!(
            "{why}. Bring the app to work in to the front during the countdown, or pass \
             --allow-terminal-focus."
        ))
    }
}

/// live の background の実行の対象: vsa を動かしている端末は決して対象にしない
/// (`--allow-terminal-focus` を除く)。
pub fn check_target(
    target: &AppInfo,
    host: &HostTerminal,
    allow_terminal_focus: bool,
) -> Result<(), String> {
    if allow_terminal_focus {
        return Ok(());
    }
    match host.focus(Some(target)) {
        Focus::Clear => Ok(()),
        Focus::Terminal(name) => Err(format!(
            "the target app {} is the terminal that runs vsa: the agent would type into your \
             shell. Name the app to act in with --target-app.",
            shown(&name)
        )),
        Focus::Unknown(why) => Err(format!("{why}: name the app to act in with --target-app.")),
    }
}

/// live の drive の実行で確認が承認されたあと: 最前面に戻すアプリ(プロンプトを
/// 表示したときに最前面にあったもの)。それが端末だった、または不明なときは `Err`
/// になり、コマンドは実行しない。
pub fn return_target(before: Option<AppInfo>, host: &HostTerminal) -> Result<AppInfo, String> {
    match host.focus(before.as_ref()) {
        Focus::Clear => before.ok_or_else(|| "the app before the prompt is unknown".to_owned()),
        Focus::Terminal(name) => Err(format!(
            "{} (the terminal that runs vsa) was in front before the prompt",
            shown(&name)
        )),
        Focus::Unknown(why) => Err(why),
    }
}

/// `SSH_CONNECTION` が設定されているとき true。ユーザーの端末は別のマシンにある。
pub fn over_ssh() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty())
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

    fn terminal() -> AppInfo {
        // 日本語のシステム: 表示名が翻訳されている。
        app(300, "ターミナル", "com.apple.Terminal")
    }

    fn textedit() -> AppInfo {
        app(400, "TextEdit", "com.apple.TextEdit")
    }

    fn known_host() -> HostTerminal {
        HostTerminal {
            app: Some(terminal()),
            answered_in: None,
        }
    }

    #[test]
    fn the_terminal_is_recognised_by_bundle_id_not_by_its_translated_name() {
        let host = known_host();
        assert_eq!(
            host.focus(Some(&terminal())),
            Focus::Terminal("ターミナル".into())
        );
        // 同じアプリの別のウィンドウ(pid は別で、bundle は同じ)。
        let other_window = app(301, "Terminal", "com.apple.Terminal");
        assert!(matches!(
            host.focus(Some(&other_window)),
            Focus::Terminal(_)
        ));
        // 表示名は同じで、別のアプリ。
        let impostor = app(500, "ターミナル", "com.example.notes");
        assert_eq!(host.focus(Some(&impostor)), Focus::Clear);
        assert_eq!(host.focus(Some(&textedit())), Focus::Clear);
    }

    #[test]
    fn cannot_tell_counts_as_the_terminal() {
        let unknown_host = HostTerminal::default();
        assert!(matches!(unknown_host.focus(None), Focus::Unknown(_)));
        // ホストが不明(tmux、ssh)で、端末が最前面にある。
        let kitty = app(600, "kitty", "net.kovidgoyal.kitty");
        assert!(matches!(
            unknown_host.focus(Some(&kitty)),
            Focus::Unknown(_)
        ));
        // 普通のアプリなら問題ない。
        assert_eq!(unknown_host.focus(Some(&textedit())), Focus::Clear);
        assert!(start_check(Focus::Unknown("x".into()), false).is_err());
    }

    #[test]
    fn the_app_the_yes_was_typed_in_is_the_terminal() {
        let mut host = HostTerminal::default();
        let kitty = app(600, "kitty", "net.kovidgoyal.kitty");
        host.answered(Some(&kitty), false);
        assert_eq!(host.answered_in, Some(600));
        assert_eq!(host.own_pids(false), vec![600]);
        assert_eq!(host.focus(Some(&kitty)), Focus::Terminal("kitty".into()));
        // ssh 越しでは、手元の最前面のアプリは、ユーザーの端末について何も示さない。
        let mut remote = HostTerminal::default();
        remote.answered(Some(&kitty), true);
        assert!(remote.own_pids(false).is_empty());
    }

    #[test]
    fn own_pids_hold_the_host_and_where_the_yes_was_typed() {
        // tmux を別の端末からアタッチした場合: 環境変数が示すアプリと、"yes" を入力した
        // アプリが異なる。両方を保護する。
        let mut host = known_host();
        host.answered(Some(&app(600, "kitty", "net.kovidgoyal.kitty")), false);
        assert_eq!(host.own_pids(false), vec![300, 600]);
        assert!(host.own_pids(true).is_empty());
        // 同じアプリは1回だけ載せる。
        let mut host = known_host();
        host.answered(Some(&terminal()), false);
        assert_eq!(host.own_pids(false), vec![300]);
    }

    #[test]
    fn start_is_refused_with_the_terminal_in_front_unless_allowed() {
        let host = known_host();
        let err = start_check(host.focus(Some(&terminal())), false).unwrap_err();
        assert!(
            err.contains("ターミナル") && err.contains("--allow-terminal-focus"),
            "{err}"
        );
        let warn = start_check(host.focus(Some(&terminal())), true).expect("allowed");
        assert!(warn.is_some_and(|w| w.starts_with("warning:")));
        assert_eq!(start_check(host.focus(Some(&textedit())), false), Ok(None));
    }

    #[test]
    fn a_background_target_is_never_the_host_terminal() {
        let host = known_host();
        let err = check_target(&terminal(), &host, false).unwrap_err();
        assert!(err.contains("--target-app"), "{err}");
        assert!(check_target(&terminal(), &host, true).is_ok());
        assert!(check_target(&textedit(), &host, false).is_ok());
        // ホストが不明で、対象が端末: そのアプリの名前を示す。
        let kitty = app(600, "kitty", "net.kovidgoyal.kitty");
        assert!(check_target(&kitty, &HostTerminal::default(), false).is_err());
    }

    #[test]
    fn after_an_approval_the_agent_returns_only_to_a_known_other_app() {
        let host = known_host();
        assert_eq!(return_target(Some(textedit()), &host), Ok(textedit()));
        assert!(return_target(Some(terminal()), &host).is_err());
        assert!(return_target(None, &host).is_err());
        let names =
            return_target(Some(app(7, "Te\u{1b}rm", "com.apple.Terminal")), &host).unwrap_err();
        assert!(!names.contains('\u{1b}'), "{names}");
    }
}
