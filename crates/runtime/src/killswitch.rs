//! kill switch の runtime 側: 停止キーの背後にある入力 tap、tap がキーボードを
//! 見られない間は入力を送らないというルール、そして tap が死んだときに実行中の
//! タスクを止めるヘルスウォッチ。シグナルと panic フックは、フロントエンド(CLI)の
//! 担当である。

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use vsa_macos::InputTap;

use crate::{Notice, StopHandle};

/// 入力 tap を開始する。あとで tap が死んだら、実行中のタスクを止める。
pub fn start_tap(
    on_input: Box<dyn Fn(vsa_types::ObservedInput) + Send>,
    stop: StopHandle,
) -> Result<InputTap, String> {
    InputTap::start_with_lost(
        on_input,
        Box::new(move |why| stop.stop(&format!("input tap lost ({why}): no kill switch"))),
    )
    .map_err(|e| e.to_string())
}

/// ドライランが入力 tap を開始するかどうか。Input Monitoring がすでに許可されて
/// いるときだけ開始する。そうすれば、最初のドライランで macOS が許可を求めること
/// はない。動作するセッションは、常に開始する(tap がなければ動作を拒否する)。
pub fn wants_tap(acts: bool, input_monitoring: Option<bool>) -> bool {
    acts || input_monitoring == Some(true)
}

/// `BrainDeps::can_act` の背後にあるルール: kill switch がなければ、動作しない。
pub fn can_act(secure_input: bool, tap_alive: bool) -> Result<(), String> {
    if !tap_alive {
        Err("the input tap stopped, so there is no kill switch".to_owned())
    } else if secure_input {
        Err(
            "Secure Input hides keys from the kill switch (a password field or Secure Keyboard \
             Entry has focus)"
                .to_owned(),
        )
    } else {
        Ok(())
    }
}

/// 入力を送るコマンドの前に、brain が毎回行う検査。
pub fn can_act_now(tap: Arc<InputTap>) -> vsa_brain::CanActFn {
    Arc::new(move || can_act(vsa_macos::secure_input_active(), tap.is_alive()))
}

/// kill switch の健全性を2回見たあいだに、何が変わったか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Same,
    SecureInputOn,
    SecureInputOff,
    TapDead,
}

/// 今回の確認を、前回と比べる。tap が死んでいる場合が優先される。
pub fn health_change(was_secure: bool, secure: bool, tap_alive: bool) -> Health {
    match (tap_alive, was_secure, secure) {
        (false, _, _) => Health::TapDead,
        (true, false, true) => Health::SecureInputOn,
        (true, true, false) => Health::SecureInputOff,
        _ => Health::Same,
    }
}

/// 1秒ごとに、Secure Input によってキーが tap から見えなくなっていれば知らせる
/// (その間、エージェントは動作しない。[`can_act`] を参照)。tap がなくなったら止める。
pub fn watch_health(tap: Arc<InputTap>, stop: StopHandle, notice: Notice) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut secure = false;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let now_secure = vsa_macos::secure_input_active();
            match health_change(secure, now_secure, tap.is_alive()) {
                Health::TapDead => {
                    stop.stop("the input tap stopped: no kill switch");
                    notice("the input tap stopped: stopping (no kill switch, no acting)");
                    return;
                }
                Health::SecureInputOn => notice(
                    "Secure Input is on (a password field or Secure Keyboard Entry): macOS hides \
                     keys from the kill switch, so the agent will not post input until it is \
                     off.",
                ),
                Health::SecureInputOff => notice("Secure Input is off again."),
                Health::Same => {}
            }
            secure = now_secure;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_changes() {
        assert_eq!(health_change(false, false, true), Health::Same);
        assert_eq!(health_change(false, true, true), Health::SecureInputOn);
        assert_eq!(health_change(true, true, true), Health::Same);
        assert_eq!(health_change(true, false, true), Health::SecureInputOff);
        assert_eq!(health_change(false, false, false), Health::TapDead);
        assert_eq!(health_change(true, true, false), Health::TapDead);
    }

    #[test]
    fn the_agent_may_not_act_under_secure_input_or_without_the_tap() {
        assert_eq!(can_act(false, true), Ok(()));
        let secure = can_act(true, true).unwrap_err();
        assert!(secure.contains("Secure Input"), "{secure}");
        let dead = can_act(false, false).unwrap_err();
        assert!(dead.contains("kill switch"), "{dead}");
        assert!(can_act(true, false).is_err());
    }

    #[test]
    fn dry_runs_start_the_tap_only_when_input_monitoring_is_granted() {
        assert!(wants_tap(true, None));
        assert!(wants_tap(true, Some(false)));
        assert!(wants_tap(false, Some(true)));
        assert!(!wants_tap(false, None));
        assert!(!wants_tap(false, Some(false)));
    }

    #[test]
    fn tap_start_fails_clearly_off_macos() {
        if cfg!(target_os = "macos") {
            return;
        }
        let Err(err) = start_tap(Box::new(|_| {}), StopHandle::default()) else {
            panic!("no tap here");
        };
        assert!(!err.is_empty());
    }
}
