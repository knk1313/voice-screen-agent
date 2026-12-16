//! 1つの返信での続けて実行（`chain`）と、`wait` が画面の落ち着きで早く返ること。

use std::time::Duration;

use tokio::time::Instant;
use vsa_types::{AppRef, Mode};

use super::fakes::{Harness, Reply, lock, ms};
use crate::RunStatus;

fn command_record(h: &Harness, line: &str) -> serde_json::Value {
    h.log
        .of("command")
        .into_iter()
        .find(|c| c["line"] == line)
        .unwrap_or_else(|| panic!("no command record for {line}"))
}

fn chrome() -> AppRef {
    AppRef {
        pid: 7,
        name: "Google Chrome".to_owned(),
        bundle_id: Some("com.google.Chrome".to_owned()),
    }
}

#[tokio::test(start_paused = true)]
async fn open_app_then_open_url_then_keys_run_in_one_reply_but_return_waits_for_a_look() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text(
                "open \"Google Chrome\"\nopen \"https://example.com\"\npress cmd+l\ntype \"cats\"\npress return\ndone \"x\"\n",
            ),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.frontmost = Some("Google Chrome".to_owned());
    h.receiver = Some(chrome());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 2);
    assert_eq!(
        h.lines(),
        [
            "open \"Google Chrome\"",
            "open \"https://example.com\"",
            "press cmd+l",
            "type \"cats\"",
        ]
    );
    let next = h.provider.user(1);
    assert!(next.contains("Return"), "{next}");
}

#[tokio::test(start_paused = true)]
async fn typed_text_runs_after_open_url_but_its_newline_is_left_for_the_next_turn() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"https://example.com\"\ntype \"q\\n\"\ndone \"x\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.frontmost = Some("Google Chrome".to_owned());
    h.receiver = Some(chrome());
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.lines(), ["open \"https://example.com\"", "type \"q\""]);
    let next = h.provider.user(1);
    assert!(next.contains("Return"), "{next}");
}

#[tokio::test(start_paused = true)]
async fn a_lone_newline_type_after_open_is_not_run() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"Notes\"\ntype \"\\n\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.frontmost = Some("Notes".to_owned());
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["open \"Notes\""]);
}

#[tokio::test(start_paused = true)]
async fn open_url_with_a_non_browser_in_front_does_not_run_keys() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"https://example.com\"\ntype \"q\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.frontmost = Some("Notes".to_owned());
    h.receiver = Some(AppRef {
        pid: 9,
        name: "Notes".to_owned(),
        bundle_id: Some("com.apple.Notes".to_owned()),
    });
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["open \"https://example.com\""]);
    assert!(h.provider.user(1).contains("not a browser"));
}

#[tokio::test(start_paused = true)]
async fn keys_after_open_are_not_run_when_the_frontmost_app_is_another_app() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"Notes\"\ntype \"hi\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.frontmost = Some("Mail".to_owned());
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["open \"Notes\""]);
    let next = h.provider.user(1);
    assert!(next.contains("not the frontmost app"), "{next}");
}

#[tokio::test(start_paused = true)]
async fn keys_after_a_slow_launch_that_never_changes_the_screen_are_not_run() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"Notes\"\ntype \"hi\"\npress cmd+l\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.sink_cfg.react = None;
    h.frontmost = Some("Mail".to_owned());
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["open \"Notes\""]);
    let next = h.provider.user(1);
    assert!(next.contains("screen did not change"), "{next}");
}

#[tokio::test(start_paused = true)]
async fn keys_after_open_need_the_opened_app_to_be_known_as_frontmost() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"Notes\"\npress cmd+n\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["open \"Notes\""]);
}

#[tokio::test(start_paused = true)]
async fn open_of_an_app_already_in_front_ends_the_settle_after_a_short_first_window() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("open \"Notes\"\ndone \"x\"\n")],
    );
    h.cfg.verify_done = false;
    h.sink_cfg.react = None;
    h.frontmost = Some("Notes".to_owned());
    h.brain().run("t").await;
    let settle = command_record(&h, "open \"Notes\"")["settle_ms"]
        .as_u64()
        .expect("settle_ms");
    assert!((350..=600).contains(&settle), "{settle}");
}

#[tokio::test(start_paused = true)]
async fn open_of_an_app_not_in_front_still_waits_the_full_two_seconds_for_a_first_change() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("open \"Notes\"\ndone \"x\"\n")],
    );
    h.cfg.verify_done = false;
    h.sink_cfg.react = None;
    h.frontmost = Some("Mail".to_owned());
    h.brain().run("t").await;
    let settle = command_record(&h, "open \"Notes\"")["settle_ms"]
        .as_u64()
        .expect("settle_ms");
    assert!((1900..=2000).contains(&settle), "{settle}");
}

#[tokio::test(start_paused = true)]
async fn a_coordinate_click_after_open_is_not_run_and_the_model_looks_again() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("open \"Notes\"\nclick 5 5\ntype \"a\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(h.lines(), ["open \"Notes\""]);
    let next = h.provider.user(1);
    assert!(
        next.contains("and the rest of that reply were not run"),
        "{next}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_command_stops_the_rest_of_the_reply() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("press cmd+l\ntype \"a\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.sink_cfg
        .errors
        .insert("press cmd+l".to_owned(), "boom".to_owned());
    h.brain().run("t").await;
    assert_eq!(h.lines(), ["press cmd+l"]);
    assert!(h.provider.user(1).contains("press cmd+l failed"));
}

#[tokio::test(start_paused = true)]
async fn wait_returns_early_when_frames_are_unchanged_and_logs_both_times() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("wait 5000\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    let started = Instant::now();
    h.brain().run("t").await;
    assert!(started.elapsed() < Duration::from_millis(1500));
    let rec = command_record(&h, "wait 5000");
    assert_eq!(rec["wait_requested_ms"], 5000);
    let actual = rec["wait_actual_ms"].as_u64().expect("actual");
    assert!((600..=700).contains(&actual), "{actual}");
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_saw_no_change_drops_the_rest_of_the_reply_and_says_so() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("wait 5000\nclick 5 5\ndone \"x\"\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    h.brain().run("t").await;
    assert!(
        !h.lines().iter().any(|l| l.starts_with("click")),
        "{:?}",
        h.lines()
    );
    let next = h.provider.user(1);
    assert!(next.contains("screen did not change"), "{next}");
}

#[tokio::test(start_paused = true)]
async fn a_slow_load_that_changes_only_after_one_second_is_not_mistaken_for_a_finished_wait() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![
            Reply::text("wait 5000\nclick 5 5\n"),
            Reply::text("done \"x\"\n"),
        ],
    );
    h.cfg.verify_done = false;
    let feed = h.feed.clone();
    let clock = h.clock;
    let pusher = tokio::spawn(async move {
        tokio::time::sleep(ms(1000)).await;
        feed.push_at(clock.now(), true, None);
    });
    h.brain().run("t").await;
    pusher.abort();
    assert!(
        !h.lines().iter().any(|l| l.starts_with("click")),
        "{:?}",
        h.lines()
    );
    assert!(h.provider.user(1).contains("screen did not change"));
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_saw_a_change_then_quiet_lets_the_rest_of_the_reply_run() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("wait 5000\npress cmd+l\ndone \"x\"\n")],
    );
    h.cfg.verify_done = false;
    let feed = h.feed.clone();
    let clock = h.clock;
    let pusher = tokio::spawn(async move {
        tokio::time::sleep(ms(400)).await;
        feed.push_at(clock.now(), true, None);
    });
    h.brain().run("t").await;
    pusher.abort();
    let rec = command_record(&h, "wait 5000");
    let actual = rec["wait_actual_ms"].as_u64().expect("actual");
    assert!((1000..=1100).contains(&actual), "{actual}");
    assert!(h.lines().contains(&"press cmd+l".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn wait_never_exceeds_n_while_the_screen_keeps_changing() {
    let mut h = Harness::new(Mode::Drive, vec![Reply::text("wait 1000\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    let feed = h.feed.clone();
    let clock = h.clock;
    let pusher = tokio::spawn(async move {
        loop {
            tokio::time::sleep(ms(100)).await;
            feed.push_at(clock.now(), true, None);
        }
    });
    h.brain().run("t").await;
    pusher.abort();
    let rec = command_record(&h, "wait 1000");
    let actual = rec["wait_actual_ms"].as_u64().expect("actual");
    assert!((900..=1000).contains(&actual), "{actual}");
}

#[tokio::test(start_paused = true)]
async fn open_settles_until_the_screen_is_stable_and_logs_it() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("open \"Notes\"\ndone \"x\"\n")],
    );
    h.cfg.verify_done = false;
    h.brain().run("t").await;
    let settle = command_record(&h, "open \"Notes\"")["settle_ms"]
        .as_u64()
        .expect("settle_ms");
    assert!((250..=2000).contains(&settle), "{settle}");
}

#[tokio::test(start_paused = true)]
async fn the_settle_after_open_is_bounded_while_the_screen_keeps_changing() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text("open \"Notes\"\ndone \"x\"\n")],
    );
    h.cfg.verify_done = false;
    let feed = h.feed.clone();
    let clock = h.clock;
    let pusher = tokio::spawn(async move {
        loop {
            tokio::time::sleep(ms(100)).await;
            feed.push_at(clock.now(), true, None);
        }
    });
    h.brain().run("t").await;
    pusher.abort();
    let settle = command_record(&h, "open \"Notes\"")["settle_ms"]
        .as_u64()
        .expect("settle_ms");
    assert!((1900..=2000).contains(&settle), "{settle}");
}

#[tokio::test(start_paused = true)]
async fn a_dry_run_never_waits() {
    let mut h = Harness::dry(vec![Reply::text("wait 5000\ndone \"x\"\n")]);
    h.cfg.verify_done = false;
    let started = Instant::now();
    h.brain().run("t").await;
    assert!(started.elapsed() < Duration::from_millis(500));
    let _ = lock(&h.log.events).len();
}
