//! Commands judged on the screen: which frame they are judged on once the
//! reply has acted, what an approval given at a prompt is worth, and the
//! turn ending after `open` in a live drive run.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use vsa_types::{AgentState, Assessment, DisplayGeometry, Mode, Verdict};

use super::fakes::{Harness, Reply, Shown, lock, ms};
use crate::RunStatus;

fn assessed_on(h: &Harness, line: &str) -> Vec<Option<u64>> {
    lock(&h.gate.assessed)
        .iter()
        .filter(|a| a.line == line)
        .map(|a| a.frame_seq)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_later_on_screen_command_is_judged_on_the_frame_after_the_earlier_action() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text(
            "click 100 100\nwait 300\nclick 400 300\ntype \"a\"\npress return\ndone \"x\"\n",
        )],
    );
    h.cfg.verify_done = false;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    // The sink pushes a changed frame after every action (frames 2, 3, 4).
    assert_eq!(assessed_on(&h, "click 100 100 left"), [Some(1)]);
    assert_eq!(assessed_on(&h, "click 400 300 left"), [Some(2)]);
    assert_eq!(assessed_on(&h, "press return"), [Some(4)]);
    // Text is judged from its line, concurrently, on the turn's frame.
    assert_eq!(assessed_on(&h, "type \"a\""), [Some(1)]);
    // The second click was judged after the first one ran.
    let first_ran = h.executed()[0].end;
    let second = lock(&h.gate.assessed)
        .iter()
        .find(|a| a.line == "click 400 300 left")
        .map(|a| a.at)
        .expect("assessed");
    assert!(second >= first_ran);
    assert_eq!(
        h.lines(),
        [
            "click 100 100 left",
            "wait 300",
            "click 400 300 left",
            "type \"a\"",
            "press return"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn only_commands_before_the_first_action_are_assessed_while_streaming() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 100 100\nclick 400 300\ndone \"x\"\n")],
    );
    h.cfg.verify_done = false;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    // One assessment each: no decider call is wasted on the old frame.
    let mut lines = h.gate.assessed_lines();
    lines.sort();
    assert_eq!(
        lines,
        ["click 100 100 left", "click 400 300 left", "done \"x\""]
    );
}

#[tokio::test(start_paused = true)]
async fn a_dry_run_judges_the_whole_reply_on_the_turns_frame() {
    let mut h = Harness::dry(vec![Reply::text("click 100 100\nclick 400 300\n")]);
    h.cfg.verify_done = false;
    h.cfg.max_turns = 1;
    h.brain().run("t").await;
    assert_eq!(assessed_on(&h, "click 400 300 left"), [Some(1)]);
}

#[tokio::test(start_paused = true)]
async fn a_changed_display_ends_the_turn_before_the_next_on_screen_command() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 100 100\nclick 400 300\ntype \"x\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    // The click moves the work to another display.
    let feed = Arc::clone(&h.feed);
    let calls = Arc::new(AtomicU32::new(0));
    *lock(&h.gate.on_finalize) = Some(Box::new(move || {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            *lock(&feed.display) = Some(DisplayGeometry {
                display_id: 2,
                origin_x: 1440.0,
                origin_y: 0.0,
                width_pt: 1440.0,
                height_pt: 900.0,
                scale: 2.0,
            });
        }
    }));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.lines(), ["click 100 100 left"]);
    let next = h.provider.user(1);
    assert!(
        next.contains("click 400 300 and the rest of that reply were not run: the screen"),
        "{next}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_approved_click_runs_at_once_when_the_screen_around_it_is_unchanged() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    h.feed.verify_now.store(true, Ordering::SeqCst);
    h.gate.rule("click", Assessment::confirm("risky"));
    *lock(&h.gate.ask_delay) = ms(3000);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 1, "an approval does not cost a turn");
    assert_eq!(h.lines(), ["click 1 1 left"]);
    assert_eq!(r.timings[0].verdict, Some(Verdict::Allow));
}

#[tokio::test(start_paused = true)]
async fn an_approved_click_is_not_run_when_the_screen_around_it_changed() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 1 1\n"),
            Reply::text("click 1 1\ndone \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.feed.verify_now.store(true, Ordering::SeqCst);
    h.gate.rule("click", Assessment::confirm("risky"));
    *lock(&h.gate.ask_delay) = ms(3000);
    // While the user is asked the first time, the screen changes.
    let feed = Arc::clone(&h.feed);
    let calls = Arc::new(AtomicU32::new(0));
    *lock(&h.gate.on_finalize) = Some(Box::new(move || {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            feed.changed_pixels.store(true, Ordering::SeqCst);
            feed.push(true, None);
        }
    }));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(
        h.lines(),
        ["click 1 1 left"],
        "run once, in the second turn"
    );
    assert_eq!(
        r.timings[0].verdict,
        Some(Verdict::Allow),
        "timing filled in"
    );
    let next = h.provider.user(1);
    assert!(
        next.contains("click 1 1 was approved but not run: the screen around it changed"),
        "{next}"
    );
    // The second time the gate's `Confirm` reached the prompt again: no
    // approval is carried over to a changed screen.
    let verdicts = lock(&h.gate.finalized_verdicts).clone();
    assert_eq!(
        verdicts,
        [Verdict::Confirm, Verdict::Confirm, Verdict::Allow]
    );
}

#[tokio::test(start_paused = true)]
async fn an_approval_without_a_fresh_frame_is_not_run() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("click 1 1\n")]);
    h.cfg.verify_done = false;
    h.cfg.max_turns = 1;
    // The capture never confirms the screen after the prompt.
    h.gate.rule("click", Assessment::confirm("risky"));
    *lock(&h.gate.ask_delay) = ms(3000);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::MaxTurns, "{r:?}");
    assert!(h.lines().is_empty());
}

#[tokio::test(start_paused = true)]
async fn open_ends_the_turn_in_a_live_drive_run() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"Notes\"\ntype \"hi\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.lines(), ["open \"Notes\""]);
    let next = h.provider.user(1);
    assert!(
        next.contains("open \"Notes\" ran; the rest of that reply was not run"),
        "{next}"
    );
    // Not in a dry run: nothing reaches an app.
    let mut h = Harness::dry(vec![Reply::text(
        "open \"Notes\"\ntype \"hi\"\ndone \"x\"\n",
    )]);
    h.cfg.verify_done = false;
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["open \"Notes\"", "type \"hi\""]);
}

#[tokio::test(start_paused = true)]
async fn a_run_that_cannot_ask_never_reports_paused() {
    let mut h = Harness::dry(vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    h.gate.rule("click", Assessment::confirm("risky"));
    h.brain().run("t").await;
    assert!(!h.presenter.states().contains(&AgentState::Paused));
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    h.gate.rule("click", Assessment::confirm("risky"));
    h.brain().run("t").await;
    assert!(h.presenter.states().contains(&AgentState::Paused));
}

#[tokio::test(start_paused = true)]
async fn wait_and_release_run_while_input_is_blocked() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("wait 10\nrelease all\nclick 1 1\n")],
    );
    h.cfg.verify_done = false;
    h.cfg.max_turns = 1;
    h.can_act = Some(Arc::new(|| Err("Secure Input is on".to_owned())));
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["wait 10", "release all"]);
    assert!(h.presenter.all().iter().any(|s| matches!(
        s,
        Shown::Refused(l, why) if l == "click 1 1" && why == "skipped: Secure Input is on"
    )));
}
