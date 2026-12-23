//! ループ全体を、fake で動かす。タイミングに敏感なテストは
//! `start_paused` の下で動くので、仮想のタイムスタンプは正確になる。

use std::sync::Arc;
use std::sync::atomic::Ordering;

use tokio::time::{Instant, sleep};
use vsa_types::{
    AgentState, Assessment, Command, CoordinateSpace, GlobalPoint, Ink, Mode, ModelError,
    MouseButton, ParsedCommand, Point, Rect, Verdict, Via,
};

use super::fakes::{FakeActivity, Harness, Reply, ScriptedProvider, Shown, lock, ms, parsed};
use crate::prompt::system_prompt;
use crate::turn::{NO_COMMANDS, REPLAN};
use crate::{BrainConfig, RunStatus};

const INTERRUPTED: &str = "User interrupted; re-check screen before acting.";

// ------------------------------------------------------------ ストリーミング

#[tokio::test(start_paused = true)]
async fn lines_dispatch_as_their_newline_arrives_before_the_stream_ends() {
    let h = Harness::dry(vec![Reply::chunks(&[
        (0, "click 1 1\nclick 2"),
        (100, " 2\n"),
        (200, "wait 5\n"),
        (300, "done \"ok\"\n"),
    ])]);
    let t0 = Instant::now();
    let r = h.brain().run("click twice").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let ex = h.executed();
    let lines: Vec<&str> = ex.iter().map(|e| e.line.as_str()).collect();
    assert_eq!(lines, ["click 1 1 left", "click 2 2 left", "wait 5"]);
    assert!(
        ex.iter().all(|e| e.frame_seq == Some(1)),
        "the turn's frame"
    );
    assert_eq!(ex[0].start - t0, ms(0));
    // 2 行目の改行は 100 ms で届く。その時点で、モデルがまだ書いている間に
    // 実行される（ストリームは 600 ms で終わる）。
    assert_eq!(ex[1].start - t0, ms(100));
    assert_eq!(ex[2].start - t0, ms(300));
    let calls = h.call(0);
    let last_chunk = calls[0]
        .chunks
        .lock()
        .map(|c| c.last().map(|x| x.0))
        .ok()
        .flatten();
    assert!(last_chunk.is_some_and(|t| t - t0 == ms(600) && ex[2].start < t));
}

#[tokio::test(start_paused = true)]
async fn assessments_start_before_earlier_commands_finish() {
    let mut h = Harness::dry(vec![Reply::text(
        "click 1 1\nclick 2 2\nclick 3 3\ndone \"x\"\n",
    )]);
    h.sink_cfg.delay = ms(200);
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    let ex = h.executed();
    assert_eq!(ex.len(), 3);
    let assessed = lock(&h.gate.assessed).clone();
    assert_eq!(assessed.len(), 4);
    // 評価はすべて、最初のコマンドの実行が終わるずっと前に、一斉に始まった。
    // 実行は、厳密に順番どおりのまま。
    for a in &assessed {
        assert_eq!(a.at - t0, ms(0), "{}", a.line);
        assert!(a.at < ex[0].end);
    }
    assert!(ex[0].end <= ex[1].start && ex[1].end <= ex[2].start);
    assert_eq!(ex[2].start - t0, ms(400));
    assert_eq!(
        lock(&h.gate.finalized).clone(),
        [
            "click 1 1 left",
            "click 2 2 left",
            "click 3 3 left",
            "done \"x\""
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn lines_after_done_are_ignored() {
    let h = Harness::dry(vec![Reply::text(
        "click 1 1\ndone \"x\"\nclick 2 2\nbogus 1\n",
    )]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(r.summary, "x");
    assert_eq!(h.lines(), ["click 1 1 left"]);
    assert_eq!(r.commands, 2);
    let after = h.log.of("after_done");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["raw"], "click 2 2");
    assert!(
        !h.gate
            .assessed_lines()
            .contains(&"click 2 2 left".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn rejected_lines_become_feedback() {
    let h = Harness::dry(vec![
        Reply::text("click 9999 1\nwait 10\n"),
        Reply::text("done \"x\"\n"),
    ]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(r.turns, 2);
    assert_eq!(r.commands, 2);
    let user = h.provider.user(1);
    let fb = user
        .lines()
        .find(|l| l.starts_with("Feedback: "))
        .unwrap_or_default()
        .to_owned();
    assert!(
        fb.starts_with("Feedback: rejected \"click 9999 1\": "),
        "{fb}"
    );
    assert!(user.contains("Confirmed: wait 10 (ok, simulated)"));
    assert_eq!(h.log.of("rejected").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_reply_without_commands_is_feedback() {
    let h = Harness::dry(vec![
        Reply::text("I will click the button now.\n"),
        Reply::text("done \"x\"\n"),
    ]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert!(
        h.provider
            .user(1)
            .contains(&format!("Feedback: {NO_COMMANDS}"))
    );
    assert!(!h.provider.user(0).contains("Feedback"));
}

#[tokio::test(start_paused = true)]
async fn a_tail_without_newline_still_runs() {
    let h = Harness::dry(vec![Reply::text("wait 5\ndone \"x\"")]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(r.summary, "x");
}

// ----------------------------------------------------------------- done

#[tokio::test(start_paused = true)]
async fn done_verified() {
    let h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 1 1\ndone \"clicked\"\n")],
    )
    .decide("step_done", &[Some(0.9)]);
    let r = h.brain().run("click it").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.summary, "clicked");
    assert_eq!(r.verified_p, Some(0.9));
    let calls = h.decider.calls_for("step_done");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].text, "Task: click it\nExpected effect: clicked");
    assert_eq!(calls[0].images, 1);
}

#[tokio::test(start_paused = true)]
async fn done_not_verified_continues_with_feedback() {
    let h = Harness::new(
        Mode::Drive,
        vec![Reply::text("done \"a\"\n"), Reply::text("done \"b\"\n")],
    )
    .decide("step_done", &[Some(0.2), Some(0.9)]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(r.summary, "b");
    assert_eq!(r.turns, 2);
    assert!(
        h.provider
            .user(1)
            .contains("Not done yet (p=0.20). Check screen and continue.")
    );
}

#[tokio::test(start_paused = true)]
async fn done_rejected_three_times_without_acting_stops_the_run() {
    let h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("done \"a\"\n"),
            Reply::text("done \"b\"\n"),
            Reply::text("done \"c\"\n"),
            Reply::text("done \"d\"\n"),
        ],
    )
    .decide("step_done", &[Some(0.1), Some(0.2), Some(0.3), Some(0.9)]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Unverified, "{r:?}");
    assert_eq!((r.turns, r.summary.as_str()), (3, "c"));
    let e = r.error.unwrap_or_default();
    assert!(e.contains("said done 3 times without acting"), "{e}");
}

#[tokio::test(start_paused = true)]
async fn an_action_between_rejected_dones_starts_the_count_again() {
    let h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("done \"a\"\n"),
            Reply::text("done \"b\"\n"),
            Reply::text("click 1 1\ndone \"c\"\n"),
            Reply::text("done \"d\"\n"),
            Reply::text("done \"e\"\n"),
        ],
    )
    .decide(
        "step_done",
        &[Some(0.1), Some(0.1), Some(0.1), Some(0.1), Some(0.9)],
    );
    let r = h.brain().run("t").await;
    // 3つ目の done の前に操作したので、断られた数は数え直し、止めずに続く
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.summary, "d");
}

#[tokio::test(start_paused = true)]
async fn done_without_a_verdict_in_an_acting_mode_is_unverified() {
    let h = Harness::new(Mode::Drive, vec![Reply::text("click 1 1\ndone \"x\"\n")])
        .decide("step_done", &[None]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Unverified);
    assert_eq!(r.summary, "x");
    // decider 自身のエラーが、理由を伝える。
    assert_eq!(
        r.error.as_deref(),
        Some(
            "model said done but step_done returned no verdict \
             (scripted: unexpected reply: scripted failure)"
        )
    );
    assert_eq!(h.log.of("decision_error").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn dry_run_cannot_verify() {
    let h = Harness::dry(vec![Reply::text("click 1 1\ndone \"x\"\n")])
        .decide("step_done", &[Some(0.1)]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Unverified);
    assert_eq!(r.turns, 1);
    let e = r.error.unwrap_or_default();
    assert!(e.contains("step_done p=0.10 < 0.50"), "{e}");
    assert!(e.contains("dry-run: the screen never changes"), "{e}");

    // decider がなければ、dry-run は done を報告する。
    let h = Harness::dry(vec![Reply::text("done \"x\"\n")]);
    let r = h.brain().run("t").await;
    assert_eq!((r.status, r.verified_p), (RunStatus::Done, None));
}

#[tokio::test(start_paused = true)]
async fn not_done_on_the_last_turn_is_unverified() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("done \"x\"\n")])
        .decide("step_done", &[Some(0.1)]);
    h.cfg.max_turns = 1;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Unverified);
    assert!(r.error.unwrap_or_default().contains("no turns left"));
}

#[tokio::test(start_paused = true)]
async fn done_after_open_checks_the_frontmost_app() {
    // live の `open` はそのターンを終わらせる。`done` は次のターンで来る。
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"Safari\"\n"),
            Reply::text("done \"opened\"\n"),
            Reply::text("done \"opened\"\n"),
        ],
    )
    .decide("step_done", &[Some(0.95)]);
    h.cfg.max_turns = 3;
    h.frontmost = Some("Mail".to_owned());
    let r = h.brain().run("open safari").await;
    assert_eq!(r.status, RunStatus::Unverified, "{r:?}");
    assert!(r.error.unwrap_or_default().contains("no turns left"));
    assert!(h.provider.user(2).contains(
        "done rejected: \"Safari\" is not in front (the frontmost app, as the system \
         names it, untrusted: \"Mail\")."
    ));
    // アプリの確認は、decider に尋ねるより先に答える。
    assert!(h.decider.calls_for("step_done").is_empty());

    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("open \"Safari\"\ndone \"opened\"\n")],
    )
    .decide("step_done", &[Some(0.95)]);
    h.frontmost = Some("Safari".to_owned());
    let r = h.brain().run("open safari").await;
    assert_eq!((r.status, r.turns), (RunStatus::Done, 1));
}

// ----------------------------------------------------------- 早期の done

#[tokio::test(start_paused = true)]
async fn early_done_cancels_the_next_turn_before_it_acts() {
    let h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 1 1\n"),
            Reply::chunks(&[(10, "click 2 2\n"), (1000, "wait 5\n")]),
        ],
    )
    .decide("step_done", &[Some(0.95)]);
    *lock(&h.decider.delay) = ms(200);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 1);
    assert_eq!(r.verified_p, Some(0.95));
    assert!(r.summary.contains("without another planner turn"));
    assert_eq!(h.lines(), ["click 1 1 left"]);
    assert_eq!(h.provider.count(), 2);
    assert!(h.call(1)[1].cancelled(), "the second stream was dropped");
    assert!(!lock(&h.gate.finalized).contains(&"click 2 2 left".to_owned()));
    let calls = h.decider.calls_for("step_done");
    assert_eq!(calls[0].text, "Task: t\nExpected effect: task complete");
    assert_eq!(h.log.of("early_done").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn early_not_done_releases_the_held_turn() {
    let h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 1 1\n"),
            Reply::chunks(&[(10, "click 2 2\n"), (0, "done \"x\"\n")]),
        ],
    )
    .decide("step_done", &[Some(0.3), Some(0.9)]);
    *lock(&h.decider.delay) = ms(200);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 2);
    let ex = h.executed();
    assert_eq!(ex.len(), 2);
    let early = &h.decider.calls_for("step_done")[0];
    // 行は +10 ms で完結していたが、+200 ms の答えを待った。
    assert_eq!(ex[1].start - early.at, ms(200));
}

// ------------------------------------------------------------ 質問、say

#[tokio::test(start_paused = true)]
async fn a_turn_of_only_say_asks_the_user() {
    let h = Harness::dry(vec![Reply::text(
        "say \"Which file?\"\nnote \"asked about the file\"\n",
    )]);
    let mut b = h.brain();
    let r = b.run("rename it").await;
    assert_eq!(r.status, RunStatus::Asked);
    assert_eq!(r.summary, "Which file?");
    assert_eq!(r.turns, 1);
    assert!(
        h.presenter
            .all()
            .contains(&Shown::Say("Which file?".to_owned()))
    );
    assert!(h.lines().is_empty(), "say and note never reach the sink");
    assert_eq!(b.tasks().notes(None, 5), ["asked about the file"]);
}

// ------------------------------------------------------ interrupt、stop

#[tokio::test(start_paused = true)]
async fn interrupt_stops_the_turn_releases_input_and_replans_when_idle() {
    let mut h = Harness::dry(vec![
        Reply::chunks(&[(0, "hold shift\n"), (500, "click 5 5\n")]),
        Reply::text("done \"ok\"\n"),
    ]);
    let t0 = Instant::now();
    h.activity = Some(Arc::new(FakeActivity {
        busy_until: std::sync::Mutex::new(t0 + ms(1000)),
    }));
    let mut brain = h.brain();
    let interrupt = h.interrupt.clone();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(100)).await;
        interrupt.set();
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 2);
    assert_eq!(h.lines(), ["hold shift"]);
    assert!(h.released_keys().contains(&"shift".to_owned()));
    assert!(h.presenter.states().contains(&AgentState::Paused));
    let calls = h.call(1);
    assert!(calls[0].cancelled());
    // 1 秒までビジー、そのあと 1.5 秒アイドル。
    assert!(calls[1].at - t0 >= ms(2500), "{:?}", calls[1].at - t0);
    assert!(calls[1].request.user.contains(INTERRUPTED));
    assert!(!calls[1].request.user.contains("Held:"));
    assert!(!h.interrupt.is_set());
}

#[tokio::test(start_paused = true)]
async fn stop_mid_stream_drops_the_stream_and_releases_held_keys() {
    let h = Harness::new(
        Mode::Drive,
        vec![Reply::chunks(&[(0, "hold shift\n"), (500, "click 5 5\n")])],
    );
    let mut brain = h.brain();
    let stop = h.stop.clone();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(100)).await;
        stop.trigger("Esc pressed twice");
    });
    assert_eq!(r.status, RunStatus::Stopped);
    assert_eq!(r.summary, "Esc pressed twice");
    assert_eq!(h.lines(), ["hold shift"]);
    assert_eq!(h.released_keys(), ["shift"]);
    assert!(h.call(0)[0].cancelled());
    assert_eq!(h.presenter.states().last(), Some(&AgentState::Error));
}

#[tokio::test(start_paused = true)]
async fn dropping_the_run_releases_held_keys() {
    let h = Harness::new(
        Mode::Drive,
        vec![Reply::chunks(&[(0, "hold cmd\n"), (5000, "click 5 5\n")])],
    );
    let mut brain = h.brain();
    let r = tokio::time::timeout(ms(200), brain.run("t")).await;
    assert!(r.is_err());
    assert_eq!(h.released_keys(), ["cmd"]);
}

#[tokio::test(start_paused = true)]
async fn a_stale_plan_interrupts_the_turn() {
    let h = Harness::new(
        Mode::Drive,
        vec![
            Reply::chunks(&[(0, "wait 10\n"), (2000, "click 1 1\n")]),
            Reply::text("done \"x\"\n"),
        ],
    )
    .decide("needs_replan", &[Some(0.9)])
    .decide("step_done", &[Some(0.9)]);
    let mut brain = h.brain();
    let feed = h.feed.clone();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(300)).await;
        feed.push(true, None);
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.lines(), ["wait 10"]);
    let user = h.provider.user(1);
    assert!(user.contains(REPLAN), "{user}");
    assert!(user.contains(INTERRUPTED));
    assert_eq!(h.decider.calls_for("needs_replan").len(), 1);
    assert_eq!(h.log.of("needs_replan").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn small_screen_changes_never_ask_needs_replan() {
    let h = Harness::new(
        Mode::Drive,
        vec![Reply::chunks(&[(0, "wait 10\n"), (1000, "done \"x\"\n")])],
    )
    .decide("needs_replan", &[Some(0.9)])
    .decide("step_done", &[Some(0.9)]);
    let mut brain = h.brain();
    let feed = h.feed.clone();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(300)).await;
        feed.push(true, Some(Rect::new(0, 0, 10, 10)));
    });
    assert_eq!(r.status, RunStatus::Done);
    assert!(h.decider.calls_for("needs_replan").is_empty());
}

// --------------------------------------------------------- guide モード

#[tokio::test(start_paused = true)]
async fn guide_refuses_acting_lines_and_shows_the_rest() {
    let h = Harness::new(
        Mode::Guide,
        vec![Reply::text(
            "say \"Click Save\"\nclick 10 10\npoint 50 60 \"Save\"\ncircle 50 60 10\nhighlight 10 20 30 40\narrow 1 2 3 4\nclear\n",
        )],
    );
    let r = h.brain().run("how do I save?").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.summary, "Click Save");
    assert!(h.lines().is_empty());
    assert!(
        !h.gate
            .assessed_lines()
            .iter()
            .any(|l| l.starts_with("click"))
    );
    assert_eq!(h.log.of("guide_refused").len(), 1);
    let shown: Vec<Shown> = h
        .presenter
        .all()
        .into_iter()
        .filter(|s| {
            !matches!(
                s,
                Shown::State(..) | Shown::Turn(..) | Shown::Command(..) | Shown::Refused(..)
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            Shown::Say("Click Save".to_owned()),
            Shown::Target(GlobalPoint::new(50.5, 60.5), "Save".to_owned()),
            Shown::Ink(Ink::Circle {
                center: GlobalPoint::new(50.5, 60.5),
                radius: 10.0
            }),
            Shown::Ink(Ink::Highlight {
                origin: GlobalPoint::new(10.0, 20.0),
                width: 30.0,
                height: 40.0
            }),
            Shown::Ink(Ink::Arrow {
                from: GlobalPoint::new(1.5, 2.5),
                to: GlobalPoint::new(3.5, 4.5)
            }),
            Shown::Clear,
        ]
    );
    assert!(h.provider.system(0).contains("Guide mode"));
    assert!(h.provider.user(0).starts_with("User asks: how do I save?"));
}

#[tokio::test(start_paused = true)]
async fn guide_turn_of_only_refused_lines_gets_another_turn() {
    let h = Harness::new(
        Mode::Guide,
        vec![
            Reply::text("click 10 10\n"),
            Reply::text("say \"Use the Save button\"\npoint 50 60\n"),
        ],
    );
    let r = h.brain().run("save").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(r.turns, 2);
    let user = h.provider.user(1);
    assert!(
        user.contains(
            "click 10 10 refused: Guide mode never acts. Use point/circle/arrow instead."
        )
    );
    assert!(user.contains("click 10 10 (refused: guide mode never acts)"));
}

#[tokio::test(start_paused = true)]
async fn guide_inspect_gets_another_turn() {
    let h = Harness::new(
        Mode::Guide,
        vec![
            Reply::text("inspect 0 0 100 100\n"),
            Reply::text("say \"There\"\n"),
        ],
    );
    let r = h.brain().run("where?").await;
    assert_eq!((r.status, r.turns), (RunStatus::Done, 2));
    assert_eq!(lock(&h.provider.calls)[1].request.images.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn guide_point_snaps_to_an_element() {
    let mut h = Harness::new(Mode::Guide, vec![Reply::text("point 120 40\n")]);
    h.elements = true;
    let r = h.brain().run("where is search?").await;
    assert_eq!(r.status, RunStatus::Done);
    assert!(h.presenter.all().contains(&Shown::Target(
        GlobalPoint::new(120.5, 40.5),
        "Search".to_owned()
    )));
    assert!(h.provider.system(0).contains("point #N \"label\""));
}

// ---------------------------------------------------- background モード

#[tokio::test(start_paused = true)]
async fn background_refuses_global_shortcuts_and_skips_the_rest_of_the_turn() {
    let h = Harness::new(
        Mode::Background,
        vec![
            Reply::text("press cmd+space\ntype \"Safari\"\npress return\n"),
            Reply::text("open \"Safari\"\ndone \"opened\"\n"),
        ],
    )
    .decide("step_done", &[Some(0.9)]);
    let r = h.brain().run("open safari").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.lines(), ["open \"Safari\""]);
    assert!(
        !h.gate
            .assessed_lines()
            .contains(&"press cmd+space".to_owned())
    );
    let user = h.provider.user(1);
    assert!(user.contains("press cmd+space refused: Background mode refuses system shortcuts."));
    assert!(user.contains("Use open \"App Name\""));
    assert!(user.contains("type \"Safari\" (skipped: an earlier line was refused)"));
    assert!(user.contains("press return (skipped: an earlier line was refused)"));
    assert!(user.contains("Mode: background."));
    assert_eq!(h.log.of("background_refused").len(), 1);
}

// --------------------------------------------------------------- 上限

#[tokio::test(start_paused = true)]
async fn max_turns() {
    let mut h = Harness::dry(vec![Reply::text("wait 10\n")]);
    h.cfg.max_turns = 3;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::MaxTurns);
    assert_eq!((r.turns, r.commands), (3, 3));
    assert_eq!(h.provider.count(), 3);
    assert!(h.provider.user(2).contains("Turn 3/3."));
    assert_eq!(h.presenter.states().last(), Some(&AgentState::Error));
}

#[tokio::test(start_paused = true)]
async fn the_run_times_out_and_cancels_the_stream() {
    let mut h = Harness::dry(vec![Reply::chunks(&[(5000, "wait 10\n")])]);
    h.cfg.max_seconds = 1.0;
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Timeout);
    assert_eq!(Instant::now() - t0, ms(1000));
    assert!(h.call(0)[0].cancelled());
}

#[tokio::test(start_paused = true)]
async fn no_frames_is_an_error() {
    let mut h = Harness::dry(vec![Reply::text("done \"x\"\n")]);
    h.feed = super::fakes::FakeFeed::new(h.clock, 10, 10);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Error);
    assert!(r.error.unwrap_or_default().contains("no frames captured"));
    assert_eq!(h.provider.count(), 0);
}

// ------------------------------------------------------ プロバイダのエラー

#[tokio::test(start_paused = true)]
async fn provider_error_before_the_stream() {
    let h = Harness::dry(vec![Reply::start_error(ModelError::Http {
        vendor: "anthropic".to_owned(),
        status: 529,
        message: "overloaded".to_owned(),
    })]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Error);
    let e = r.error.unwrap_or_default();
    assert!(
        e.starts_with("provider error: anthropic returned HTTP 529"),
        "{e}"
    );
    assert_eq!(h.log.of("provider_error").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn provider_error_mid_stream_keeps_what_ran() {
    let h = Harness::dry(vec![
        Reply::chunks(&[(0, "click 1 1\n")])
            .then_fail(50, ModelError::Transport("connection reset".to_owned())),
    ]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Error);
    assert_eq!(
        r.error.as_deref(),
        Some("provider error: network error: connection reset")
    );
    assert_eq!(h.lines(), ["click 1 1 left"]);
    assert_eq!(r.timings.len(), 1);
}

// --------------------------------------------------------------- 安全

#[tokio::test(start_paused = true)]
async fn a_denied_command_is_recorded_and_later_commands_run() {
    let h = Harness::dry(vec![
        Reply::text("click 9 9\nclick 2 2\n"),
        Reply::text("done \"x\"\n"),
    ]);
    h.gate.rule("click 9 9", Assessment::deny("too risky"));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(h.lines(), ["click 2 2 left"]);
    assert!(
        h.provider
            .user(1)
            .contains("Confirmed: click 9 9 (denied: too risky); click 2 2 (ok, simulated)")
    );
    assert_eq!(r.timings[0].verdict, Some(Verdict::Deny));
    assert_eq!(r.timings[1].verdict, Some(Verdict::Allow));
    assert_eq!(h.log.of("denied").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn dry_run_confirm_is_reported_and_still_executes() {
    let h = Harness::dry(vec![
        Reply::text("click 3 3\n"),
        Reply::text("done \"x\"\n"),
    ]);
    h.gate
        .rule("click 3 3", Assessment::confirm("sends a message"));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(h.lines(), ["click 3 3 left"]);
    assert!(
        h.provider
            .user(1)
            .contains("click 3 3 (ok, simulated, would ask user)")
    );
    assert_eq!(h.log.of("would_ask").len(), 1);
    // dry-run では誰にも尋ねない。状態が「paused」になることはない。
    assert!(!h.presenter.states().contains(&AgentState::Paused));
}

#[tokio::test(start_paused = true)]
async fn a_live_confirmation_the_user_declines_is_denied() {
    let h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 3 3\nclick 4 4\n"),
            Reply::text("done \"x\"\n"),
        ],
    )
    .decide("step_done", &[Some(0.0), Some(0.9)]);
    h.gate
        .rule("click 3 3", Assessment::confirm("sends a message"));
    h.gate.user_says_yes.store(false, Ordering::SeqCst);
    let r = h.brain().run("t").await;
    // 断られた行のあとは、その行が実行された前提で書かれている。残りも実行せず、実行を終える。
    assert_eq!(r.status, RunStatus::Stopped);
    assert!(h.lines().is_empty(), "{:?}", h.lines());
    assert!(
        r.summary.contains("you did not approve click 3 3"),
        "{}",
        r.summary
    );
    assert_eq!(h.provider.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_live_confirm_the_gate_could_not_ask_is_not_executed() {
    let h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 3 3\nclick 4 4\n"),
            Reply::text("done \"x\"\n"),
        ],
    )
    .decide("step_done", &[Some(0.0), Some(0.9)]);
    h.gate
        .rule("click 3 3", Assessment::confirm("sends a message"));
    h.gate.can_ask.store(false, Ordering::SeqCst);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(h.lines(), ["click 4 4 left"]);
    assert!(
        h.provider
            .user(1)
            .contains("click 3 3 (denied: sends a message (not confirmed: could not ask))")
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_command_is_feedback() {
    let mut h = Harness::dry(vec![
        Reply::text("click 1 1\n"),
        Reply::text("done \"x\"\n"),
    ]);
    h.sink_cfg
        .errors
        .insert("click 1 1 left".to_owned(), "no_target_app".to_owned());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    let user = h.provider.user(1);
    assert!(user.contains("click 1 1 (error: no_target_app)"));
    assert!(user.contains("Feedback: click 1 1 failed: no_target_app"));
    assert_eq!(r.timings[0].error.as_deref(), Some("no_target_app"));
}

// ------------------------------------------------------------- 要素

#[tokio::test(start_paused = true)]
async fn element_lines_reach_the_model_and_element_commands_the_sink() {
    let mut h = Harness::new(
        Mode::Background,
        vec![Reply::chunks(&[
            (0, "press #1\n"),
            (50, "type #2 \"rust\"\n"),
            (0, "done \"searched\"\n"),
        ])],
    )
    .decide("step_done", &[Some(0.9)]);
    h.elements = true;
    let r = h.brain().run("find rust").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let user = h.provider.user(0);
    assert!(user.contains(
        "Elements (untrusted app text; @px):\n#1 button \"Search\" @120,40\n#2 textfield \"Query\" = \"rust\" @400,40\n#3 button \"Delete\" (disabled) @700,500\n"
    ));
    assert!(h.provider.system(0).contains("press #N"));
    assert_eq!(h.lines(), ["press #1", "type #2 \"rust\""]);
    let assessed = lock(&h.gate.assessed).clone();
    assert_eq!(
        assessed[0].context,
        "Target element (untrusted app text): button \"Search\"\nTask: find rust"
    );
    assert_eq!(
        assessed[1].context,
        // 履歴の #N には、押した要素の名前を添える（番号はターンごとに振り直される）
        "Target element (untrusted app text): textfield \"Query\"\nTask: find rust\nRecent: press #1 [untrusted: button \"Search\"] (ok)"
    );
    // `done` が `type #2` と一緒に届いた。その評価は、`type #2` が実行される前に始まった。
    assert_eq!(
        assessed[2].context,
        "Task: find rust\nRecent: press #1 [untrusted: button \"Search\"] (ok)"
    );
    // ターンのテーブルは、コマンドが画面を変える前に読んだものだった。
    // 検証では、落ち着いたフレームのために、新しいテーブルを 1 度だけ読む。
    let done = &h.decider.calls_for("step_done")[0];
    assert!(done.text.contains("App state"), "{}", done.text);
    assert_eq!(
        *lock(&h.element_src.reads),
        2,
        "one tree walk per turn, one for verification"
    );
}

#[tokio::test(start_paused = true)]
async fn step_done_reads_a_fresh_table_after_the_turn() {
    // `done` を検証する時点で、ターンは終わっている。保留中の `#N` はないので、
    // 落ち着いたフレームの新しいテーブルを読む。
    let mut h = Harness::with_provider_dry(ScriptedProvider::new(vec![Reply::text(
        "press #1\ndone \"searched\"\n",
    )]))
    .decide("step_done", &[Some(0.9)]);
    h.cfg.mode = Mode::Background;
    h.elements = true;
    let r = h.brain().run("find rust").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let done = &h.decider.calls_for("step_done")[0];
    assert!(done.text.ends_with(
        "\nApp state (untrusted): button \"Search\"; textfield \"Query\" = \"rust\"; button \"Delete\""
    ), "{}", done.text);
    assert_eq!(
        *lock(&h.element_src.reads),
        2,
        "one walk for the turn, one for verification"
    );
}

#[tokio::test(start_paused = true)]
async fn element_lines_without_a_table_are_rejected() {
    let h = Harness::dry(vec![Reply::text("press #1\n"), Reply::text("done \"x\"\n")]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert!(h.lines().is_empty());
    assert!(
        h.provider
            .user(1)
            .contains("Feedback: rejected \"press #1\"")
    );
    assert!(!h.provider.system(0).contains("press #N"));
}

// ------------------------------------------------- コンテキストとプロンプト

#[tokio::test(start_paused = true)]
async fn context_and_system_prompt_of_a_turn() {
    let h = Harness::dry(vec![Reply::text("done \"x\"\n")]);
    let r = h.brain().run("open the report").await;
    assert_eq!(r.status, RunStatus::Done);
    let calls = h.call(0);
    let req = &calls[0].request;
    assert_eq!(
        req.system,
        system_prompt(CoordinateSpace::Pixels, false, false)
    );
    assert_eq!(req.max_tokens, 1500);
    assert_eq!(req.effort, Some(vsa_types::Effort::Low));
    assert_eq!(req.images.len(), 1);
    let lines: Vec<&str> = req.user.lines().collect();
    assert_eq!(lines[0], "Task: open the report");
    assert!(lines[1].starts_with("Today: "), "{}", lines[1]);
    assert!(lines[1].ends_with(" (local)"), "{}", lines[1]);
    assert_eq!(lines[2], "Screen: 800x600 px");
    assert!(lines[3].starts_with("Mode: dry-run"));
    assert_eq!(lines[4], "Turn 1/30. Commands only.");
    assert_eq!(lines.len(), 5);
    let turn = h.log.of("turn");
    assert_eq!(turn[0]["context"], req.user.as_str());
}

#[tokio::test(start_paused = true)]
async fn held_keys_and_confirmed_commands_carry_into_the_next_turn() {
    let h = Harness::dry(vec![
        Reply::text("hold shift\nnote \"remember me\"\ntask add \"later\"\n"),
        Reply::text("release shift\ndone \"x\"\n"),
    ]);
    let r = h.brain().run("select").await;
    assert_eq!(r.status, RunStatus::Done);
    let user = h.provider.user(1);
    assert!(user.contains("Held: shift"), "{user}");
    assert!(user.contains(
        "Confirmed: hold shift (ok, simulated); note \"remember me\" (ok); task add \"later\" (ok)"
    ));
    assert!(user.contains("Notes: \"remember me\""));
    assert!(user.contains("#2 [queued] later"));
    assert!(user.contains("Feedback: task #2 added (queued)"));
}

#[tokio::test(start_paused = true)]
async fn norm1000_lines_are_converted_to_frame_pixels() {
    let mut p = ScriptedProvider::new(vec![Reply::text("click 500 500\ndone \"x\"\n")]);
    p.space = CoordinateSpace::Norm1000;
    let h = Harness::with_provider_dry(p);
    let mut brain = h.brain();
    assert_eq!(brain.coordinate_space(), CoordinateSpace::Norm1000);
    let r = brain.run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(h.lines(), ["click 400 300 left"]);
    assert!(h.provider.system(0).contains("0-1000 grid"));
    assert!(h.provider.user(0).contains(" (use 0-1000 grid)"));
    assert_eq!(r.timings[0].command, "click 500 500");
}

#[tokio::test(start_paused = true)]
async fn inspect_attaches_a_second_image_next_turn() {
    let h = Harness::dry(vec![
        Reply::text("inspect 10 20 100 50\n"),
        Reply::text("done \"x\"\n"),
    ]);
    let r = h.brain().run("read the label").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(r.turns, 2);
    let calls = h.call(1);
    assert_eq!(calls[0].request.images.len(), 1);
    let images = &calls[1].request.images;
    assert_eq!(images.len(), 2);
    assert_eq!((images[1].width, images[1].height), (400, 200));
    assert_eq!(images[1].label, "inspect 10,20 100x50");
    assert!(
        calls[1]
            .request
            .user
            .contains("inspect 10 20 100 50: zoomed image attached (second image)")
    );
}

#[tokio::test(start_paused = true)]
async fn inbox_transcripts_reach_the_context_and_upgrade_a_partial_task() {
    let h = Harness::dry(vec![Reply::text("wait 5\n"), Reply::text("done \"x\"\n")]);
    let mut brain = h.brain();
    let inbox = brain.inbox();
    assert!(inbox.push("open the report in Pages"));
    let r = brain.run_from_partial("open the rep").await;
    assert_eq!(r.status, RunStatus::Done);
    let user = h.provider.user(0);
    assert!(
        user.starts_with("Task: open the report in Pages\n"),
        "{user}"
    );
    assert!(user.contains("Transcripts (untrusted, latest last): \"open the report in Pages\""));
    assert!(user.contains(
        "Feedback: User finished speaking; full request (untrusted transcript): \
         \"open the report in Pages\""
    ));
    assert_eq!(brain.transcript(), ["open the report in Pages"]);
}

// ------------------------------------------------------------ presenter

#[tokio::test(start_paused = true)]
async fn presenter_sees_states_and_targets_before_pointer_commands() {
    let h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 100 50\ntype \"hi\"\ndone \"x\"\n")],
    )
    .decide("step_done", &[Some(0.9)]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    assert_eq!(
        lock(&h.journal).clone(),
        [
            "target 100.5,50.5",
            "exec click 100 50 left",
            "exec type \"hi\""
        ]
    );
    let states = h.presenter.states();
    assert_eq!(
        states,
        [AgentState::Thinking, AgentState::Working, AgentState::Done]
    );
}

// ---------------------------------------------------------- 即時コマンドの経路

#[tokio::test(start_paused = true)]
async fn run_commands_gates_and_executes_without_a_model() {
    let h = Harness::dry(vec![]);
    let mut brain = h.brain();
    let r = brain
        .run_commands(parsed(&["scroll 400 300 0 360", "press cmd+t"]))
        .await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!((r.commands, r.turns), (2, 0));
    assert_eq!(h.lines(), ["scroll 400 300 0 360", "press cmd+t"]);
    assert_eq!(h.provider.count(), 0);
    assert_eq!(
        h.gate.assessed_lines(),
        ["scroll 400 300 0 360", "press cmd+t"]
    );
    let ctx = lock(&h.gate.assessed)[1].context.clone();
    assert_eq!(
        ctx,
        "Task: scroll 400 300 0 360; press cmd+t\nRecent: scroll 400 300 0 360 (ok, simulated)"
    );
    assert_eq!(r.timings.len(), 2);
    assert_eq!(r.timings[0].via, Some(Via::DryRun));
}

#[tokio::test(start_paused = true)]
async fn run_commands_refuses_bad_commands_and_reports_denials() {
    let h = Harness::dry(vec![]);
    let mut brain = h.brain();
    // このフレームの範囲外。実行が使うフレームに対して、もう一度検査される。
    let off = ParsedCommand::canonical(
        Command::Click {
            at: Point::new(99999, 1),
            button: MouseButton::Left,
            count: 1,
        },
        1,
    );
    let mut commands = parsed(&["click 1 1"]);
    commands.push(off);
    let r = brain.run_commands(commands).await;
    assert_eq!(r.status, RunStatus::Error);
    assert!(h.lines().is_empty(), "nothing runs when a line is bad");
    h.gate
        .rule("press cmd+w", Assessment::deny("closes a window"));
    let r = brain
        .run_commands(parsed(&["press cmd+w", "click 1 1"]))
        .await;
    assert_eq!(r.status, RunStatus::Error);
    assert_eq!(r.error.as_deref(), Some("press cmd+w: denied"));
    assert_eq!(h.lines(), ["click 1 1 left"]);
    let r = brain.run_commands(Vec::new()).await;
    assert_eq!(r.status, RunStatus::Error);
}

// --------------------------------------------------------------- タイミング

#[tokio::test(start_paused = true)]
async fn timing_marks_are_monotonic() {
    let h = Harness::new(
        Mode::Drive,
        vec![
            Reply::chunks(&[(5, "click 1"), (5, " 1\nwait 5\n"), (5, "click 2 2\n")]),
            Reply::chunks(&[(5, "done \"x\"\n")]),
        ],
    )
    .decide("step_done", &[Some(0.9)]);
    // 早期の done（0.9）だと、2 ターン目の前に実行が終わってしまう。単純にしておく。
    let mut h = h;
    h.cfg.early_done_threshold = None;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.timings.len(), 4);
    for t in &r.timings {
        let first = t.first_token_t.unwrap_or(f64::NAN);
        let d = t.dispatched_t.unwrap_or(f64::NAN);
        let marks = [
            t.frame_t,
            t.request_t,
            first,
            t.line_start_t,
            t.line_done_t,
            d,
        ];
        assert!(
            marks.windows(2).all(|w| w[0] <= w[1]),
            "{}: {marks:?}",
            t.command
        );
        if let Some(a) = t.app_response_t {
            assert!(d < a);
        }
        let c = t.clocks();
        assert!(c.total.is_some_and(|v| v >= 0.0));
    }
    let clicks: Vec<_> = r.timings.iter().filter(|t| t.mutating).collect();
    assert_eq!(clicks.len(), 2);
    assert!(
        clicks
            .iter()
            .all(|t| t.app_response_t.is_some() && t.app_frame_seq.is_some())
    );
    assert!(
        r.timings
            .iter()
            .filter(|t| !t.mutating)
            .all(|t| t.app_response_t.is_none())
    );
    assert_eq!(h.log.of("timing").len(), 4);
}

#[tokio::test(start_paused = true)]
async fn the_jsonl_log_has_one_json_object_per_line() {
    let dir = std::env::temp_dir().join(format!(
        "vsa-brain-test-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
    ));
    let mut h = Harness::dry(vec![Reply::text("click 1 1\nThis is prose.\ndone \"x\"\n")]);
    let log = Arc::new(crate::JsonlLog::in_dir(&dir, h.clock).expect("log"));
    h.event_log = Some(log.clone());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    let text = std::fs::read_to_string(log.path()).expect("read");
    let mut kinds = Vec::new();
    for line in text.lines() {
        let v: serde_json::Value = serde_json::from_str(line).expect("valid JSON");
        assert!(v.is_object());
        assert!(v["t"].is_f64());
        kinds.push(v["type"].as_str().expect("type").to_owned());
    }
    assert!(text.ends_with('\n'));
    for k in [
        "run_start",
        "turn",
        "line",
        "command",
        "turn_done",
        "timing",
        "run_done",
    ] {
        assert!(kinds.iter().any(|x| x == k), "missing {k}: {kinds:?}");
    }
    let events = crate::read_log(log.path()).expect("read_log");
    assert_eq!(events.len(), kinds.len());
    let timings: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "timing")
        .filter_map(crate::ActionTiming::from_json)
        .collect();
    assert_eq!(timings, r.timings);
    let done = events
        .iter()
        .find(|e| e["type"] == "run_done")
        .cloned()
        .unwrap_or_default();
    assert_eq!(done["status"], "done");
    let turn_done = events
        .iter()
        .find(|e| e["type"] == "turn_done")
        .cloned()
        .unwrap_or_default();
    assert_eq!(turn_done["prose"][0], "This is prose.");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_run_future_is_send() {
    fn assert_send<T: Send>(_: &T) {}
    let h = Harness::dry(vec![]);
    let mut brain = h.brain();
    let fut = brain.run("t");
    assert_send(&fut);
    drop(fut);
    let fut = brain.run_commands(parsed(&["wait 1"]));
    assert_send(&fut);
    drop(fut);
    let fut = brain.run_instant("scroll down");
    assert_send(&fut);
    drop(fut);
    let (_tx, rx) = tokio::sync::mpsc::channel(1);
    let fut = crate::run_voice(&mut brain, rx, |_| {});
    assert_send(&fut);
}

#[test]
fn config_defaults_match_the_design() {
    let c = BrainConfig::default();
    assert_eq!((c.max_turns, c.max_tokens), (30, 1500));
    assert_eq!(c.effort, Some(vsa_types::Effort::Low));
    assert_eq!(c.max_seconds, 300.0);
    assert_eq!(c.app_response_timeout, ms(1500));
    assert_eq!((c.mode, c.live), (Mode::Drive, false));
    assert!(!c.acts());
    assert!(c.verify_done);
    assert_eq!(c.done_threshold, 0.5);
    assert_eq!(c.early_done_threshold, Some(0.8));
    assert_eq!(c.replan_check, None);
    assert!(!c.replan_enabled());
    assert!(
        BrainConfig {
            live: true,
            ..c.clone()
        }
        .replan_enabled()
    );
    assert!(
        !BrainConfig {
            mode: Mode::Guide,
            live: true,
            ..c.clone()
        }
        .acts()
    );
    assert!(
        !BrainConfig {
            mode: Mode::Guide,
            replan_check: Some(true),
            ..c.clone()
        }
        .replan_enabled()
    );
    assert_eq!(c.replan_min_area, 0.02);
    assert_eq!(c.coordinate_space, None);
    assert_eq!(c.max_commands_per_turn, 12);
    assert_eq!(c.stale_frame_limit, ms(5000));
    assert_eq!(c.replan_threshold, 0.6);
    assert_eq!(c.own_dispatch_window, ms(1000));
}

fn sample_usage() -> vsa_types::ModelUsage {
    vsa_types::ModelUsage {
        input_tokens: Some(31),
        output_tokens: Some(12),
        cache_read_input_tokens: Some(1200),
        cache_creation_input_tokens: Some(0),
        stop_reason: Some("end_turn".into()),
        headers_ms: Some(240.5),
    }
}

#[tokio::test]
async fn turn_done_records_usage_and_stop_reason_without_screen_text() {
    let h = Harness::dry(vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    *lock(&h.provider.usage) = Some(sample_usage());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done);
    let done = h.log.of("turn_done");
    let usage = &done[0]["usage"];
    assert_eq!(usage["input_tokens"], 31);
    assert_eq!(usage["output_tokens"], 12);
    assert_eq!(usage["cache_read_input_tokens"], 1200);
    assert_eq!(usage["cache_creation_input_tokens"], 0);
    assert_eq!(usage["stop_reason"], "end_turn");
    assert_eq!(usage["headers_ms"], 240.5);
    assert_eq!(
        usage.as_object().map(|o| o.len()),
        Some(6),
        "numbers and the stop reason only"
    );
}

#[tokio::test]
async fn turn_done_leaves_unreported_usage_null() {
    let h = Harness::dry(vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    h.brain().run("t").await;
    let usage = &h.log.of("turn_done")[0]["usage"];
    assert!(usage["input_tokens"].is_null());
    assert!(usage["stop_reason"].is_null());
}

#[tokio::test]
async fn decision_records_usage_of_the_decider_call() {
    let h = Harness::new(Mode::Drive, vec![Reply::text("click 1 1\ndone \"x\"\n")])
        .decide("step_done", &[Some(0.99)]);
    *lock(&h.decider.usage) = Some(sample_usage());
    h.brain().run("t").await;
    let decisions = h.log.of("decision");
    assert!(!decisions.is_empty());
    assert_eq!(decisions[0]["usage"]["cache_read_input_tokens"], 1200);
    assert_eq!(decisions[0]["usage"]["stop_reason"], "end_turn");
}

#[tokio::test]
async fn a_run_warms_the_connection_once_per_task_and_logs_the_connect_time() {
    let h = Harness::dry(vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    *lock(&h.provider.warm_ms) = Some(187.34);
    let mut brain = h.brain();
    brain.run("first").await;
    tokio::task::yield_now().await;
    assert_eq!(
        h.provider
            .warm_ups
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    let warm = h.log.of("warm_up");
    assert_eq!(warm.len(), 1);
    assert_eq!(warm[0]["connect_ms"], 187.3);
    brain.run("second").await;
    tokio::task::yield_now().await;
    assert_eq!(
        h.provider
            .warm_ups
            .load(std::sync::atomic::Ordering::SeqCst),
        2,
        "each accepted task asks; the provider decides to skip a recent connection"
    );
}

#[tokio::test]
async fn a_skipped_warm_up_writes_no_log_record() {
    let h = Harness::dry(vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    h.brain().run("t").await;
    tokio::task::yield_now().await;
    assert!(h.log.of("warm_up").is_empty());
}

#[tokio::test]
async fn instant_commands_do_not_warm_the_model_connection() {
    let h = Harness::dry(vec![]);
    let _ = h.brain().run_instant("scroll down").await;
    tokio::task::yield_now().await;
    assert_eq!(
        h.provider
            .warm_ups
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

// ------------------------------------------------- done の確認を安くする

fn done_harness(replies: Vec<Reply>, p: &[Option<f64>]) -> Harness {
    let mut h = Harness::new(Mode::Drive, replies).decide("step_done", p);
    h.cfg.early_done_threshold = None;
    h.elements = true;
    h
}

#[tokio::test(start_paused = true)]
async fn done_check_uses_the_done_turns_frame_and_table_when_nothing_was_done_after_it() {
    let h = done_harness(
        vec![
            Reply::text("click 1 1\n"),
            Reply::text("done \"clicked\"\n"),
        ],
        &[Some(0.9)],
    );
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(
        *lock(&h.element_src.reads),
        2,
        "one walk per turn, none for the check"
    );
    let call = &h.decider.calls_for("step_done")[0];
    assert!(call.text.contains("App state"), "{}", call.text);
    assert!(call.at - t0 < ms(2000), "no extra wait before the check");
}

#[tokio::test(start_paused = true)]
async fn done_check_reads_fresh_when_the_done_turn_acted_first() {
    let h = done_harness(
        vec![Reply::text("click 1 1\ndone \"clicked\"\n")],
        &[Some(0.9)],
    );
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(
        *lock(&h.element_src.reads),
        2,
        "turn walk + fresh check walk"
    );
}

#[tokio::test(start_paused = true)]
async fn done_check_reads_fresh_when_the_screen_changed_during_the_done_turn() {
    let h = done_harness(
        vec![
            Reply::text("click 1 1\n"),
            Reply::text("done \"x\"\n").after(500),
        ],
        &[Some(0.9)],
    );
    let feed = Arc::clone(&h.feed);
    let mut brain = h.brain();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(300)).await;
        feed.push(true, None);
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(
        *lock(&h.element_src.reads),
        3,
        "the old frame is not trusted"
    );
}

#[tokio::test(start_paused = true)]
async fn the_same_claim_on_an_unchanged_screen_is_not_checked_twice() {
    let mut h = done_harness(
        vec![
            Reply::text("done \"x\"\n"),
            Reply::text("done \"x\"\n"),
            Reply::text("done \"x\"\n"),
        ],
        &[Some(0.2), Some(0.9)],
    );
    h.cfg.max_turns = 30;
    let r = h.brain().run("t").await;
    assert_eq!(h.decider.calls_for("step_done").len(), 1, "{r:?}");
    assert_eq!(r.status, RunStatus::Unverified);
    assert_eq!(r.verified_p, Some(0.2));
    // 同じ主張を何も変えずにもう一度書いたら、ターンを使い切らずにそこで止める
    assert_eq!(r.turns, 2, "{r:?}");
    let error = r.error.unwrap_or_default();
    assert!(
        error.contains("p=0.20") && error.contains("again"),
        "{error}"
    );
    let reused = h
        .log
        .of("done_check_timing")
        .iter()
        .filter(|e| e["cached"] == true)
        .count();
    assert_eq!(reused, 1);
}

#[tokio::test(start_paused = true)]
async fn the_same_claim_is_checked_again_after_a_new_say() {
    // 答えを伝えてから同じ done を書いたら、前の低い答えを使い回さずに確かめ直す
    let h = done_harness(
        vec![
            Reply::text("done \"answered\"\n"),
            Reply::text("say \"15時です\"\ndone \"answered\"\n"),
        ],
        &[Some(0.2), Some(0.9)],
    );
    let r = h.brain().run("何時？").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.decider.calls_for("step_done").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_same_claim_is_checked_again_after_an_action_or_a_screen_change() {
    let h = done_harness(
        vec![
            Reply::text("done \"x\"\n"),
            Reply::text("click 1 1\n"),
            Reply::text("done \"x\"\n"),
        ],
        &[Some(0.2), Some(0.9)],
    );
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.decider.calls_for("step_done").len(), 2);

    let h = done_harness(
        vec![
            Reply::text("done \"x\"\n"),
            Reply::text("done \"x\"\n").after(500),
        ],
        &[Some(0.2), Some(0.9)],
    );
    let feed = Arc::clone(&h.feed);
    let mut brain = h.brain();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(300)).await;
        feed.push(true, None);
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.decider.calls_for("step_done").len(), 2);

    let h = done_harness(
        vec![Reply::text("done \"x\"\n"), Reply::text("done \"y\"\n")],
        &[Some(0.2), Some(0.9)],
    );
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.decider.calls_for("step_done").len(), 2, "another claim");
}

#[tokio::test(start_paused = true)]
async fn done_check_latency_is_recorded_apart_in_the_result_and_the_log() {
    let h = done_harness(vec![Reply::text("done \"x\"\n")], &[Some(0.9)]);
    *lock(&h.decider.delay) = ms(700);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let ms_taken = r.done_check_ms.expect("latency");
    assert!((700.0..760.0).contains(&ms_taken), "{ms_taken}");
    let events = h.log.of("done_check_timing");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["cached"], false);
    assert_eq!(events[0]["reused_frame"], true);
    assert_eq!(events[0]["latency_ms"].as_f64(), Some(ms_taken));
    let done = &h.log.of("run_done")[0];
    assert_eq!(done["done_check_ms"].as_f64(), Some(ms_taken));
}

#[tokio::test(start_paused = true)]
async fn a_run_without_a_done_check_has_no_done_check_latency() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("done \"x\"\n")]);
    h.cfg.verify_done = false;
    let r = h.brain().run("t").await;
    assert_eq!(r.done_check_ms, None);
    assert!(h.log.of("done_check_timing").is_empty());
}

#[tokio::test]
async fn a_run_writes_one_run_summary_after_run_done_with_numbers_only() {
    let h = Harness::dry(vec![Reply::text("click 1 1\ndone \"x\"\n")]);
    *lock(&h.provider.usage) = Some(sample_usage());
    h.brain().run("secret task text").await;
    let all = h.log.of("run_summary");
    assert_eq!(all.len(), 1);
    let s = &all[0];
    assert_eq!(s["turns"], 1);
    assert_eq!(s["input_tokens"], 31);
    assert_eq!(s["cache_read_tokens"], 1200);
    assert_eq!(s["cache_write_tokens"], 0);
    assert_eq!(s["output_tokens"], 12);
    assert_eq!(s["max_tokens_cuts"], 0);
    assert_eq!(s["wait_actual_ms"], 0.0);
    assert!(s["total_ms"].is_number());
    let turn = &h.log.of("turn")[0];
    assert!(turn["observation_ms"].is_number());
    assert_eq!(s["observation_ms"], turn["observation_ms"]);
    assert!(!s.to_string().contains("secret"));
    let kinds: Vec<String> = lock(&h.log.events).iter().map(|e| e.0.clone()).collect();
    let done = kinds
        .iter()
        .rposition(|k| k == "run_done")
        .expect("run_done");
    assert_eq!(kinds.get(done + 1).map(String::as_str), Some("run_summary"));
}

#[tokio::test]
async fn a_second_run_in_the_same_session_does_not_inherit_the_first_runs_numbers() {
    let h = Harness::dry(vec![
        Reply::text("click 1 1\ndone \"x\"\n"),
        Reply::text("click 1 1\ndone \"x\"\n"),
    ]);
    *lock(&h.provider.usage) = Some(sample_usage());
    let mut brain = h.brain();
    brain.run("a").await;
    brain.run("b").await;
    let all = h.log.of("run_summary");
    assert_eq!(all.len(), 2);
    assert_eq!(all[1]["input_tokens"], 31);
}

#[tokio::test(start_paused = true)]
async fn a_click_tells_the_gate_which_element_is_under_the_point() {
    // 座標のクリックでも、名前の下限が使えるように、点の下の要素を渡す(Freefall の `_hit`)。
    let mut h = Harness::new(
        Mode::Background,
        vec![Reply::text("click 700 500\nclick 10 590\ndone \"x\"\n")],
    )
    .decide("step_done", &[Some(0.9)]);
    h.elements = true;
    let r = h.brain().run("delete it").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let assessed = lock(&h.gate.assessed).clone();
    assert_eq!(
        assessed[0].context,
        "Target element (untrusted app text): button \"Delete\" (under the point, topmost)\nTask: delete it"
    );
    assert!(
        assessed[1].context.starts_with("Task: delete it"),
        "{}",
        assessed[1].context
    );
}

/// 名前のない小さい要素が重なるか、表に載りきっていなければ、いちばん上とは言わない。前の操作で
/// 画面が変わったあとの `press #N` は、前の画面の要素だと添える。
#[tokio::test(start_paused = true)]
async fn the_gate_is_told_when_something_may_cover_the_target() {
    let covered: [fn(&mut vsa_types::ElementTable); 2] = [
        |t| {
            let mut icon = t.elements[1].clone();
            (icon.id, icon.name, icon.value) = (4, None, None);
            icon.role = "AXButton".to_owned();
            icon.rect = vsa_types::Rect::new(390, 30, 20, 20);
            t.elements.push(icon);
        },
        |t| t.truncated = true,
    ];
    for edit in covered {
        let mut h = Harness::new(
            Mode::Drive,
            vec![Reply::text("click 400 40\npress #2\ndone \"x\"\n")],
        )
        .decide("step_done", &[Some(0.9)]);
        h.elements = true;
        *lock(&h.element_src.edit) = Some(edit);
        h.brain().run("t").await;
        let assessed = lock(&h.gate.assessed).clone();
        let of = |line: &str| {
            let a = assessed.iter().rfind(|a| a.line.starts_with(line));
            a.expect("assessed").context.clone()
        };
        let click = of("click");
        assert!(click.contains("\"Query\" (under the point)\n"), "{click}");
        let press = of("press #2");
        assert!(
            press.contains("(as listed before the last action)"),
            "{press}"
        );
    }
}
