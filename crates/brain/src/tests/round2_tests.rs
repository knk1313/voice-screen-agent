//! Regression tests for review round 2 (`docs/review/round2-design-safety.md`),
//! named after the finding they cover.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use tokio::time::sleep;
use vsa_types::{AppRef, Assessment, ExecError, ExecOutcome, Mode, OsEvent, Verdict, Via};

use super::fakes::{FakeFeed, H, Harness, Reply, Shown, W, lock, ms};
use crate::log::kinds;
use crate::{RunStatus, status_text};

#[tokio::test(start_paused = true)]
async fn r2_f5_no_kill_switch_skips_the_command_releases_and_ends_the_turn() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("hold cmd\nsay \"working\"\nclick 1 1\nclick 2 2\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    let calls = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&calls);
    h.can_act = Some(Arc::new(move || {
        // The first command that posts may run; then Secure Input turns on.
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(())
        } else {
            Err("Secure Input hides keys from the kill switch".to_owned())
        }
    }));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    // `say` is not input: it was never checked.
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(h.lines(), ["hold cmd"]);
    assert_eq!(h.released_keys(), ["cmd"]);
    assert!(h.presenter.all().iter().any(|s| matches!(
        s,
        Shown::Refused(l, why) if l == "click 1 1"
            && why == "skipped: Secure Input hides keys from the kill switch"
    )));
    let next = h.provider.user(1);
    assert!(
        next.contains("click 1 1 and the rest of that reply were not run: Secure Input"),
        "{next}"
    );
    assert!(!next.contains("click 2 2"), "{next}");
}

#[tokio::test(start_paused = true)]
async fn r2_f5_can_act_is_not_consulted_in_a_dry_run() {
    let mut h = Harness::dry(vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    h.can_act = Some(Arc::new(|| Err("no".to_owned())));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(h.lines(), ["click 1 1 left"]);
}

#[tokio::test(start_paused = true)]
async fn r2_f6_a_stale_frame_ends_a_live_run_without_a_capture_error() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("type \"x\"\n")]);
    let feed = FakeFeed::new(h.clock, W, H);
    feed.push_at(-60.0, true, None);
    h.feed = feed;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Error);
    let e = r.error.unwrap_or_default();
    assert!(e.contains("stopped delivering frames"), "{e}");
    assert!(e.contains("60.0 s old"), "{e}");
    assert_eq!(h.provider.count(), 0, "never plans on it");
    assert!(h.lines().is_empty());
    assert_eq!(h.log.of(kinds::STALE_SCREEN).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn r2_f9_time_at_a_prompt_does_not_count_against_the_run() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("type \"a\"\ndone \"x\"\n")]);
    h.cfg.max_seconds = 2.0;
    h.cfg.verify_done = false;
    h.gate.rule("type", Assessment::confirm("risky"));
    *lock(&h.gate.ask_delay) = ms(5000);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.lines(), ["type \"a\""]);
}

#[tokio::test(start_paused = true)]
async fn r2_f9_a_pointer_command_approved_slowly_runs_only_after_a_new_look() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 1 1\n"),
            Reply::text("click 1 1\ndone \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.gate.rule("click", Assessment::confirm("risky"));
    *lock(&h.gate.ask_delay) = ms(3000);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    // Not run on the frame from before the prompt; run once next turn.
    assert_eq!(h.lines(), ["click 1 1 left"]);
    let second_request = h.call(1)[1].at;
    assert!(h.executed()[0].start >= second_request);
    let next = h.provider.user(1);
    assert!(
        next.contains("click 1 1 (skipped: the screen may have changed while you were asked)"),
        "{next}"
    );
    // The approval was used without asking again: the second finalize got
    // an `Allow`, so the fake gate did not wait another 3 s.
    let finalized = lock(&h.gate.finalized).clone();
    assert_eq!(
        finalized,
        ["click 1 1 left", "click 1 1 left", "done \"x\""]
    );
    assert_eq!(r.timings[1].verdict, Some(Verdict::Allow));
}

#[tokio::test(start_paused = true)]
async fn r2_f11_a_decider_error_explains_an_unverified_done() {
    let h = Harness::new(Mode::Drive, vec![Reply::text("click 1 1\ndone \"x\"\n")])
        .decide("step_done", &[Some(0.9)]);
    *lock(&h.decider.delay) = ms(60_000);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Unverified);
    assert_eq!(
        r.error.as_deref(),
        Some("model said done but step_done returned no verdict (scripted: timed out)")
    );
}

#[tokio::test(start_paused = true)]
async fn r2_f12_a_decider_that_cannot_see_never_verifies_a_live_done() {
    let h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 1 1\n"), Reply::text("done \"x\"\n")],
    )
    .decide("step_done", &[Some(0.9)]);
    h.decider.blind.store(true, Ordering::SeqCst);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Unverified, "{r:?}");
    assert_eq!(
        r.error.as_deref(),
        Some("model said done, but no model that can see the screen checked it")
    );
    assert_eq!(r.turns, 2, "no early done either");
    assert!(h.decider.calls_for("step_done").is_empty());
}

#[test]
fn r2_f19_one_wording_for_a_command_outcome() {
    let allow = Assessment::allow();
    let confirm = Assessment::confirm("x");
    let ok = ExecOutcome::noop(Some(1.0));
    let dry = ExecOutcome {
        via: Via::DryRun,
        ..ExecOutcome::noop(Some(1.0))
    };
    assert_eq!(status_text(&allow, &ok), "ok");
    assert_eq!(status_text(&allow, &dry), "ok, simulated");
    assert_eq!(status_text(&confirm, &dry), "ok, simulated, would ask user");
    assert_eq!(
        status_text(&allow, &ExecOutcome::failed(ExecError::Interrupted)),
        "cut short: interrupted"
    );
    assert_eq!(
        status_text(&allow, &ExecOutcome::failed(ExecError::Stopped)),
        "cut short: stopped"
    );
    assert_eq!(
        status_text(&allow, &ExecOutcome::failed(ExecError::NoMapping)),
        "error: no frame to map coordinates"
    );
}

#[tokio::test(start_paused = true)]
async fn r2_f19_a_command_cut_short_by_the_user_is_interrupted_not_failed() {
    let mut h = Harness::dry(vec![
        Reply::text("click 5 5\n"),
        Reply::text("done \"ok\"\n"),
    ]);
    h.cfg.verify_done = false;
    h.sink_cfg
        .delays
        .insert("click 5 5 left".to_owned(), ms(1000));
    let mut brain = h.brain();
    let interrupt = h.interrupt.clone();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(100)).await;
        interrupt.set();
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.timings[0].error.as_deref(), Some("interrupted"));
    assert!(
        h.provider
            .user(1)
            .contains("click 5 5 (cut short: interrupted)")
    );
}

#[tokio::test(start_paused = true)]
async fn r2_l5_the_receiver_reaches_the_gate_with_every_command() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("type \"a\"\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    let app = AppRef {
        pid: 42,
        name: "Terminal".into(),
        bundle_id: Some("com.apple.Terminal".into()),
    };
    h.receiver = Some(app.clone());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(*lock(&h.gate.receivers), [Some(app.clone()), Some(app)]);
}

#[tokio::test(start_paused = true)]
async fn r2_l7_released_input_is_shown_in_a_live_run_only() {
    for live in [true, false] {
        let mut h = if live {
            Harness::new(Mode::Drive, vec![Reply::text("hold cmd\ndone \"x\"\n")])
        } else {
            Harness::dry(vec![Reply::text("hold cmd\ndone \"x\"\n")])
        };
        h.cfg.verify_done = false;
        let r = h.brain().run("t").await;
        assert_eq!(r.status, RunStatus::Done);
        let released: Vec<Vec<String>> = h
            .presenter
            .all()
            .into_iter()
            .filter_map(|s| match s {
                Shown::Released(e) => Some(e),
                _ => None,
            })
            .collect();
        let up = OsEvent::KeyUp {
            key: vsa_types::Key::canonical("cmd").unwrap_or_else(|| panic!("cmd")),
            flags: Default::default(),
        };
        if live {
            assert_eq!(released, [vec![up.to_string()]]);
        } else {
            assert!(released.is_empty(), "{released:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn r2_l9_early_done_and_the_turn_share_one_frame_and_table() {
    let mut h = Harness::new(
        Mode::Background,
        vec![
            Reply::text("press #1\n"),
            Reply::chunks(&[(5000, "done \"x\"\n")]),
        ],
    )
    .decide("step_done", &[Some(0.9)]);
    h.elements = true;
    let r = h.brain().run("find").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.verified_p, Some(0.9));
    // One walk per turn; the early `step_done` used the second turn's.
    assert_eq!(*lock(&h.element_src.reads), 2);
    let done = &h.decider.calls_for("step_done")[0];
    assert!(done.text.contains("App state"), "{}", done.text);
}
