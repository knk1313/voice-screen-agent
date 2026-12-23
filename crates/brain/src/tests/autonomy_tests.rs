//! `Autonomy::Auto`: 行はパースした瞬間にディスパッチし、あとのフレームでの
//! 判定し直しはせず、早期の `step_done` も再計画の監視もない。
//! `done` は 1 度だけ検証する。`Autonomy::Ask`（既定）は、すべての検査を行う。

use tokio::time::{Instant, sleep};
use vsa_types::{Autonomy, Mode};

use super::fakes::{Harness, Reply, lock, ms};
use crate::{BrainConfig, RunStatus};

fn assessed_on(h: &Harness, line: &str) -> Vec<Option<u64>> {
    lock(&h.gate.assessed)
        .iter()
        .filter(|a| a.line == line)
        .map(|a| a.frame_seq)
        .collect()
}

/// 行が 100 ms 間隔で届く、live の drive の返信。ストリームは
/// 1500 ms で終わる。
fn streamed() -> Reply {
    Reply::chunks(&[
        (0, "click 1 1\n"),
        (100, "click 2 2\n"),
        (100, "press return\n"),
        (100, "done \"ok\"\n"),
        (1200, "\n"),
    ])
}

#[test]
fn ask_is_the_library_default() {
    let c = BrainConfig::default();
    assert_eq!(c.autonomy, Autonomy::Ask);
    assert!(c.asks());
    let live = BrainConfig {
        live: true,
        ..c.clone()
    };
    assert!(live.replan_enabled());
    let auto = BrainConfig {
        autonomy: Autonomy::Auto,
        ..live
    };
    assert!(!auto.replan_enabled(), "no replan watch in auto");
}

#[tokio::test(start_paused = true)]
async fn auto_dispatches_every_line_as_it_parses_before_the_stream_ends() {
    let mut h = Harness::new(Mode::Drive, vec![streamed()]).decide("step_done", &[Some(0.9)]);
    h.cfg.autonomy = Autonomy::Auto;
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let ex = h.executed();
    let lines: Vec<&str> = ex.iter().map(|e| e.line.as_str()).collect();
    assert_eq!(lines, ["click 1 1 left", "click 2 2 left", "press return"]);
    // 各行は、改行が届いて、前の操作のあとの画面が届いたときに実行される。
    assert_eq!(ex[0].start - t0, ms(0));
    assert_eq!(ex[1].start - t0, ms(100));
    assert_eq!(ex[2].start - t0, ms(200));
    let stream_end = h
        .call(0)
        .first()
        .and_then(|c| c.chunks.lock().ok().and_then(|c| c.last().map(|x| x.0)))
        .expect("chunks");
    assert!(ex.iter().all(|e| e.start < stream_end));
    // 操作のあとのクリックとキーは、その操作のあとの画面で判定し直す
    // (返信の前の画面では、1つ目のクリックが開いたダイアログの中身がわからない)。
    assert_eq!(assessed_on(&h, "click 2 2 left"), [Some(2)]);
    assert_eq!(assessed_on(&h, "press return"), [Some(1), Some(3)]);
    // `done` は 1 度だけ検証する。ほかに decider に尋ねるものはない。
    assert_eq!(h.decider.calls_for("step_done").len(), 1);
    assert_eq!(lock(&h.decider.calls).len(), 1, "only the done check");
}

#[tokio::test(start_paused = true)]
async fn ask_judges_the_same_reply_again_after_each_action() {
    let mut h = Harness::new(Mode::Drive, vec![streamed()]).decide("step_done", &[Some(0.9)]);
    h.cfg.autonomy = Autonomy::Ask;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    // シンクは、操作のたびに変化したフレームを入れる。2 回目の click と
    // キーの press は、それ以前のあとのフレームで判定される。
    assert_eq!(assessed_on(&h, "click 2 2 left"), [Some(2)]);
    assert_eq!(assessed_on(&h, "press return"), [Some(3)]);
}

#[tokio::test(start_paused = true)]
async fn auto_has_no_early_done_and_no_replan_watch() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::chunks(&[(0, "click 1 1\n"), (800, "wait 5\n")]),
            Reply::text("click 3 3\n"),
            Reply::text("done \"x\"\n"),
        ],
    )
    .decide("step_done", &[Some(0.95)])
    .decide("needs_replan", &[Some(0.95)]);
    h.cfg.autonomy = Autonomy::Auto;
    let mut brain = h.brain();
    let feed = h.feed.clone();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        // 最初の返信がストリームされている間に、想定外の画面変化が起きる。
        sleep(ms(300)).await;
        feed.push(true, None);
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 3, "no early step_done cut the run short");
    assert_eq!(h.lines(), ["click 1 1 left", "wait 5", "click 3 3 left"]);
    assert!(h.decider.calls_for("needs_replan").is_empty());
    assert_eq!(h.decider.calls_for("step_done").len(), 1);
    assert!(h.log.of("early_done_check").is_empty());
}

/// `Auto` で、操作のあとに `done` を書くまで。プランナーは 800 ms、判定は 700 ms かかる。
/// 使った時間、判定を呼んだ回数、結果。
async fn click_then_done(answers: &[Option<f64>]) -> (std::time::Duration, usize, RunStatus) {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 1 1\n").after(800),
            Reply::text("done \"x\"\n").after(800),
        ],
    )
    .decide("step_done", answers);
    h.cfg.autonomy = Autonomy::Auto;
    h.cfg.max_turns = 2;
    *lock(&h.decider.delay) = ms(700);
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    (
        t0.elapsed(),
        h.decider.calls_for("step_done").len(),
        r.status,
    )
}

/// 完了の確認は、`done` を書くターンと並行して進む。答えが確かでなければ、尋ね直す。
#[tokio::test(start_paused = true)]
async fn auto_asks_whether_it_is_done_while_the_planner_writes() {
    let (spent, asked, status) = click_then_done(&[Some(0.95)]).await;
    assert_eq!((asked, status), (1, RunStatus::Done));
    assert!(spent < ms(1700), "no wait after done: {spent:?}");
    let (spent, asked, status) = click_then_done(&[Some(0.7), Some(0.9)]).await;
    assert_eq!((asked, status), (2, RunStatus::Done));
    assert!(spent >= ms(2300), "asked again with the claim: {spent:?}");
    // `done` と同じ返信で操作したら、その前の画面についての答えは使わない。
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("click 1 1\n"),
            Reply::text("click 2 2\ndone \"sent\"\n").after(800),
        ],
    )
    .decide("step_done", &[Some(0.95), Some(0.1)]);
    h.cfg.autonomy = Autonomy::Auto;
    h.cfg.max_turns = 2;
    h.sink_cfg.react = None;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Unverified, "{r:?}");
    assert!(h.decider.calls_for("step_done")[1].text.contains("sent"));

    let (_, asked, status) = click_then_done(&[Some(0.7), Some(0.2)]).await;
    assert_eq!((asked, status), (2, RunStatus::Unverified));
}

#[tokio::test(start_paused = true)]
async fn ask_still_overlaps_an_early_step_done() {
    let h = Harness::new(
        Mode::Drive,
        vec![Reply::text("click 1 1\n"), Reply::text("click 3 3\n")],
    )
    .decide("step_done", &[Some(0.95)]);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 1);
    assert_eq!(h.lines(), ["click 1 1 left"]);
}

// ------------------------------------------------------------ auto の一時停止

/// gate が `press cmd+delete` をルールによる一時停止として扱う、live の Auto の実行。
fn pausing(replies: Vec<Reply>) -> Harness {
    let mut h = Harness::new(Mode::Drive, replies);
    h.cfg.autonomy = Autonomy::Auto;
    h.cfg.verify_done = false;
    h.gate.rule(
        "press cmd+delete",
        vsa_types::Assessment {
            pause: true,
            ..vsa_types::Assessment::allow()
        },
    );
    h
}

fn pauses(h: &Harness) -> Vec<(String, f64)> {
    lock(&h.presenter.shown)
        .iter()
        .filter_map(|s| match s {
            super::fakes::Shown::Pausing(line, _, secs) => Some((line.clone(), *secs)),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn auto_pauses_before_a_rule_command_then_runs_it() {
    let h = pausing(vec![Reply::text(
        "click 1 1\npress cmd+delete\ndone \"x\"\n",
    )]);
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let ex = h.executed();
    assert_eq!(ex.len(), 2);
    assert_eq!(ex[0].start - t0, ms(0), "ordinary commands are not delayed");
    assert_eq!(ex[1].line, "press cmd+delete");
    assert_eq!(ex[1].start - t0, ms(3000));
    assert_eq!(pauses(&h), [("press cmd+delete".to_owned(), 3.0)]);
    assert_eq!(h.log.of("auto_pause").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_the_auto_pause_skips_the_command() {
    let h = pausing(vec![Reply::text("press cmd+delete\ndone \"x\"\n")]);
    let mut brain = h.brain();
    let stop = h.stop.clone();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(1000)).await;
        stop.trigger("Esc pressed");
    });
    assert_eq!(r.status, RunStatus::Stopped, "{r:?}");
    assert!(h.executed().is_empty(), "{:?}", h.lines());
    assert_eq!(pauses(&h).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_takeover_during_the_auto_pause_skips_the_command() {
    let h = pausing(vec![
        Reply::text("press cmd+delete\n"),
        Reply::text("done \"x\"\n"),
    ]);
    let mut brain = h.brain();
    let interrupt = h.interrupt.clone();
    let (r, ()) = tokio::join!(brain.run("t"), async move {
        sleep(ms(1000)).await;
        interrupt.set();
    });
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert!(h.executed().is_empty(), "{:?}", h.lines());
}

#[tokio::test(start_paused = true)]
async fn auto_pause_zero_runs_the_command_at_once() {
    let mut h = pausing(vec![Reply::text("press cmd+delete\ndone \"x\"\n")]);
    h.cfg.auto_pause = std::time::Duration::ZERO;
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let ex = h.executed();
    assert_eq!(ex.len(), 1);
    assert_eq!(ex[0].start - t0, ms(0));
    assert!(pauses(&h).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_gate_gets_the_focused_field_read_just_before_each_command() {
    let mut h = pausing(vec![Reply::text("type \"rust\\n\"\ndone \"x\"\n")]);
    h.gate.rule(
        "type",
        vsa_types::Assessment {
            pause: true,
            ..vsa_types::Assessment::allow()
        },
    );
    h.focus = Some(vsa_types::FocusedField {
        role: "AXTextField".to_owned(),
        subrole: Some("AXSearchField".to_owned()),
        ..vsa_types::FocusedField::default()
    });
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let seen = lock(&h.gate.focuses).clone();
    assert_eq!(
        h.gate.finalized.lock().expect("lock")[0],
        "type \"rust\\n\""
    );
    assert_eq!(
        seen[0].as_ref().and_then(|f| f.subrole.as_deref()),
        Some("AXSearchField")
    );
}

#[tokio::test(start_paused = true)]
async fn without_a_focus_reader_the_gate_gets_no_focus_even_if_the_table_names_one() {
    let mut h = pausing(vec![Reply::text("type \"rust\\n\"\ndone \"x\"\n")]);
    h.elements = true;
    *lock(&h.element_src.focused) = Some(2);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert!(lock(&h.gate.focuses).iter().all(Option::is_none));
}

#[tokio::test(start_paused = true)]
async fn the_focus_reader_is_not_called_for_commands_that_do_not_pause() {
    let mut h = pausing(vec![Reply::text(
        "type \"rust\"\npress enter\ndone \"x\"\n",
    )]);
    h.focus = Some(vsa_types::FocusedField {
        role: "AXTextField".to_owned(),
        ..vsa_types::FocusedField::default()
    });
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.focus_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn the_focus_reader_is_called_once_for_a_typed_command_that_would_pause() {
    let mut h = pausing(vec![Reply::text("type \"rust\\n\"\ndone \"x\"\n")]);
    h.gate.rule(
        "type",
        vsa_types::Assessment {
            pause: true,
            ..vsa_types::Assessment::allow()
        },
    );
    h.focus = Some(vsa_types::FocusedField {
        role: "AXTextField".to_owned(),
        ..vsa_types::FocusedField::default()
    });
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.focus_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

fn search_field() -> vsa_types::FocusedField {
    vsa_types::FocusedField {
        role: "AXTextField".to_owned(),
        subrole: Some("AXSearchField".to_owned()),
        frame: Some(vsa_types::FieldFrame {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 100.0,
        }),
        ..vsa_types::FocusedField::default()
    }
}

fn type_pauses(h: &Harness) {
    h.gate.rule(
        "type",
        vsa_types::Assessment {
            pause: true,
            ..vsa_types::Assessment::allow()
        },
    );
}

fn seen_focus(h: &Harness) -> Vec<bool> {
    let lines = lock(&h.gate.finalized).clone();
    lock(&h.gate.focuses)
        .iter()
        .zip(lines)
        .filter(|(_, line)| line.starts_with("type"))
        .map(|(f, _)| f.is_some())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn type_into_an_element_never_gets_the_earlier_focus() {
    let mut h = pausing(vec![Reply::text("type #1 \"rust\\n\"\ndone \"x\"\n")]);
    h.elements = true;
    type_pauses(&h);
    h.focus = Some(search_field());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.focus_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(seen_focus(&h), [false]);
}

#[tokio::test(start_paused = true)]
async fn a_focus_read_after_a_click_sees_the_clicked_field() {
    let mut h = pausing(vec![Reply::text(
        "click 10 10\ntype \"rust\\n\"\ndone \"x\"\n",
    )]);
    type_pauses(&h);
    h.focus = Some(search_field());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(seen_focus(&h), [true]);
}

#[tokio::test(start_paused = true)]
async fn after_a_click_the_focus_is_known_once_the_field_under_it_has_it() {
    let mut h = pausing(vec![Reply::text(
        "click 10 10\ntype \"rust\\n\"\ndone \"x\"\n",
    )]);
    h.sink_cfg.react = None;
    type_pauses(&h);
    let mut f = search_field();
    let t0 = Instant::now();
    h.focus = Some(f.clone());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(seen_focus(&h), [true]);
    let ex = h.executed();
    assert!(ex[1].start - t0 < ms(3200), "{:?}", ex[1].start - t0);

    let mut h = pausing(vec![Reply::text(
        "click 10 10\ntype \"rust\\n\"\ndone \"x\"\n",
    )]);
    h.sink_cfg.react = None;
    type_pauses(&h);
    f.frame = f.frame.map(|r| vsa_types::FieldFrame { x: 500.0, ..r });
    h.focus = Some(f);
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(seen_focus(&h), [false]);
    let ex = h.executed();
    assert!(ex[1].start - t0 >= ms(3500), "{:?}", ex[1].start - t0);
}

#[tokio::test(start_paused = true)]
async fn a_field_that_does_not_contain_the_last_click_is_unknown_focus() {
    let mut h = pausing(vec![Reply::text(
        "click 400 300\ntype \"rust\\n\"\ndone \"x\"\n",
    )]);
    type_pauses(&h);
    h.focus = Some(search_field());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(seen_focus(&h), [false]);
}

#[tokio::test(start_paused = true)]
async fn a_focus_without_a_frame_after_a_click_is_unknown_focus() {
    let mut h = pausing(vec![Reply::text(
        "click 10 10\ntype \"rust\\n\"\ndone \"x\"\n",
    )]);
    type_pauses(&h);
    let mut f = search_field();
    f.frame = None;
    h.focus = Some(f);
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(seen_focus(&h), [false]);
}

#[tokio::test(start_paused = true)]
async fn a_key_shortcut_that_moves_focus_needs_a_changed_frame_before_the_read() {
    for (line, expect) in [
        ("press cmd+l", false),
        ("press tab", false),
        ("press right", true),
    ] {
        let mut h = pausing(vec![Reply::text(&format!(
            "{line}\ntype \"rust\\n\"\ndone \"x\"\n"
        ))]);
        h.sink_cfg.react = None;
        type_pauses(&h);
        h.focus = Some(search_field());
        let r = h.brain().run("t").await;
        assert_eq!(r.status, RunStatus::Done, "{line}: {r:?}");
        assert_eq!(seen_focus(&h), [expect], "{line}");
    }
}

#[tokio::test]
async fn a_focus_read_that_blocks_past_the_timeout_is_unknown_focus() {
    let mut h = pausing(vec![Reply::text("type \"rust\\n\"\ndone \"x\"\n")]);
    h.cfg.auto_pause = std::time::Duration::ZERO;
    type_pauses(&h);
    h.focus = Some(search_field());
    h.focus_block = std::time::Duration::from_millis(1500);
    let t0 = std::time::Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(seen_focus(&h), [false]);
    assert!(t0.elapsed() < std::time::Duration::from_millis(1200));
}

#[tokio::test(start_paused = true)]
async fn the_menu_bar_does_not_show_confirm_for_a_line_that_auto_does_not_ask_about() {
    let h = pausing(vec![Reply::text("type \"rust\\n\"\ndone \"x\"\n")]);
    h.gate
        .rule("type", vsa_types::Assessment::confirm("multiline"));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert!(
        !h.presenter
            .states()
            .contains(&vsa_types::AgentState::Paused)
    );
}

/// 判定モデルの答えに800ミリ秒かかる、近道つきの実行。
fn fast(replies: Vec<Reply>) -> Harness {
    let mut h = pausing(replies);
    h.gate.fast.store(true, std::sync::atomic::Ordering::SeqCst);
    *lock(&h.gate.delay) = ms(800);
    h.focus = Some(search_field());
    h
}

#[tokio::test(start_paused = true)]
async fn the_fast_path_types_without_waiting_for_the_risk_model_and_still_finalizes() {
    let h = fast(vec![Reply::text("type \"rust\"\ndone \"x\"\n")]);
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let ex = h.executed();
    assert_eq!(ex.len(), 1);
    assert!(ex[0].start - t0 < ms(300), "{:?}", ex[0].start - t0);
    assert_eq!(lock(&h.gate.finalized)[0], "type \"rust\"");
    assert_eq!(r.timings[0].risk_backend.as_deref(), Some("fast path"));
    assert_eq!(r.timings[0].risk, None);
}

#[tokio::test(start_paused = true)]
async fn an_unknown_focus_waits_for_the_risk_model() {
    let mut h = fast(vec![Reply::text("type \"rust\"\ndone \"x\"\n")]);
    h.focus = None;
    let t0 = Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert!(h.executed()[0].start - t0 >= ms(800));
    assert_ne!(r.timings[0].risk_backend.as_deref(), Some("fast path"));
}

/// 実時間で測る。焦点を読めないままでも、判定モデルの答えが届いたらすぐ進む。
#[tokio::test]
async fn a_focus_read_that_blocks_does_not_delay_the_risk_model() {
    let mut h = fast(vec![Reply::text("type \"rust\"\ndone \"x\"\n")]);
    h.focus_block = ms(1500);
    let t0 = std::time::Instant::now();
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_ne!(r.timings[0].risk_backend.as_deref(), Some("fast path"));
    let spent = t0.elapsed();
    assert!(spent >= ms(800) && spent < ms(1300), "{spent:?}");
}

#[tokio::test(start_paused = true)]
async fn a_refusal_at_finalize_still_stops_a_fast_command() {
    let h = fast(vec![
        Reply::text("type \"rust\"\n"),
        Reply::text("done \"x\"\n"),
    ]);
    let stop = h.stop.clone();
    *lock(&h.gate.on_finalize) = Some(Box::new(move || stop.trigger("test")));
    let _ = h.brain().run("t").await;
    assert!(h.executed().is_empty(), "stopped before the input was sent");
}

/// 考えさせないのは、設定が入っていて、直前の入力がうまくいっただけのターンに限る。
#[tokio::test(start_paused = true)]
async fn quick_turns_skip_thinking_only_after_a_clean_type() {
    for on in [false, true] {
        let mut h = pausing(vec![
            Reply::text("type \"one\"\n"),
            Reply::text("type \"two\"\nclick 99999 5\n"),
            Reply::text("done \"x\"\n"),
        ]);
        h.cfg.quick_turns = on;
        let r = h.brain().run("t").await;
        assert_eq!(r.status, RunStatus::Done, "{r:?}");
        let sent: Vec<bool> = h.call(0).iter().map(|c| c.request.no_thinking).collect();
        assert_eq!(sent, [false, on, false], "quick_turns = {on}");
    }
}

/// 判定がすでに「危険」と答えていれば、近道は使わない。
#[tokio::test(start_paused = true)]
async fn a_finished_risk_answer_is_never_replaced_by_the_fast_path() {
    let h = fast(vec![
        Reply::text("wait 2000\ntype \"rust\"\n"),
        Reply::text("done \"x\"\n"),
    ]);
    h.gate.rule("type", vsa_types::Assessment::deny("risky"));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert!(
        !h.lines().iter().any(|l| l.starts_with("type")),
        "{:?}",
        h.lines()
    );
}

/// 時間がたっても、クリックした点を含まない欄は、その欄とみなさない。
#[tokio::test(start_paused = true)]
async fn the_fast_path_keeps_the_click_check_after_the_settle_time() {
    for (at, fast_expected) in [("10 10", true), ("700 500", false)] {
        let h = fast(vec![
            Reply::text(&format!("click {at}\n")),
            Reply::text("wait 3000\n"),
            Reply::text("type \"rust\"\ndone \"x\"\n"),
        ]);
        let r = h.brain().run("t").await;
        assert_eq!(r.status, RunStatus::Done, "{r:?}");
        let t = r
            .timings
            .iter()
            .find(|t| t.command.starts_with("type"))
            .expect("typed");
        let got = t.risk_backend.as_deref() == Some("fast path");
        assert_eq!(got, fast_expected, "click {at}");
    }
}

/// 入力のあとに画面を進めたら、次のターンは考えさせる。
#[tokio::test(start_paused = true)]
async fn quick_turns_think_after_a_key_that_follows_the_text() {
    let mut h = pausing(vec![
        Reply::text("type \"one\"\npress return\n"),
        Reply::text("done \"x\"\n"),
    ]);
    h.cfg.quick_turns = true;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert!(h.call(0).iter().all(|c| !c.request.no_thinking));
}

/// 拒否された行があれば、その前の入力がうまくいっていても、次のターンは考えさせる。
#[tokio::test(start_paused = true)]
async fn quick_turns_think_after_a_denied_command() {
    for reply in ["type \"one\"\nclick 10 10\n", "click 10 10\ntype \"one\"\n"] {
        let mut h = pausing(vec![Reply::text(reply), Reply::text("done \"x\"\n")]);
        h.cfg.quick_turns = true;
        h.gate.rule("click", vsa_types::Assessment::deny("no"));
        let r = h.brain().run("t").await;
        assert_eq!(r.status, RunStatus::Done, "{r:?}");
        assert!(h.call(0).iter().all(|c| !c.request.no_thinking));
    }
}

/// 表の #2（`Query`）と同じ名前と位置の、焦点のある欄。
fn query_field() -> vsa_types::FocusedField {
    vsa_types::FocusedField {
        role: "AXTextField".to_owned(),
        label: Some("Query".to_owned()),
        named: true,
        frame: Some(vsa_types::FieldFrame {
            x: 300.0,
            y: 25.0,
            w: 200.0,
            h: 30.0,
        }),
        ..vsa_types::FocusedField::default()
    }
}

/// `type #N` は、#N に焦点がなければ先に移し、焦点があると確かめられたら、判定を待たずに打つ。
#[tokio::test(start_paused = true)]
async fn a_numbered_type_is_fast_once_the_element_has_the_focus() {
    let other_name = vsa_types::FocusedField {
        label: Some("Title".to_owned()),
        ..query_field()
    };
    let elsewhere = search_field();
    for (what, in_table, live, value, fast_expected) in [
        ("focused", Some(2), query_field(), None, true),
        ("not focused yet", None, query_field(), None, true),
        (
            "has text, not focused yet",
            None,
            query_field(),
            Some("rust"),
            false,
        ),
        (
            "the focus went elsewhere",
            None,
            search_field(),
            None,
            false,
        ),
        (
            "another element is focused",
            Some(1),
            query_field(),
            None,
            true,
        ),
        ("another name", Some(2), other_name, None, false),
        ("another place", Some(2), elsewhere, None, false),
        ("has text", Some(2), query_field(), Some("rust"), false),
    ] {
        let mut h = fast(vec![Reply::text("type #2 \"rust\"\ndone \"x\"\n")]);
        h.elements = true;
        *lock(&h.element_src.focused) = in_table;
        *lock(&h.element_src.query) = Some(value.unwrap_or_default().to_owned());
        h.focus = Some(live);
        let r = h.brain().run("t").await;
        assert_eq!(r.status, RunStatus::Done, "{what}: {r:?}");
        let got = r.timings[0].risk_backend.as_deref() == Some("fast path");
        assert_eq!(got, fast_expected, "{what}");
        let sent: Vec<_> = h.executed().iter().map(|e| e.command.clone()).collect();
        let moved = matches!(sent[0], vsa_types::Command::FocusElement { id: 2 });
        let wanted = in_table != Some(2) && value.is_none();
        assert_eq!(moved, wanted, "{what}: {sent:?}");
        let in_place = matches!(sent.last(), Some(vsa_types::Command::Type { .. }));
        assert_eq!(in_place, fast_expected, "{what}: {sent:?}");
    }
}

/// 繰り返しとして飛ばされた行があれば、その前の入力がうまくいっていても考えさせる。
#[tokio::test(start_paused = true)]
async fn quick_turns_think_after_a_skipped_repeat() {
    let mut h = pausing(vec![
        Reply::text("click 10 10\n"),
        Reply::text("click 10 10\n"),
        Reply::text("type \"one\"\nclick 10 10\n"),
        Reply::text("done \"x\"\n"),
    ]);
    h.cfg.quick_turns = true;
    h.sink_cfg.react = None;
    // 画面が変わるのは `type` のあとだけにする
    let (feed, clock, gate) = (
        std::sync::Arc::clone(&h.feed),
        h.clock,
        std::sync::Arc::downgrade(&h.gate),
    );
    *lock(&h.gate.on_finalize) = Some(Box::new(move || {
        let typed = gate.upgrade().is_some_and(|g| {
            lock(&g.finalized)
                .last()
                .is_some_and(|l| l.starts_with("type"))
        });
        if typed {
            let feed = std::sync::Arc::clone(&feed);
            tokio::spawn(async move {
                tokio::time::sleep(ms(50)).await;
                feed.push_at(clock.now(), true, None);
            });
        }
    }));
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let last = h.provider.user(3);
    assert!(last.contains("screen changed; verify text."), "{last}");
    let skipped = !h.log.of("skipped").is_empty();
    assert!(skipped, "the repeat guard ran");
    assert!(h.call(0).iter().all(|c| !c.request.no_thinking));
}

/// 250ミリ秒ごとに、操作中のウィンドウの外だけを動かし続ける。
fn motion_elsewhere(h: &Harness) -> tokio::task::JoinHandle<()> {
    let (feed, clock) = (std::sync::Arc::clone(&h.feed), h.clock);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(ms(250)).await;
            feed.push_elsewhere(clock.now());
        }
    })
}

#[tokio::test(start_paused = true)]
async fn a_wait_ends_early_while_only_something_else_moves() {
    let h = pausing(vec![
        Reply::text("type \"a\"\nwait 5000\n"),
        Reply::text("done \"x\"\n"),
    ]);
    let motion = motion_elsewhere(&h);
    let r = h.brain().run("t").await;
    motion.abort();
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let waited = h
        .log
        .of("command")
        .iter()
        .find_map(|c| c["wait_actual_ms"].as_u64())
        .expect("a wait");
    assert!((600..1500).contains(&waited), "{waited}");
}

/// 外だけが動いていて中が変わらない `wait` は早く終わるが、読み込みの途中かもしれないので、
/// 続きの操作は実行しない。動きのない画面と同じ扱いにする。
#[tokio::test(start_paused = true)]
async fn after_a_wait_with_motion_only_elsewhere_the_rest_is_not_run() {
    let mut h = pausing(vec![
        Reply::text("wait 5000\nclick 5 5\n"),
        Reply::text("done \"x\"\n"),
    ]);
    h.sink_cfg.react = None;
    let motion = motion_elsewhere(&h);
    let r = h.brain().run("t").await;
    motion.abort();
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert!(
        !h.lines().iter().any(|l| l.starts_with("click")),
        "{:?}",
        h.lines()
    );
    assert!(
        h.provider
            .user(1)
            .contains("returned with no screen change")
    );
}

/// 一時停止の間に届き先が認証の画面に変わったら、送らない。
#[tokio::test(start_paused = true)]
async fn the_receiver_is_checked_again_after_the_pause() {
    for opens in [false, true] {
        let mut h = pausing(vec![
            Reply::text("press cmd+delete\n"),
            Reply::text("done \"x\"\n"),
        ]);
        *lock(&h.gate.never_into) = Some("Prompt".to_owned());
        let app = |name: &str| vsa_types::AppRef {
            pid: 1,
            name: name.to_owned(),
            bundle_id: None,
        };
        h.receiver = Some(app("Editor"));
        h.receiver_later = opens.then(|| (ms(1000), app("Prompt")));
        let r = h.brain().run("t").await;
        assert_eq!(r.status, RunStatus::Done, "{r:?}");
        assert_eq!(h.executed().is_empty(), opens, "opens = {opens}");
    }
}

/// 「ポストする」のクリックに承認が要る実行。`step_done` は `p` と答える。
fn posting(replies: Vec<Reply>, p: &[Option<f64>]) -> Harness {
    let mut h = pausing(replies);
    h.cfg.verify_done = true;
    h.with_decider = true;
    h.decider.answer("step_done", p);
    // 質問のあとも、画面が変わっていないことを確かめられる
    h.feed
        .verify_now
        .store(true, std::sync::atomic::Ordering::SeqCst);
    h.gate.rule(
        "click 700 500",
        vsa_types::Assessment {
            irreversible: true,
            ..vsa_types::Assessment::confirm("risk 1.00 >= 0.6")
        },
    );
    h
}

/// 承認された投稿のあと、結果を画面で確かめられなくても、やり直させずに終える。
#[tokio::test(start_paused = true)]
async fn an_approved_action_that_cannot_be_confirmed_ends_the_run_without_a_retry() {
    let h = posting(
        vec![
            Reply::text("click 700 500\n"),
            Reply::text("done \"posted\"\n"),
            Reply::text("type \"hello\"\nclick 700 500\n"),
        ],
        &[Some(0.05)],
    );
    let r = h.brain().run("post hello").await;
    assert_eq!(r.status, RunStatus::Unverified, "{r:?}");
    assert_eq!(h.lines(), ["click 700 500 left"], "posted once");
    assert!(h.provider.user(1).contains("already run: click 700 500"));
    assert!(r.error.is_some_and(|e| e.contains("not repeated")));
}

/// 承認のあとも別の作業が続いていたら、繰り返さないよう伝えて続ける。次の確認には、
/// 承認済みの操作があることを出す。
#[tokio::test(start_paused = true)]
async fn work_after_an_approved_action_continues_with_a_warning() {
    let h = posting(
        vec![
            Reply::text("click 700 500\n"),
            Reply::text("type \"second\"\ndone \"all sent\"\n"),
            Reply::text("click 700 500\n"),
            Reply::text("done \"all sent\"\n"),
        ],
        &[Some(0.05), Some(0.9)],
    );
    let r = h.brain().run("send both").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let after = h.provider.user(2);
    assert!(after.contains("Not done yet") && after.contains("already run: click 700 500"));
    let reasons = lock(&h.gate.finalized_reasons).clone();
    let asked: Vec<&String> = reasons.iter().filter(|r| r.contains("risk")).collect();
    assert_eq!(asked.len(), 2);
    assert!(!asked[0].contains("実行済み"));
    assert!(asked[1].starts_with("この指示で実行済み：click 700 500"));
}

/// 承認が要っても、やり直せる操作(確認ありのモードの、検索欄の Return など)なら、これまで
/// どおり続ける。
#[tokio::test(start_paused = true)]
async fn an_approved_reversible_action_does_not_end_the_run() {
    let h = posting(
        vec![
            Reply::text("click 600 400\n"),
            Reply::text("done \"x\"\n"),
            Reply::text("click 10 10\ndone \"x\"\n"),
        ],
        &[Some(0.05), Some(0.9)],
    );
    h.gate.rule(
        "click 600 400",
        vsa_types::Assessment::confirm("presses Return"),
    );
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
}

/// 承認のあと、結果を探してスクロールしただけなら、守りは外れない。
#[tokio::test(start_paused = true)]
async fn looking_for_the_result_keeps_the_guard() {
    let h = posting(
        vec![
            Reply::text("click 700 500\n"),
            Reply::text("scroll 400 300 0 300\nclick 10 10\n"),
            Reply::text("done \"posted\"\n"),
        ],
        &[Some(0.05)],
    );
    let r = h.brain().run("post hello").await;
    assert_eq!(r.status, RunStatus::Unverified, "{r:?}");
    assert_eq!(r.turns, 3);
    assert!(h.provider.user(2).contains("already run: click 700 500"));
}

/// 結果の画面を見ずに書いた `done` では終えない。押した先が確認のダイアログや入力欄なら、
/// 続きが要る。
#[tokio::test(start_paused = true)]
async fn a_done_written_before_seeing_the_result_gets_another_look() {
    let h = posting(
        vec![
            Reply::text("click 700 500\ndone \"deleted\"\n"),
            Reply::text("click 10 10\n"),
            Reply::text("done \"deleted\"\n"),
        ],
        &[Some(0.05), Some(0.9)],
    );
    let r = h.brain().run("delete it").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let next = h.provider.user(1);
    assert!(next.contains("already ran. Look at the screen") && !next.contains("Not done yet"));
}

/// 承認して打った文(パスワードのことがある)は、次の確認の窓にもモデルへの注意にも出さない。
#[tokio::test(start_paused = true)]
async fn approved_text_is_not_shown_again() {
    let h = posting(
        vec![
            Reply::text("type \"hunter2\"\n"),
            Reply::text("click 700 500\n"),
            Reply::text("done \"signed in\"\n"),
        ],
        &[Some(0.9)],
    );
    h.gate.rule(
        "type",
        vsa_types::Assessment {
            irreversible: true,
            ..vsa_types::Assessment::confirm("risk 1.00 >= 0.6")
        },
    );
    let r = h.brain().run("sign in").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let reasons = lock(&h.gate.finalized_reasons).join("\n");
    assert!(reasons.contains("type (text hidden)") && !reasons.contains("hunter2"));
    let told = h.provider.user(1);
    let line = told
        .lines()
        .find(|l| l.starts_with("Approved by the user"))
        .expect("the approved line");
    assert!(!line.contains("hunter2"), "{line}");
}

/// やり直せる操作の承認は、「繰り返すな」の対象にしない(テストのコマンドを打ち直すなど)。
#[tokio::test(start_paused = true)]
async fn an_approved_reversible_action_may_be_repeated() {
    let h = posting(
        vec![Reply::text("click 600 400\n"), Reply::text("done \"x\"\n")],
        &[Some(0.9)],
    );
    h.gate.rule(
        "click 600 400",
        vsa_types::Assessment::confirm("this runs as shell"),
    );
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert!(!h.provider.user(1).contains("Approved by the user"));
}
