//! 端末でユーザーに確認する: live の実行の開始時の "yes" と、リスクのあるコマンドの
//! y/N 確認([`TtyConfirmer`])。
//!
//! エージェントは、自分の質問に自分で答えてはならない。そのため、どのプロンプトも
//! 次のようにする。
//! - stdin と stdout の両方に本物の端末が必要(live の実行を始める前に検査する)。
//! - 表示する直前と、その少しあとに、端末に溜まっている入力を捨てる
//!   (`StdinLines::ask`)。
//! - 共有の [`StdinLines`] リーダー1つを通して読む。
//! - 入力 arbiter のプロンプトガードを保持し、開いている間にエージェントがキーを
//!   送っていたら、回答を拒否する(そのキーが端末に入った可能性がある)。
//! - タイムアウト、入力の終端、stop のときは、no を既定とする。
//!
//! live の drive の実行では、ユーザーが端末に来て答えなければならない。yes のあと、
//! confirmer は、プロンプトの前に最前面にあったアプリを元に戻す
//! (`vsa_macos::activate_app`)。これはプロンプトガードがまだ開いている間に行うので、
//! ユーザー自身の戻る操作が、承認されたコマンドを中断することはない。そのアプリが
//! 不明、端末だった、または戻らなかった場合、コマンドは実行しない。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use vsa_macos::AppInfo;
use vsa_safety::{InputArbiter, confirmation_prompt, parse_yes};
use vsa_types::{Assessment, Confirmer, ParsedCommand};

use crate::focus::{HostTerminal, return_target};
use crate::term::{Printer, StdinLines, shown};

/// 確認が回答を待つ時間。
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// 開始時の質問が待つ時間。
pub const START_TIMEOUT: Duration = Duration::from_secs(120);
/// 前のアプリを戻すのにかかってよい時間(`vsa_macos::activate_app` は約3秒で諦める)。
const ACTIVATE_WAIT: Duration = Duration::from_millis(3500);
/// 最前面に戻ったアプリが、承認されたコマンドの実行前に待つ時間。typed テキストを
/// 受け取れるよう、key window が整うのを待つ。
const SETTLE_AFTER_RETURN: Duration = Duration::from_millis(150);

/// 開始時の回答: 語全体が "yes" のときだけ。
pub fn is_yes(answer: &str) -> bool {
    answer.trim().eq_ignore_ascii_case("yes")
}

/// 確認の回答が意味するもの。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Approved,
    /// 承認されなかった。表示する理由を付ける。
    Declined(&'static str),
}

/// 1回の確認のルール: 回答がなければ no、エージェントが入力した間の回答も no、
/// それ以外は `parse_yes`。
pub fn decide(answer: Option<&str>, agent_typed: bool) -> Decision {
    match answer {
        None => Decision::Declined("no answer: not run"),
        Some(_) if agent_typed => {
            Decision::Declined("the agent typed while asking: answer ignored, not run")
        }
        Some(a) if parse_yes(a) => Decision::Approved,
        Some(_) => Decision::Declined("not run"),
    }
}

/// live の drive: yes のあとにアプリを元に戻すために、confirmer が必要とするもの。
#[derive(Clone, Debug)]
pub struct Return {
    pub host: HostTerminal,
}

/// 端末の confirmer: モジュールのドキュメントにある防御策つきで、端末の y/N で確認する。
pub struct TtyConfirmer {
    lines: Arc<StdinLines>,
    /// どの停止フラグが実行中のタスクのものかも、これが示す。
    arbiter: Arc<InputArbiter>,
    printer: Printer,
    /// live の drive: yes のあと、前のアプリに戻る。
    refocus: Option<Return>,
}

impl TtyConfirmer {
    pub fn new(
        lines: Arc<StdinLines>,
        arbiter: Arc<InputArbiter>,
        printer: Printer,
        refocus: Option<Return>,
    ) -> Self {
        Self {
            lines,
            arbiter,
            printer,
            refocus,
        }
    }

    /// `before` を最前面に戻す。対象にできない場合や、時間内に戻らない場合は、理由を
    /// 示す行を出して false を返す。
    async fn return_to(&self, before: Option<AppInfo>, host: &HostTerminal) -> bool {
        let app = match return_target(before, host) {
            Ok(app) => app,
            Err(why) => {
                self.printer
                    .line(&format!("(approved, but {why}: not run)"));
                return false;
            }
        };
        let pid = app.pid;
        let activate = tokio::task::spawn_blocking(move || vsa_macos::activate_app(pid));
        let stop = self.arbiter.stop_flag();
        let back = tokio::select! {
            biased;
            () = stop.stopped() => false,
            r = tokio::time::timeout(ACTIVATE_WAIT, activate) => matches!(r, Ok(Ok(true))),
        };
        if !back {
            self.printer.line(&format!(
                "(could not return to {}: not run)",
                shown(&app.name)
            ));
            return false;
        }
        tokio::time::sleep(SETTLE_AFTER_RETURN).await;
        true
    }
}

#[async_trait]
impl Confirmer for TtyConfirmer {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool {
        let stop = self.arbiter.stop_flag();
        if stop.is_stopped() {
            return false;
        }
        // ユーザーが作業しているアプリ。ここに来て答える前のもの。
        let before = match &self.refocus {
            Some(_) => vsa_macos::frontmost_app(),
            None => None,
        };
        let guard = self.arbiter.open_prompt();
        let prompt = confirmation_prompt(cmd, assessment);
        let answer = tokio::select! {
            biased;
            () = stop.stopped() => None,
            a = self.lines.ask(&self.printer, &prompt, CONFIRM_TIMEOUT) => a,
        };
        match decide(answer.as_deref(), guard.agent_typed()) {
            Decision::Approved => match &self.refocus {
                None => true,
                // アプリが戻るまで、ガードは開いたままにする。元に戻す操作は、ユーザーが引き継ぐ
                // ことではない。
                Some(r) => {
                    let back = self.return_to(before, &r.host).await;
                    drop(guard);
                    back
                }
            },
            Decision::Declined(why) => {
                self.printer.line(&format!("({why})"));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::StopFlag;

    #[test]
    fn start_needs_the_whole_word() {
        assert!(is_yes("yes\n"));
        assert!(is_yes(" YES "));
        for no in ["y", "", "no", "yes please", "yess"] {
            assert!(!is_yes(no), "{no}");
        }
    }

    #[test]
    fn answers_while_the_agent_typed_are_no() {
        assert_eq!(decide(Some("y\n"), false), Decision::Approved);
        assert_eq!(decide(Some("yes\n"), false), Decision::Approved);
        assert!(
            matches!(decide(Some("y\n"), true), Decision::Declined(r) if r.contains("agent typed"))
        );
        assert!(matches!(decide(None, false), Decision::Declined(r) if r.contains("no answer")));
        assert!(matches!(decide(Some("\n"), false), Decision::Declined(_)));
        assert!(matches!(decide(Some("n\n"), false), Decision::Declined(_)));
    }

    fn confirmer(
        stop: &StopFlag,
        refocus: Option<Return>,
    ) -> (tokio::sync::mpsc::Sender<String>, TtyConfirmer) {
        use vsa_safety::Takeover;
        use vsa_types::InterruptFlag;
        let arbiter = Arc::new(InputArbiter::new(
            stop.clone(),
            InterruptFlag::new(),
            Takeover::Ignore,
        ));
        let (tx, lines) = StdinLines::from_channel();
        let c = TtyConfirmer::new(
            Arc::new(lines),
            arbiter,
            Printer::new(vsa_types::SessionClock::new()),
            refocus,
        );
        (tx, c)
    }

    fn typed() -> ParsedCommand {
        use vsa_types::Command;
        ParsedCommand::canonical(Command::Type { text: "x".into() }, 0)
    }

    #[tokio::test]
    async fn a_stopped_run_is_never_confirmed() {
        let stop = StopFlag::new();
        let (_tx, c) = confirmer(&stop, None);
        stop.trigger("test");
        assert!(!c.confirm(&typed(), &Assessment::confirm("risky")).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_yes_runs_in_background_mode() {
        let stop = StopFlag::new();
        let (tx, c) = confirmer(&stop, None);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _ = tx.send("y\n".to_owned()).await;
        });
        assert!(c.confirm(&typed(), &Assessment::confirm("risky")).await);
    }

    #[tokio::test(start_paused = true)]
    async fn in_drive_mode_a_yes_without_an_app_to_return_to_does_not_run() {
        // macOS 以外では最前面のアプリが分からない。判別できないときは「no」とする。
        if cfg!(target_os = "macos") {
            return;
        }
        let stop = StopFlag::new();
        let refocus = Return {
            host: HostTerminal::default(),
        };
        let (tx, c) = confirmer(&stop, Some(refocus));
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _ = tx.send("y\n".to_owned()).await;
        });
        assert!(!c.confirm(&typed(), &Assessment::confirm("risky")).await);
    }
}
