//! 1つの返信での続けて実行（`chain`）と、`wait` が画面の落ち着きで早く返ること。

use std::time::Duration;

use tokio::time::Instant;
use vsa_types::Mode;

use super::fakes::{Harness, Reply, lock, ms};
use crate::RunStatus;

fn command_record(h: &Harness, line: &str) -> serde_json::Value {
    h.log
        .of("command")
        .into_iter()
        .find(|c| c["line"] == line)
        .unwrap_or_else(|| panic!("no command record for {line}"))
}

#[tokio::test(start_paused = true)]
async fn open_app_then_open_url_then_keys_run_in_one_reply() {
    let mut h = Harness::new(
        Mode::Drive,
        vec![Reply::text(
            "open \"Google Chrome\"\nopen \"https://example.com\"\npress cmd+l\ntype \"cats\"\npress return\ndone \"x\"\n",
        )],
    );
    h.cfg.verify_done = false;
    let r = h.brain().run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    assert_eq!(r.turns, 1);
    assert_eq!(
        h.lines(),
        [
            "open \"Google Chrome\"",
            "open \"https://example.com\"",
            "press cmd+l",
            "type \"cats\"",
            "press return"
        ]
    );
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
    assert!((250..=500).contains(&actual), "{actual}");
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
