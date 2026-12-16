//! The kill switch's runtime side: the input tap behind the stop key, the
//! rule that no input is posted while the tap cannot see the keyboard, and
//! the health watch that stops the running task when the tap dies.
//! Signals and the panic hook belong to the front end (the CLI).

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;
use vsa_macos::InputTap;

use crate::{Notice, StopHandle};

/// Start the input tap. A tap that dies later stops the running task.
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

/// Whether a dry run starts the input tap: only when Input Monitoring is
/// already granted, so a first dry run does not make macOS ask for it. A
/// session that acts always starts it (and refuses to act without it).
pub fn wants_tap(acts: bool, input_monitoring: Option<bool>) -> bool {
    acts || input_monitoring == Some(true)
}

/// The rule behind `BrainDeps::can_act`: no kill switch, no acting.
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

/// The check the brain runs before each command that posts input.
pub fn can_act_now(tap: Arc<InputTap>) -> vsa_brain::CanActFn {
    Arc::new(move || can_act(vsa_macos::secure_input_active(), tap.is_alive()))
}

/// What changed between two looks at the kill switch's health.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Same,
    SecureInputOn,
    SecureInputOff,
    TapDead,
}

/// Compare one look with the last. A dead tap wins.
pub fn health_change(was_secure: bool, secure: bool, tap_alive: bool) -> Health {
    match (tap_alive, was_secure, secure) {
        (false, _, _) => Health::TapDead,
        (true, false, true) => Health::SecureInputOn,
        (true, true, false) => Health::SecureInputOff,
        _ => Health::Same,
    }
}

/// Once a second, say when Secure Input hides keys from the tap (the agent
/// does not act meanwhile, see [`can_act`]), and stop when the tap is gone.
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
