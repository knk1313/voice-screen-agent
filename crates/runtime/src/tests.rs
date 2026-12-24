//! runtime のテスト: オフラインで、再生するフレームと台本どおりに動く planner を使う。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use vsa_types::{Assessment, ExecOutcome, ParsedCommand, Presenter};

use super::*;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vsa-runtime-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn frame(dir: &Path) -> PathBuf {
    let a = dir.join("a.png");
    image::RgbaImage::from_pixel(640, 400, image::Rgba([240, 240, 240, 255]))
        .save(&a)
        .expect("a.png");
    a
}

/// コマンドを記録する。`stop_on_turn` が設定されていれば、最初のターンでタスクを
/// 止める。
#[derive(Default)]
struct Rec {
    lines: Mutex<Vec<String>>,
    stop_on_turn: Mutex<Option<StopHandle>>,
}

impl Presenter for Rec {
    fn turn(&self, _turn: u32, _frame_seq: u64) {
        if let Some(h) = self
            .stop_on_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            h.stop("test stop");
        }
    }

    fn command(&self, cmd: &ParsedCommand, _v: &Assessment, _o: &ExecOutcome) {
        self.lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cmd.line.clone());
    }
}

fn options(dir: &Path, replies: &[&str]) -> RuntimeOptions {
    RuntimeOptions {
        provider: "fake:script".into(),
        frames: vec![frame(dir)],
        log_dir: Some(dir.join("runs")),
        fake_replies: replies.iter().map(|r| (*r).to_owned()).collect(),
        ..RuntimeOptions::default()
    }
}

#[test]
fn the_runtime_is_send_and_sync_and_auto_is_the_default() {
    fn check<T: Send + Sync>() {}
    check::<Runtime>();
    check::<StopHandle>();
    let o = RuntimeOptions::default();
    assert_eq!(o.autonomy, Autonomy::Auto);
    assert_eq!((o.max_turns, o.max_seconds), (30, 300.0));
    assert_eq!(o.stop_key, StopKey::EscTwice);
    assert_eq!(o.provider, vsa_models::DEFAULT_PROVIDER);
    assert_eq!(o.auto_pause, Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_tasks_run_back_to_back_and_a_stop_ends_only_the_first() {
    let dir = temp_dir("two-tasks");
    let rec = Arc::new(Rec::default());
    let rt = Runtime::start(
        options(&dir, &["click 20 20\ndone \"second\"\n"]),
        rec.clone(),
    )
    .expect("start");
    *rec.stop_on_turn.lock().expect("lock") = Some(rt.stop_handle());
    let first = rt.run("first task").await;
    assert_eq!(first.status, RunStatus::Stopped, "{first:?}");
    assert!(!rt.is_running());
    let first_log = rt.last_log().expect("log");
    let second = rt.run("second task").await;
    assert_eq!(second.status, RunStatus::Done, "{second:?}");
    assert_eq!(second.summary, "second");
    let lines = rec.lines.lock().expect("lock").clone();
    // 最初のタスクは planner に尋ねる前に止められたので、用意した1つの返信は
    // 2つめのタスクに渡った。
    assert_eq!(lines, ["click 20 20 left", "done \"second\""]);
    assert_ne!(rt.last_log(), Some(first_log), "a log file per task");
    rt.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_idle_does_not_carry_into_the_next_task() {
    let dir = temp_dir("idle-stop");
    let rt = Runtime::start(
        options(&dir, &["done \"ok\"\n"]),
        Arc::new(vsa_types::NullPresenter),
    )
    .expect("start");
    rt.stop();
    rt.stop_handle().stop("Esc pressed");
    let r = rt.run("t").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    // 即時コマンドも、同じ入口を通って実行される。
    assert!(rt.is_instant("scroll down"));
    assert!(!rt.is_instant("もっと"), "nothing to repeat yet");
    let r = rt.run("scroll down").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    // 次のタスクの brain も、直前のスクロールを覚えている。
    assert!(rt.is_instant("もっと"));
    let r = rt.run("もっと").await;
    assert_eq!(r.status, RunStatus::Done, "{r:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_reaches_only_a_running_task() {
    let dir = temp_dir("steer");
    let o = RuntimeOptions {
        provider: "fake:slow".into(),
        max_turns: 200,
        ..options(&dir, &[])
    };
    let rt = Arc::new(Runtime::start(o, Arc::new(vsa_types::NullPresenter)).expect("start"));
    assert!(!rt.steer("too early"), "no task: nothing to steer");
    let task = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.run("a long task").await }
    });
    let steered = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if rt.steer("also check the second tab") {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(steered, Ok(true));
    // planner には、次のターンで、ユーザーが言ったこととして見える。
    let log = rt.last_log().expect("log");
    let seen = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            if text.contains("also check the second tab") {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    rt.stop();
    let r = task.await.expect("join");
    assert_eq!(r.status, RunStatus::Stopped, "{r:?}");
    assert!(!rt.steer("too late"), "the task is over");
    assert_eq!(
        seen,
        Ok(true),
        "the steered text reached the planner's context"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_key_names_the_variable() {
    let dir = temp_dir("missing-key");
    let o = RuntimeOptions {
        provider: "anthropic:claude-haiku-5-5".into(),
        key_lookup: Some(Arc::new(|_| None)),
        ..options(&dir, &[])
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let _guard = rt.enter();
    let Err(e) = Runtime::start(o, Arc::new(vsa_types::NullPresenter)) else {
        panic!("started without a key");
    };
    assert!(
        matches!(&e, RuntimeError::MissingKey { env } if env == "ANTHROPIC_API_KEY"),
        "{e:?}"
    );
    assert!(e.to_string().contains("ANTHROPIC_API_KEY"));
    // lookup のキー(メニューバーアプリの Keychain)だけで足りる。
    let o = RuntimeOptions {
        provider: "anthropic:claude-haiku-5-5".into(),
        decider: Some("local".into()),
        key_lookup: Some(Arc::new(|n| {
            (n == "ANTHROPIC_API_KEY").then(|| "sk-test".to_owned())
        })),
        ..options(&dir, &[])
    };
    assert!(Runtime::start(o, Arc::new(vsa_types::NullPresenter)).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn errors_read_as_plain_language() {
    let p = RuntimeError::Permission {
        what: "Input Monitoring".into(),
        fix: "Turn it on in System Settings.".into(),
    };
    assert_eq!(
        p.to_string(),
        "Input Monitoring is not allowed yet. Turn it on in System Settings."
    );
    assert_eq!(RuntimeError::Unsupported("x".into()).to_string(), "x");
    let missing = permission_error(&vsa_macos::missing_permissions(
        &vsa_macos::Permissions::default(),
        &permission_needs(false),
    ));
    assert!(missing.to_string().contains("Accessibility"), "{missing}");
}

#[test]
fn default_log_dirs() {
    let home = Path::new("/Users/u");
    assert_eq!(
        default_log_dir(true, Some(home), None),
        PathBuf::from("/Users/u/Library/Logs/vsa")
    );
    assert_eq!(
        default_log_dir(false, Some(home), Some(Path::new("/state"))),
        PathBuf::from("/state/vsa")
    );
    assert_eq!(
        default_log_dir(false, Some(home), Some(Path::new("rel"))),
        PathBuf::from("/Users/u/.local/state/vsa")
    );
    assert_eq!(default_log_dir(false, None, None), PathBuf::from("runs"));
}

/// 最後に使ってから何もなければ戻す。実行中と、そのあとに使われたときは戻さない。
#[test]
fn the_app_tree_is_released_only_after_the_last_use() {
    let mut u = TreeUse::default();
    let first = u.touch().expect("idle");
    assert!(u.is_last(first));
    let second = u.touch().expect("idle");
    assert!(!u.is_last(first) && u.is_last(second));
    u.begin();
    assert!(!u.is_last(second));
    assert_eq!(u.touch(), None, "a run is using it");
    u.busy = false;
    let after = u.touch().expect("idle");
    assert!(u.is_last(after) && !u.is_last(second));
}
