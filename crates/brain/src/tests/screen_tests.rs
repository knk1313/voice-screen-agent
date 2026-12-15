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

fn refused_with(h: &Harness, line: &str, why: &str) -> bool {
    h.presenter
        .all()
        .iter()
        .any(|s| matches!(s, Shown::Refused(l, w) if l == line && w.contains(why)))
}

#[tokio::test(start_paused = true)]
async fn a_command_after_an_action_is_not_judged_on_the_frame_from_before_it() {
    // The capture shows nothing after the first click (a stalled or failing
    // capture): the frame from before the click must not clear the rest.
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 100 100\nclick 400 300\npress return\n")],
    );
    h.cfg.verify_done = false;
    h.cfg.max_turns = 1;
    h.sink_cfg.react = None;
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["click 100 100 left"]);
    assert!(assessed_on(&h, "click 400 300 left").is_empty());
    assert!(
        refused_with(
            &h,
            "click 400 300",
            "no screenshot showed the screen after the last action"
        ),
        "{:?}",
        h.presenter.all()
    );
}

#[tokio::test(start_paused = true)]
async fn a_click_runs_only_on_the_screen_it_was_judged_on_while_the_screen_keeps_changing() {
    // The first click's result keeps drawing: a second change arrives while
    // the second click is judged (the decider takes 1 s).
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 100 100\nclick 400 300\n")],
    );
    h.cfg.verify_done = false;
    h.cfg.max_turns = 1;
    h.cfg.replan_check = Some(false);
    *lock(&h.gate.delay) = ms(1000);
    let feed = Arc::clone(&h.feed);
    tokio::spawn(async move {
        tokio::time::sleep(ms(1300)).await;
        feed.changed_pixels.store(true, Ordering::SeqCst);
        feed.push(true, None);
    });
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["click 100 100 left", "click 400 300 left"]);
    // Judged on frame 2 (after the first click), then again on frame 3,
    // the screen it ran on.
    assert_eq!(assessed_on(&h, "click 400 300 left"), [Some(2), Some(3)]);
    // Frame 4 is the second click's own result: nothing came between
    // frame 3 and the click.
    let newest = vsa_types::FrameFeed::newest(&*h.feed).map(|f| f.seq);
    assert_eq!(newest, Some(4));
}

#[tokio::test(start_paused = true)]
async fn a_click_after_wait_or_move_is_judged_again_when_the_screen_changed() {
    for reply in [
        "wait 2000\nclick 400 300\n",
        "move 300 200\nwait 400\nclick 400 300\n",
    ] {
        let mut h = Harness::new(Mode::Drive, vec![Reply::text(reply)]);
        h.cfg.verify_done = false;
        h.cfg.max_turns = 1;
        h.sink_cfg.delays.insert("wait 2000".into(), ms(2000));
        h.sink_cfg.delays.insert("wait 400".into(), ms(400));
        let feed = Arc::clone(&h.feed);
        tokio::spawn(async move {
            tokio::time::sleep(ms(200)).await;
            feed.changed_pixels.store(true, Ordering::SeqCst);
            feed.push(true, Some(vsa_types::Rect::new(380, 280, 60, 40)));
        });
        h.brain().run("t").await;
        // Assessed while the model wrote (frame 1), judged again on the
        // changed screen (frame 2), and run on it.
        assert_eq!(
            assessed_on(&h, "click 400 300 left"),
            [Some(1), Some(2)],
            "{reply}"
        );
        assert_eq!(
            h.lines().last().map(String::as_str),
            Some("click 400 300 left")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_approved_key_press_is_not_run_when_the_screen_changed_while_asked() {
    // While the user reads the question a dialog comes up: Return would
    // reach its default button.
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("press return\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    h.cfg.max_turns = 1;
    h.cfg.replan_check = Some(false);
    h.feed.verify_now.store(true, Ordering::SeqCst);
    h.gate.rule("press", Assessment::confirm("risky"));
    *lock(&h.gate.ask_delay) = ms(20_000);
    let feed = Arc::clone(&h.feed);
    let calls = Arc::new(AtomicU32::new(0));
    *lock(&h.gate.on_finalize) = Some(Box::new(move || {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            feed.changed_pixels.store(true, Ordering::SeqCst);
            feed.push(true, None);
        }
    }));
    h.brain().run("t").await;
    assert!(h.lines().is_empty(), "{:?}", h.lines());
    assert!(
        refused_with(&h, "press return", "changed while you were asked"),
        "{:?}",
        h.presenter.all()
    );
}

#[tokio::test(start_paused = true)]
async fn a_screen_that_keeps_changing_drops_the_command_after_a_bounded_number_of_checks() {
    // Every assessment takes 1 s and the screen around the target changes
    // during each one: the click is judged at most three times, never run.
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 400 300\ndone \"x\"\n")],
    );
    h.cfg.verify_done = false;
    h.cfg.max_turns = 1;
    h.cfg.replan_check = Some(false);
    *lock(&h.gate.delay) = ms(1000);
    let feed = Arc::clone(&h.feed);
    tokio::spawn(async move {
        tokio::time::sleep(ms(500)).await;
        for i in 0..20u32 {
            feed.changed_pixels.store(i % 2 == 0, Ordering::SeqCst);
            feed.push(true, None);
            tokio::time::sleep(ms(1000)).await;
        }
    });
    let r = h.brain().run("t").await;
    assert!(h.lines().is_empty(), "{:?}", h.lines());
    assert_eq!(assessed_on(&h, "click 400 300 left").len(), 3);
    assert!(refused_with(
        &h,
        "click 400 300",
        "the screen changed while this was checked"
    ));
    assert_eq!(r.status, RunStatus::MaxTurns, "{r:?}");
}

#[tokio::test(start_paused = true)]
async fn a_dry_run_does_not_check_the_screen_again() {
    let mut h = Harness::dry(vec![Reply::text("wait 500\nclick 400 300\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    h.sink_cfg.delays.insert("wait 500".into(), ms(500));
    let feed = Arc::clone(&h.feed);
    tokio::spawn(async move {
        tokio::time::sleep(ms(100)).await;
        feed.changed_pixels.store(true, Ordering::SeqCst);
        feed.push(true, None);
    });
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.lines(), ["wait 500", "click 400 300 left"]);
    assert_eq!(assessed_on(&h, "click 400 300 left"), [Some(1)]);
}

#[tokio::test(start_paused = true)]
async fn an_action_with_no_visible_effect_does_not_wait_the_whole_response_timeout() {
    // The capture keeps confirming an unchanged screen after each click.
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 100 100\nclick 200 200\nclick 300 300\n")],
    );
    h.cfg.verify_done = false;
    h.cfg.max_turns = 1;
    h.sink_cfg.react = None;
    h.feed.verify_now.store(true, Ordering::SeqCst);
    let t0 = tokio::time::Instant::now();
    h.brain().run("t").await;
    assert_eq!(h.lines().len(), 3);
    assert!(
        t0.elapsed() < h.cfg.app_response_timeout,
        "{:?}",
        t0.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn the_reply_is_not_read_further_once_the_rest_of_it_will_not_run() {
    // `open` ends the reply in a live drive run: the stream is dropped at
    // once instead of being read to its end 5 s later.
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::chunks(&[(0, "open \"Notes\"\n"), (5000, "done \"x\"\n")]),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    let t0 = tokio::time::Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 2);
    assert!(t0.elapsed() < ms(5000), "{:?}", t0.elapsed());
}
