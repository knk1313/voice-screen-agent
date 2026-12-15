//! End-to-end tests of the `vsa` binary. Offline: the planner is the
//! scripted `fake:demo`, the decider is the offline `local` one, and the
//! screen is two generated PNG files.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const VSA: &str = env!("CARGO_BIN_EXE_vsa");

/// A fresh, empty temp folder for one test.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vsa-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// Two small (solid colour) frames that differ, so the change gate keeps
/// both. 1280x800 because the demo script clicks at 640,360.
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

/// The binary with no model keys in its environment.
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

fn dry_run_demo(dir: &Path) -> Output {
    let (a, b) = frames(dir);
    vsa()
        .args(["run", "--text", "search for Jev", "--provider", "fake:demo"])
        .args(["--decider", "local", "--frames"])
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
    // The demo script ends with `done`. Dry-run cannot verify by looking at
    // the screen (nothing changes), so the brain asks `step_done` and calls
    // the run Unverified (exit 2) only when p < 0.5. The offline `local`
    // decider has no evidence either way and answers 0.5, which meets the
    // threshold: the run is Done and the exit code 0.
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("mode dry-run"), "{stdout}");
    assert!(stdout.contains("> click 640 360 left"), "{stdout}");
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
        !stdout.contains("posted: "),
        "dry-run posts nothing: {stdout}"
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

    let replay = vsa()
        .arg("replay")
        .arg(dir.join("runs"))
        .output()
        .expect("replay");
    let (stdout, stderr) = text(&replay);
    assert_eq!(replay.status.code(), Some(0), "{stderr}");
    assert!(stdout.contains("task: search for Jev"), "{stdout}");
    assert!(
        stdout.contains("command") && stdout.contains("total"),
        "{stdout}"
    );
    assert!(stdout.contains("click 640 360"), "{stdout}");
    let _ = std::fs::remove_dir_all(&dir);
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
}

#[test]
fn drive_without_live_refuses_before_anything_runs() {
    let dir = temp_dir("drive");
    let (a, _) = frames(&dir);
    let out = vsa()
        .args(["run", "--mode", "drive", "--text", "open Safari"])
        .args(["--provider", "fake:demo", "--decider", "local", "--frames"])
        .arg(&a)
        .arg("--log-dir")
        .arg(dir.join("runs"))
        .output()
        .expect("run vsa");
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr.contains("--live"), "{stderr}");
    assert!(stderr.contains("real pointer"), "{stderr}");
    assert!(
        !stdout.contains("posted") && !stdout.contains("> "),
        "{stdout}"
    );
    assert!(
        logs(&dir.join("runs")).is_empty(),
        "nothing ran, nothing logged"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn instant_command_runs_without_the_planner() {
    let dir = temp_dir("instant");
    let (a, _) = frames(&dir);
    let out = vsa()
        .args(["run", "--text", "scroll down", "--provider", "fake:demo"])
        .args(["--decider", "local", "--frames"])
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
    assert!(stdout.contains("instant command, no model"), "{stdout}");
    assert!(stdout.contains("would post: scroll("), "{stdout}");
    let k = kinds(&log_events(&dir.join("runs")));
    assert!(k.iter().any(|x| x == "instant"), "{k:?}");
    for planner in ["run_start", "turn", "turn_done", "line"] {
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
    if !cfg!(target_os = "macos") {
        assert!(stdout.contains("unsupported"), "{stdout}");
        assert!(stdout.contains("macOS only"), "{stdout}");
    }
}
