//! 実際の実行で見つかった不具合の再発を防ぐ。同じ文の打ち直し、割り込みで失われた
//! `done`、割り込みのあとの副作用の繰り返し、`say` で答えた情報の指示の確認。
//! 文はすべて作ったもの。

use std::sync::Arc;

use tokio::time::sleep;
use vsa_types::Mode;

use super::fakes::{FakeActivity, Harness, Reply, lock, ms};
use crate::RunStatus;

/// 早めの `step_done` を切った live の Drive の実行(判定の答えの順を固定する)。
fn drive(replies: Vec<Reply>) -> Harness {
    let mut h = Harness::new(Mode::Drive, replies);
    h.cfg.early_done_threshold = None;
    h
}

// ------------------------------------------------------------- 打ち直し

#[tokio::test(start_paused = true)]
async fn the_same_text_typed_again_into_the_same_field_is_held_once() {
    let h = drive(vec![
        Reply::text("click 100 100\ntype \"blue tulips\"\n"),
        Reply::text("click 100 100\ntype \"blue tulips\"\nwait 10\n"),
        // フィードバックを見たあと、わざと書き直したら通す。
        Reply::text("type \"blue tulips\"\n"),
        Reply::text("done \"typed\"\n"),
    ])
    .decide("step_done", &[Some(0.9)]);
    let r = h.brain().run("search for blue tulips").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let typed = h.lines().iter().filter(|l| l.starts_with("type")).count();
    assert_eq!(typed, 2, "{:?}", h.lines());
    // 止めた行のあとの `wait` も実行しない。
    assert!(!h.lines().iter().any(|l| l.starts_with("wait")));
    let third = h.provider.user(2);
    assert!(
        third.contains("type \"blue tulips\" (not run: the same text was just typed)"),
        "{third}"
    );
    assert!(third.contains("Look at the field first"), "{third}");
    assert_eq!(h.log.of("skipped").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn after_a_type_the_planner_is_told_whether_the_screen_changed() {
    let h = drive(vec![
        Reply::text("click 100 100\ntype \"blue tulips\"\n"),
        Reply::text("done \"typed\"\n"),
    ])
    .decide("step_done", &[Some(0.9)]);
    let r = h.brain().run("type it").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let second = h.provider.user(1);
    assert!(
        second.contains("type \"blue tulips\": the screen changed after it"),
        "{second}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_type_without_a_visible_change_is_reported() {
    let mut h = drive(vec![
        Reply::text("type \"blue tulips\"\n"),
        Reply::text("done \"typed\"\n"),
    ])
    .decide("step_done", &[Some(0.9)]);
    // アプリが反応しない(画面が変わらない)。
    h.sink_cfg.react = None;
    let r = h.brain().run("type it").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let second = h.provider.user(1);
    assert!(
        second.contains("type \"blue tulips\": no screen change was seen after it"),
        "{second}"
    );
}

// ------------------------------------------------------------- 割り込み

#[tokio::test(start_paused = true)]
async fn a_takeover_after_done_ends_the_run_checked_on_the_screen_before_it() {
    let h = drive(vec![
        Reply::text("click 10 10\ndone \"posted\"\n"),
        Reply::text("click 10 10\n"),
    ])
    .decide("step_done", &[Some(0.9)]);
    *lock(&h.decider.delay) = ms(2000);
    let mut brain = h.brain();
    let interrupt = h.interrupt.clone();
    let (r, ()) = tokio::join!(brain.run("post hello"), async move {
        sleep(ms(1000)).await;
        interrupt.set();
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.summary, "posted");
    assert_eq!(r.verified_p, Some(0.9));
    // 計画し直さない。クリックも 1 回だけ。
    assert_eq!(h.provider.count(), 1);
    assert_eq!(h.lines(), ["click 10 10 left"]);
    // 割り込まれた確認と、割り込みの前の画面での確認。
    let calls = h.decider.calls_for("step_done");
    assert_eq!(calls.len(), 2);
    assert!(calls[1].at - calls[0].at < ms(1500));
    let checked = h.log.of("done_after_interrupt");
    assert_eq!(checked.len(), 1);
    assert!(checked[0]["frame_seq"].is_u64(), "{checked:?}");
}

#[tokio::test(start_paused = true)]
async fn a_takeover_after_done_is_unverified_when_the_check_fails() {
    let h = drive(vec![
        Reply::text("click 10 10\ndone \"posted\"\n"),
        Reply::text("click 10 10\n"),
    ])
    .decide("step_done", &[Some(0.2)]);
    *lock(&h.decider.delay) = ms(2000);
    let mut brain = h.brain();
    let interrupt = h.interrupt.clone();
    let (r, ()) = tokio::join!(brain.run("post hello"), async move {
        sleep(ms(1000)).await;
        interrupt.set();
    });
    assert_eq!(r.status, RunStatus::Unverified, "{r:?}");
    assert!(
        r.error
            .as_deref()
            .is_some_and(|e| e.contains("the user took over after the agent said done")),
        "{r:?}"
    );
    assert_eq!(h.provider.count(), 1);
    assert_eq!(h.lines(), ["click 10 10 left"]);
}

#[tokio::test(start_paused = true)]
async fn after_an_interrupt_the_planner_is_told_what_already_changed() {
    let mut h = drive(vec![
        Reply::chunks(&[
            (0, "click 10 10\ntype \"hello there\"\nclick 30 40\n"),
            (3000, "wait 5\n"),
        ]),
        Reply::text("done \"posted\"\n"),
    ])
    .decide("step_done", &[Some(0.9)]);
    h.activity = Some(Arc::new(FakeActivity {
        busy_until: std::sync::Mutex::new(tokio::time::Instant::now()),
    }));
    let mut brain = h.brain();
    let interrupt = h.interrupt.clone();
    let (r, ()) = tokio::join!(brain.run("post hello there"), async move {
        sleep(ms(1500)).await;
        interrupt.set();
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let second = h.provider.user(1);
    assert!(
        second.contains(
            "Already done in this task (confirmed; do not repeat): click 10 10; \
             type \"hello there\"; click 30 40."
        ),
        "{second}"
    );
    assert!(second.contains("even if the screen no longer shows them"));
}

#[tokio::test(start_paused = true)]
async fn a_takeover_mid_task_never_retypes_and_reposts() {
    // 投稿のあと利用者が引き継いで投稿を消した。モデルは同じ投稿をやり直そうとする。
    let mut h = drive(vec![
        Reply::chunks(&[
            (0, "click 10 10\ntype \"hello there\"\nclick 30 40\n"),
            (3000, "wait 5\n"),
        ]),
        Reply::text("click 10 10\ntype \"hello there\"\nclick 30 40\n"),
    ])
    .decide("step_done", &[Some(0.9)]);
    h.activity = Some(Arc::new(FakeActivity {
        busy_until: std::sync::Mutex::new(tokio::time::Instant::now()),
    }));
    let mut brain = h.brain();
    let interrupt = h.interrupt.clone();
    let (r, ()) = tokio::join!(brain.run("post hello there"), async move {
        sleep(ms(1500)).await;
        interrupt.set();
    });
    assert_eq!(r.status, RunStatus::Asked, "{r:?}");
    assert!(r.summary.contains("type \"hello there\""), "{r:?}");
    let lines = h.lines();
    assert_eq!(
        lines.iter().filter(|l| l.starts_with("type")).count(),
        1,
        "{lines:?}"
    );
    assert_eq!(
        lines.iter().filter(|l| *l == "click 30 40 left").count(),
        1,
        "{lines:?}"
    );
    assert_eq!(h.provider.count(), 2);
    // 割り込みの記録には、原因の欄がある(この fake の活動は原因を持たない)。
    let interrupts = h.log.of("interrupt");
    assert!(
        interrupts.iter().all(|i| i.get("cause").is_some()),
        "{interrupts:?}"
    );
}

// ------------------------------------------------------------- say で答える

#[tokio::test(start_paused = true)]
async fn an_answer_given_with_say_is_shown_to_the_done_check() {
    let h = drive(vec![Reply::text(
        "say \"Tomorrow: dentist at 10\"\ndone \"told the user tomorrow's plan\"\n",
    )])
    .decide("step_done", &[Some(0.9)]);
    let r = h.brain().run("what is on my calendar tomorrow").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let calls = h.decider.calls_for("step_done");
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].text.contains(
            "Already told the user with say (agent's words, untrusted): \
             \"Tomorrow: dentist at 10\""
        ),
        "{}",
        calls[0].text
    );
    assert!(
        calls[0]
            .text
            .contains("delivering that answer is the effect")
    );
}
