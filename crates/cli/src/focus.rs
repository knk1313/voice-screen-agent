//! Which app would receive the agent's input, compared with the terminal
//! that runs vsa.
//!
//! Apps are identified by pid and bundle identifier
//! (`vsa_macos::AppInfo::same_app`), never by display name: names are
//! translated (Apple's Terminal is "ターミナル" on a Japanese system). The
//! host terminal comes from `vsa_macos::host_terminal()` (the parent
//! process chain, then `__CFBundleIdentifier`, then `TERM_PROGRAM`) and,
//! for a live run, from the app that was in front when the start-up "yes"
//! was typed. "Cannot tell" always counts as "the terminal is in front".
//!
//! The safety gate applies the same terminal rule to every command
//! (`GateConfig::own_terminal` and `BrainDeps::receiver`); the checks here
//! are for the start of a run, the background target and the return to the
//! app after a confirmation.

use vsa_macos::AppInfo;
use vsa_safety::is_terminal_app;
use vsa_types::AppRef;

use crate::term::shown;

/// What is known about the terminal that runs vsa.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostTerminal {
    /// The terminal app, when it could be found.
    pub app: Option<AppInfo>,
    /// The pid of the app that was in front when the start-up "yes" was
    /// typed (the terminal the user answered in), when that is known.
    pub answered_in: Option<i32>,
}

/// Whether the agent's input would land in the terminal that runs vsa.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    /// Another app, and not a terminal of unknown identity.
    Clear,
    /// The terminal that runs vsa (by its display name).
    Terminal(String),
    /// Cannot tell; the reason. Treated like `Terminal`.
    Unknown(String),
}

impl HostTerminal {
    /// The host terminal of this process (no "yes" yet).
    pub fn detect() -> Self {
        Self {
            app: vsa_macos::host_terminal(),
            answered_in: None,
        }
    }

    /// Record the app in front when the start-up "yes" arrived. Ignored
    /// over ssh: the user answered in a terminal on another machine.
    pub fn answered(&mut self, front: Option<&AppInfo>, over_ssh: bool) {
        if !over_ssh {
            self.answered_in = front.map(|a| a.pid);
        }
    }

    /// The pids the gate must never send input to (`GateConfig::own_terminal`):
    /// the host terminal and the app the "yes" was typed in (with tmux
    /// attached from another terminal the two differ). Empty with
    /// `--allow-terminal-focus`.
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

    /// Compare `front` (the app that would receive input) with the host
    /// terminal.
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

/// The start of a live drive run, after the countdown: refuse when the
/// terminal (or an app that cannot be told apart from it) is in front,
/// unless `--allow-terminal-focus`, which turns the refusal into a warning.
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

/// A live background run's target: never the terminal that runs vsa
/// (unless `--allow-terminal-focus`).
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

/// After a confirmation was approved in a live drive run: the app to bring
/// back to the front (the one that was in front when the prompt was
/// printed). `Err` when that was the terminal or is unknown: then the
/// command does not run.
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

/// True when `SSH_CONNECTION` is set: the user's terminal is on another
/// machine.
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
        // A Japanese system: the display name is translated.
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
        // Another window of the same app (another pid, same bundle).
        let other_window = app(301, "Terminal", "com.apple.Terminal");
        assert!(matches!(
            host.focus(Some(&other_window)),
            Focus::Terminal(_)
        ));
        // Same display name, different app.
        let impostor = app(500, "ターミナル", "com.example.notes");
        assert_eq!(host.focus(Some(&impostor)), Focus::Clear);
        assert_eq!(host.focus(Some(&textedit())), Focus::Clear);
    }

    #[test]
    fn cannot_tell_counts_as_the_terminal() {
        let unknown_host = HostTerminal::default();
        assert!(matches!(unknown_host.focus(None), Focus::Unknown(_)));
        // The host is unknown (tmux, ssh) and a terminal is in front.
        let kitty = app(600, "kitty", "net.kovidgoyal.kitty");
        assert!(matches!(
            unknown_host.focus(Some(&kitty)),
            Focus::Unknown(_)
        ));
        // A plain app is fine.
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
        // Over ssh the local front app says nothing about the user's terminal.
        let mut remote = HostTerminal::default();
        remote.answered(Some(&kitty), true);
        assert!(remote.own_pids(false).is_empty());
    }

    #[test]
    fn own_pids_hold_the_host_and_where_the_yes_was_typed() {
        // tmux attached from another terminal: the environment names one
        // app, the "yes" was typed in another. Both are guarded.
        let mut host = known_host();
        host.answered(Some(&app(600, "kitty", "net.kovidgoyal.kitty")), false);
        assert_eq!(host.own_pids(false), vec![300, 600]);
        assert!(host.own_pids(true).is_empty());
        // The same app is listed once.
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
        // Unknown host, a terminal as target: name the app.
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
