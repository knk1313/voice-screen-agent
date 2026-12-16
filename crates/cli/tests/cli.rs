//! `vsa` バイナリのエンドツーエンドのテスト。オフラインで行う。planner は台本
//! どおりに動く `fake:demo`、decider はオフラインの `local`、画面は生成した2つの
//! PNG ファイルである。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const VSA: &str = env!("CARGO_BIN_EXE_vsa");

/// 1つのテスト用の、新しい空の一時フォルダ。
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vsa-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// 内容が異なる、小さな(単色の)フレームを2つ。change gate が両方を残すようにする。
/// demo の台本が 640,360 をクリックするため、1280x800 にする。
fn frames(dir: &Path) -> (PathBuf, PathBuf) {
    let a = dir.join("a.png");
    let b = dir.join("b.png");
    image::RgbaImage::from_pixel(1280, 800, image::Rgba([240, 240, 240, 255]))
        .save(&a)
        .expect("a.png");
    image::RgbaImage::from_pixel(1280, 800, image::Rgba([20, 30, 90, 255]))
        .save(&b)
        .expect("b.png");
    (a, b)
}

/// 環境にモデルのキーがないバイナリ。
fn vsa() -> Command {
    let mut c = Command::new(VSA);
    for k in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
        "GROQ_API_KEY",
    ] {
        c.env_remove(k);
    }
    c.stdin(Stdio::null());
    c
}

fn text(o: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn logs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                .collect()
        })
        .unwrap_or_default()
}

fn log_events(dir: &Path) -> Vec<serde_json::Value> {
    let files = logs(dir);
    assert_eq!(files.len(), 1, "one log file in {}", dir.display());
    let body = std::fs::read_to_string(&files[0]).expect("read log");
    body.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad JSONL line {l:?}: {e}")))
        .collect()
}

fn kinds(events: &[serde_json::Value]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| e["type"].as_str().map(str::to_owned))
        .collect()
}

fn events_instant(dir: &Path) -> bool {
    log_events(dir)
        .iter()
        .any(|e| e["type"] == "run_start" && e["instant"] == true)
}

fn dry_run_demo(dir: &Path) -> Output {
    dry_run_demo_with(dir, &[])
}

fn dry_run_demo_with(dir: &Path, extra: &[&str]) -> Output {
    let (a, b) = frames(dir);
    // --decider なし: fake の planner には、オフラインの `local` decider がつく。
    vsa()
        .env("VSA_MAX_EDGE", "1280")
        .args(["run", "--text", "search for Jev", "--provider", "fake:demo"])
        .args(extra)
        .arg("--frames")
        .arg(&a)
        .arg(&b)
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .output()
        .expect("run vsa")
}

#[test]
fn dry_run_demo_plans_events_logs_jsonl_and_replays() {
    let dir = temp_dir("demo");
    let out = dry_run_demo(&dir);
    let (stdout, stderr) = text(&out);
    // demo の台本は `done` で終わる。ドライランでは、画面を見て検証することができない
    // (何も変わらない)ので、brain は `step_done` を尋ね、p < 0.5 のときだけ実行を
    // Unverified(終了コード 2)にする。オフラインの `local` decider は、どちらの証拠も
    // 持たず 0.5 と答える。これは閾値を満たすので、実行は Done になり、終了コードは 0。
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("mode drive, dry run"), "{stdout}");
    assert!(stdout.contains("decider local"), "{stdout}");
    assert!(stdout.contains("> click 640 360 left"), "{stdout}");
    // autonomy は auto(デフォルト): モデルは何も判定せず、何も確認しない。
    assert!(
        stdout.contains("> click 640 360 left  [allow] ok, simulated"),
        "{stdout}"
    );
    assert!(!stdout.contains("would ask user"), "{stdout}");
    assert!(!stdout.contains("(risk "), "{stdout}");
    assert!(
        stdout.contains("> type \"hello from the demo\""),
        "{stdout}"
    );
    assert!(
        stdout.contains("would post: mouse_down(640.5,360.5) left"),
        "{stdout}"
    );
    assert!(
        stdout.contains("would post: unicode(\"hello from the demo\")"),
        "{stdout}"
    );
    assert!(stdout.contains("result: done"), "{stdout}");
    assert!(
        !stdout.contains("    posted: "),
        "dry-run posts nothing: {stdout}"
    );
    assert!(
        !stdout.contains("sleep("),
        "pauses are not shown as would-post lines: {stdout}"
    );

    let events = log_events(&dir.join("runs"));
    let k = kinds(&events);
    for want in ["run_start", "turn", "command", "timing", "run_done"] {
        assert!(k.iter().any(|x| x == want), "{want} missing in {k:?}");
    }
    assert!(
        events
            .iter()
            .filter(|e| e["type"] == "command")
            .all(|e| e["injected"] == false)
    );

    assert_eq!(
        events.iter().filter(|e| e["type"] == "run_summary").count(),
        1,
        "one run_summary per run"
    );
    let table = vsa()
        .arg("replay")
        .arg(dir.join("runs"))
        .output()
        .expect("replay");
    let (stdout, stderr) = text(&table);
    assert_eq!(table.status.code(), Some(0), "{stderr}");
    assert!(
        stdout.contains("search for Jev") && stdout.contains("total"),
        "{stdout}"
    );
    assert!(
        stdout.contains("sum") && stdout.contains("average"),
        "{stdout}"
    );
    let json = vsa()
        .arg("replay")
        .arg(dir.join("runs"))
        .arg("--json")
        .output()
        .expect("replay json");
    let (stdout, _) = text(&json);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("json");
    assert_eq!(v["runs"][0]["task"], "search for Jev");
    assert!(v["totals"]["total_ms"].is_number());
    let replay = vsa()
        .arg("replay")
        .arg("--detail")
        .arg(dir.join("runs"))
        .output()
        .expect("replay");
    let (stdout, stderr) = text(&replay);
    assert_eq!(replay.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("task: search for Jev"), "{stdout}");
    assert!(stdout.contains("result: done"), "{stdout}");
    assert!(
        stdout.contains("command") && stdout.contains("total"),
        "{stdout}"
    );
    assert!(stdout.contains("click 640 360"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ask_mode_dry_run_shows_what_would_ask() {
    let dir = temp_dir("demo-ask");
    let out = dry_run_demo_with(&dir, &["--autonomy", "ask"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("autonomy ask"), "{stdout}");
    // オフラインの decider は画面を見られない: クリックは判定されず、live と同じように
    // ドライランでも確認になる。
    assert!(
        stdout.contains("> click 640 360 left  [confirm]") && stdout.contains("would ask user"),
        "{stdout}"
    );
    assert!(
        stdout.contains("(risk "),
        "a risk score was taken: {stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn auto_dry_run_with_the_local_decider_asks_nothing_and_scores_nothing() {
    let dir = temp_dir("demo-auto-local");
    let out = dry_run_demo_with(&dir, &["--autonomy", "auto", "--decider", "local"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("autonomy auto"), "{stdout}");
    assert!(stdout.contains("decider local"), "{stdout}");
    assert!(!stdout.contains("[confirm]"), "{stdout}");
    assert!(!stdout.contains("would ask"), "{stdout}");
    assert!(!stdout.contains("(risk "), "{stdout}");
    let events = log_events(&dir.join("runs"));
    let commands: Vec<_> = events.iter().filter(|e| e["type"] == "command").collect();
    assert!(!commands.is_empty());
    assert!(
        commands
            .iter()
            .all(|e| e["risk"].is_null() && e["verdict"] == "allow"),
        "no risk call was made: {commands:?}"
    );
    assert!(!kinds(&events).iter().any(|k| k == "would_ask"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn removed_and_new_flags() {
    let out = vsa()
        .args(["run", "--text", "x", "--no-confirm"])
        .output()
        .expect("run vsa");
    assert_eq!(out.status.code(), Some(2), "clap refuses --no-confirm");
    let out = vsa().args(["run", "--help"]).output().expect("help");
    let (stdout, _) = text(&out);
    for flag in [
        "--autonomy",
        "--stop-key",
        "--max-turns",
        "--max-seconds",
        "--auto-pause",
    ] {
        assert!(stdout.contains(flag), "{flag}: {stdout}");
    }
}

#[test]
fn parse_prints_events_and_rejections() {
    let mut child = vsa()
        .arg("parse")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parse");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"click 100 200\nclick 5000 10\npress cmd+t\nthis is just prose\n")
        .expect("write stdin");
    let out = child.wait_with_output().expect("parse output");
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("frame 1280x800"), "{stdout}");
    assert!(stdout.contains("> click 100 200 left"), "{stdout}");
    assert!(stdout.contains("mouse_down(100.5,200.5) left"), "{stdout}");
    assert!(stdout.contains("\"click 5000 10\": rejected:"), "{stdout}");
    assert!(
        stdout.contains("key_down(cmd)") && stdout.contains("key_up(t)"),
        "{stdout}"
    );
    assert!(stdout.contains("prose, ignored"), "{stdout}");
    assert!(
        stdout.contains("(pause "),
        "the hover pause is shown: {stdout}"
    );
}

/// 追加の引数と指定のフレームで、`vsa run` を実行する。
fn run_with(dir: &Path, extra: &[&str]) -> Output {
    let (a, b) = frames(dir);
    vsa()
        .arg("run")
        .args(extra)
        .arg("--frames")
        .arg(&a)
        .arg(&b)
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .output()
        .expect("run vsa")
}

/// 何も実行される前に、実行が拒否された: 終了コード 1、すべての needle を含む
/// メッセージ、コマンドの表示なし、ログなし。
fn assert_refused(dir: &Path, out: &Output, needles: &[&str]) {
    let (stdout, stderr) = text(out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    for n in needles {
        assert!(stderr.contains(n), "{n:?} not in {stderr}");
    }
    assert!(!stdout.contains("> "), "{stdout}");
    assert!(
        logs(&dir.join("runs")).is_empty(),
        "nothing ran, nothing logged"
    );
}

#[test]
fn a_live_run_refuses_a_scripted_planner() {
    let dir = temp_dir("live-fake");
    let out = vsa()
        .args([
            "run",
            "--live",
            "--text",
            "open Safari",
            "--provider",
            "fake:demo",
        ])
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .output()
        .expect("run vsa");
    assert_refused(
        &dir,
        &out,
        &["fake:demo is a test double", "--allow-fake-live"],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_without_a_terminal_is_refused() {
    let dir = temp_dir("live-notty");
    // stdin は /dev/null: 端末ではない。
    let (a, _) = frames(&dir);
    let out = vsa()
        .args([
            "run",
            "--live",
            "--text",
            "open Safari",
            "--provider",
            "fake:demo",
            "--allow-fake-live",
        ])
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .output()
        .expect("run vsa");
    assert_refused(&dir, &out, &["--live", "interactive terminal"]);
    // パイプの入力でも、答えられない。
    let mut child = vsa()
        .args([
            "run",
            "--live",
            "--text",
            "open Safari",
            "--provider",
            "fake:demo",
            "--allow-fake-live",
        ])
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"yes\ny\ny\n");
    }
    let out = child.wait_with_output().expect("output");
    assert_refused(&dir, &out, &["interactive terminal"]);
    drop(a);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn frames_with_live_are_refused() {
    let dir = temp_dir("live-frames");
    let out = run_with(
        &dir,
        &["--live", "--text", "open Safari", "--provider", "fake:demo"],
    );
    assert_refused(&dir, &out, &["--frames", "never drive real input"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn guide_with_live_is_refused() {
    let dir = temp_dir("guide-live");
    let out = vsa()
        .args([
            "run",
            "--mode",
            "guide",
            "--live",
            "--text",
            "where is the menu",
        ])
        .args(["--provider", "fake:demo", "--log-dir"])
        .arg(dir.join("runs"))
        .output()
        .expect("run vsa");
    assert_refused(&dir, &out, &["guide mode never acts"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn background_dry_run_with_frames_and_a_target_app() {
    let dir = temp_dir("background");
    let out = run_with(
        &dir,
        &[
            "--mode",
            "background",
            "--target-app",
            "TextEdit",
            "--text",
            "type hello",
            "--provider",
            "fake:demo",
        ],
    );
    if cfg!(target_os = "macos") {
        // TextEdit が起動していることと、権限に依存する。何も送られていないことだけを
        // 確認する。
        let (stdout, _) = text(&out);
        assert!(!stdout.contains("    posted: "), "{stdout}");
    } else {
        assert_refused(&dir, &out, &["background", "accessibility", "--frames"]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deprecated_dry_run_mode_still_works_with_a_notice() {
    let dir = temp_dir("dryrun-alias");
    let out = run_with(
        &dir,
        &[
            "--mode",
            "dry-run",
            "--text",
            "search for Jev",
            "--provider",
            "fake:demo",
        ],
    );
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("deprecated") && stdout.contains("--live"),
        "{stdout}"
    );
    assert!(stdout.contains("mode drive, dry run"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn control_characters_from_the_model_are_shown_escaped() {
    let dir = temp_dir("escapes");
    let reply = "say \"\u{1b}]0;owned\u{7}\u{1b}[2Jhi\"\n\u{1b}[31mclick 5 5\ndone \"ok\u{9b}\"\n";
    let out = run_with(
        &dir,
        &[
            "--text",
            "say hi",
            "--provider",
            "fake:escapes",
            "--fake-reply",
            reply,
        ],
    );
    let raw = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        !raw.contains('\u{1b}'),
        "raw ESC reached the terminal: {raw:?}"
    );
    assert!(
        !raw.contains('\u{9b}'),
        "raw CSI reached the terminal: {raw:?}"
    );
    assert!(
        !raw.contains('\u{7}'),
        "raw BEL reached the terminal: {raw:?}"
    );
    assert!(raw.contains("\\u{1b}"), "the escape is shown: {raw}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn instant_command_runs_without_the_planner() {
    let dir = temp_dir("instant");
    let (a, _) = frames(&dir);
    let out = vsa()
        .args(["run", "--text", "scroll down", "--provider", "fake:demo"])
        .arg("--frames")
        .arg(&a)
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .output()
        .expect("run vsa");
    let (stdout, stderr) = text(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("instant command"), "{stdout}");
    assert!(stdout.contains("would post: scroll("), "{stdout}");
    let k = kinds(&log_events(&dir.join("runs")));
    assert!(k.iter().any(|x| x == "run_start"), "{k:?}");
    assert!(
        events_instant(&dir.join("runs")),
        "the run is marked instant"
    );
    for planner in ["turn", "turn_done", "line"] {
        assert!(
            !k.iter().any(|x| x == planner),
            "planner event {planner} in {k:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_planner_key_is_a_clear_error() {
    let dir = temp_dir("nokey");
    let (a, _) = frames(&dir);
    let out = vsa()
        .args([
            "run",
            "--text",
            "open the downloads folder and sort it",
            "--frames",
        ])
        .arg(&a)
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .output()
        .expect("run vsa");
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("ANTHROPIC_API_KEY"), "{stderr}");
    assert!(stderr.contains("--provider fake:demo"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_reports_without_failing() {
    let out = vsa().arg("doctor").output().expect("doctor");
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("ANTHROPIC_API_KEY"), "{stdout}");
    assert!(stdout.contains("not set"), "{stdout}");
    assert!(
        stdout.contains("what the agent read"),
        "logs are mentioned: {stdout}"
    );
    assert!(!stdout.contains("sk-"), "{stdout}");
    if !cfg!(target_os = "macos") {
        assert!(stdout.contains("unsupported"), "{stdout}");
        assert!(stdout.contains("macOS only"), "{stdout}");
    }
}

#[test]
fn logs_go_to_a_per_user_folder_by_default_and_replay_finds_them() {
    let dir = temp_dir("default-logs");
    let home = dir.join("home");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let (a, b) = frames(&dir);
    let out = vsa()
        .env("HOME", &home)
        .env_remove("XDG_STATE_HOME")
        .current_dir(&work)
        .args(["run", "--text", "search for Jev", "--provider", "fake:demo"])
        .arg("--frames")
        .arg(&a)
        .arg(&b)
        .output()
        .expect("run vsa");
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    let default = if cfg!(target_os = "macos") {
        home.join("Library/Logs/vsa")
    } else {
        home.join(".local/state/vsa")
    };
    assert_eq!(logs(&default).len(), 1, "{stdout}");
    assert!(!work.join("runs").exists(), "nothing in the current folder");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&default)
            .expect("log dir")
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "owner-only: {mode:o}");
    }
    let replay = vsa()
        .env("HOME", &home)
        .env_remove("XDG_STATE_HOME")
        .current_dir(&work)
        .arg("replay")
        .output()
        .expect("replay");
    let (stdout, stderr) = text(&replay);
    assert_eq!(replay.status.code(), Some(0), "{stderr}");
    assert!(
        stdout.contains("search for Jev") && stdout.contains("total"),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn capture_saves_kept_frames_as_jpeg_files() {
    let dir = temp_dir("capture-save");
    let (a, b) = frames(&dir);
    let save = dir.join("saved");
    let out = vsa()
        .args(["capture", "--seconds", "2.5", "--frames"])
        .arg(&a)
        .arg(&b)
        .arg("--save")
        .arg(&save)
        .output()
        .expect("capture");
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("saved"), "{stdout}");
    let files: Vec<PathBuf> = std::fs::read_dir(&save)
        .expect("saved dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    assert!(!files.is_empty(), "{stdout}");
    for f in &files {
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        assert!(
            name.starts_with("frame-") && name.ends_with(".jpg"),
            "{name}"
        );
        let bytes = std::fs::read(f).expect("read frame");
        assert_eq!(&bytes[..2], &[0xFF, 0xD8], "a JPEG file: {name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_saves_the_frames_the_planner_could_see() {
    let dir = temp_dir("run-save-frames");
    let saved = dir.join("seen");
    let out = run_with(
        &dir,
        &[
            "--text",
            "search for Jev",
            "--provider",
            "fake:demo",
            "--save-frames",
            saved.to_str().expect("utf-8 path"),
        ],
    );
    let (stdout, stderr) = text(&out);
    assert!(
        matches!(out.status.code(), Some(0 | 2)),
        "{stdout}\n{stderr}"
    );
    let files: Vec<PathBuf> = std::fs::read_dir(&saved)
        .expect("frames folder")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    assert!(!files.is_empty(), "{stdout}");
    assert!(files.iter().all(|f| {
        f.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("frame-") && n.ends_with(".jpg"))
    }));
    assert!(
        stdout.contains("frames:") && stdout.contains("saved in"),
        "{stdout}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&saved), 0o700);
        assert!(files.iter().all(|f| mode(f) == 0o600));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `path` が存在するまで(または `secs` 秒が過ぎるまで)待つ。
fn wait_for_file(path: &Path, secs: u64) -> bool {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < until {
        if path.exists() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

/// 子プロセスの終了を待つ。`secs` 秒後に kill する。
fn exit_within(child: &mut std::process::Child, secs: u64) -> Option<std::process::ExitStatus> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < until {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn serve(dir: &Path, extra: &[&str]) -> std::process::Child {
    let (a, b) = frames(dir);
    vsa()
        .args(["serve", "--port", "0", "--provider", "fake:demo"])
        .args(extra)
        .arg("--frames")
        .arg(&a)
        .arg(&b)
        .arg("--state-dir")
        .arg(dir.join("state"))
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn vsa serve")
}

#[test]
fn serve_with_keys_on_stdin_exits_cleanly_when_stdin_closes() {
    let dir = temp_dir("serve-stdin");
    let mut child = serve(&dir, &["--keys-stdin"]);
    let mut stdin = child.stdin.take().expect("stdin");
    stdin
        .write_all(b"{\"ANTHROPIC_API_KEY\":\"sk-test-not-real\"}\n")
        .expect("write keys");
    let server_json = dir.join("state").join("server.json");
    assert!(wait_for_file(&server_json, 20), "server.json appears");
    let info: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&server_json).expect("read")).expect("json");
    assert_eq!(info["pid"], child.id());
    assert!(info["port"].as_u64().is_some_and(|p| p > 0));
    // 親アプリがいなくなる。
    drop(stdin);
    let status = exit_within(&mut child, 20).expect("exits when stdin closes");
    assert_eq!(status.code(), Some(0));
    assert!(!server_json.exists(), "server.json removed");
    let out = child.wait_with_output().expect("output");
    let (stdout, stderr) = text(&out);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("127.0.0.1:"), "{stderr}");
    assert!(stderr.contains("api-token"), "{stderr}");
    assert!(!stderr.contains("sk-test-not-real"), "{stderr}");
    let token = std::fs::read_to_string(dir.join("state").join("api-token")).expect("token");
    assert!(!stderr.contains(token.trim()), "the token is never printed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn serve_exits_0_on_sigterm_and_removes_server_json() {
    let dir = temp_dir("serve-term");
    let mut child = serve(&dir, &[]);
    let server_json = dir.join("state").join("server.json");
    assert!(wait_for_file(&server_json, 20), "server.json appears");
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill");
    assert!(killed.success());
    let status = exit_within(&mut child, 20).expect("exits on SIGTERM");
    assert_eq!(status.code(), Some(0));
    assert!(!server_json.exists(), "server.json removed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn serve_refuses_live_frames_and_a_missing_keys_line() {
    let dir = temp_dir("serve-refuse");
    let mut child = serve(&dir, &["--live"]);
    let status = exit_within(&mut child, 20).expect("exits");
    assert_eq!(status.code(), Some(1));
    let out = child.wait_with_output().expect("output");
    assert!(text(&out).1.contains("--frames"));
    let mut child = serve(&dir, &["--keys-stdin"]);
    drop(child.stdin.take());
    let status = exit_within(&mut child, 20).expect("exits");
    assert_eq!(status.code(), Some(1));
    assert!(!dir.join("state").join("server.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
