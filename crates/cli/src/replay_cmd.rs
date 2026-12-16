//! `vsa replay [DIR|FILE]`: 実行ごとの時間の内訳の表(`replay_table`)。
//! `--detail` では、最新のログにある最後の実行の、結果とコマンドごとの時計。
//! `vsa_brain::RunSummary` / `RunStats` で読み戻す。

use std::path::{Path, PathBuf};

use serde_json::Value;
use vsa_brain::log::kinds;
use vsa_brain::{RunStats, RunStatus, RunSummary, read_log, timing_table};

use crate::args::{self, ReplayArgs};
use crate::replay_table::{RunRow, breakdown_json, breakdown_table};
use crate::term::{errln, outln, shown};

/// `dir` にある最新の `*.jsonl` ファイル(更新時刻、次に名前で決める)。
pub fn newest_log(dir: &Path) -> Result<PathBuf, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p.is_file())
        .max_by_key(|p| {
            let modified = std::fs::metadata(p).and_then(|m| m.modified()).ok();
            (modified, p.clone())
        })
        .ok_or_else(|| format!("no run logs (*.jsonl) in {}", dir.display()))
}

/// 1回の実行のレポート。ログのパスは含まない。
pub fn summary_text(s: &RunSummary) -> String {
    let what = if s.instant { "instant command" } else { "task" };
    let mut out = format!("{what}: {}", shown(&s.task));
    match s.outcome_line() {
        Some(line) => out.push_str(&format!("\n{}", shown(&line))),
        None => out.push_str("\nthe log ends before the run did"),
    }
    if let Some(e) = &s.error {
        out.push_str(&format!("\n  why: {}", shown(e)));
    }
    if s.timings.is_empty() {
        out.push_str("\nno actions in the last run");
    } else {
        for line in timing_table(&s.timings).lines() {
            out.push_str(&format!("\n{}", shown(line)));
        }
    }
    out
}

/// `target` がフォルダなら、その中の `*.jsonl` を古い順に。ファイルならそれだけ。
pub fn logs_in(target: &Path) -> Result<Vec<PathBuf>, String> {
    if target.is_file() {
        return Ok(vec![target.to_path_buf()]);
    }
    let entries =
        std::fs::read_dir(target).map_err(|e| format!("cannot read {}: {e}", target.display()))?;
    let mut logs: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p.is_file())
        .map(|p| {
            let modified = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
            (modified, p)
        })
        .collect();
    if logs.is_empty() {
        return Err(format!("no run logs (*.jsonl) in {}", target.display()));
    }
    logs.sort();
    Ok(logs.into_iter().map(|(_, p)| p).collect())
}

/// 1 つのログの、実行ごとの行。実行は `run_start` で区切る。実行に `run_summary` が
/// あればそれを使い、なければイベントから計算する(古いログ)。
pub fn rows_of(name: &str, events: &[Value]) -> Vec<RunRow> {
    let is = |e: &Value, k: &str| e.get("type").and_then(Value::as_str) == Some(k);
    let starts: Vec<usize> = (0..events.len())
        .filter(|i| is(&events[*i], kinds::RUN_START))
        .collect();
    let mut rows = Vec::new();
    for (n, from) in starts.iter().enumerate() {
        let to = starts.get(n + 1).copied().unwrap_or(events.len());
        let Some(run) = events.get(*from..to) else {
            continue;
        };
        let recorded = run.iter().rev().find(|e| is(e, kinds::RUN_SUMMARY));
        let status = run
            .iter()
            .rev()
            .find(|e| is(e, kinds::RUN_DONE))
            .and_then(|d| d.get("status").and_then(Value::as_str))
            .and_then(RunStatus::from_name);
        rows.push(RunRow {
            log: name.to_owned(),
            task: run
                .first()
                .and_then(|e| e.get("task"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            status,
            recorded: recorded.is_some(),
            stats: recorded.map_or_else(|| RunStats::from_events(run), RunStats::from_json),
        });
    }
    rows
}

fn breakdown(args: &ReplayArgs, target: &Path) -> u8 {
    let logs = match logs_in(target) {
        Ok(l) => l,
        Err(e) => {
            errln!("vsa: {e}");
            return 1;
        }
    };
    let mut rows = Vec::new();
    for path in &logs {
        let events = match read_log(path) {
            Ok(e) => e,
            Err(e) => {
                errln!("vsa: cannot read {}: {e}", path.display());
                return 1;
            }
        };
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        rows.extend(rows_of(&name, &events));
    }
    let skip = rows.len().saturating_sub(args.last);
    let rows: Vec<RunRow> = rows.into_iter().skip(skip).collect();
    if args.json {
        outln!("{}", breakdown_json(&rows));
        return 0;
    }
    if rows.is_empty() {
        outln!("no run in {}", target.display());
        return 0;
    }
    for line in breakdown_table(&rows).lines() {
        outln!("{}", shown(line));
    }
    0
}

pub fn run(args: &ReplayArgs) -> u8 {
    let dir = args::log_dir(args.log_dir.as_deref());
    if !args.detail {
        return breakdown(args, &dir);
    }
    let path = match if dir.is_file() {
        Ok(dir.clone())
    } else {
        newest_log(&dir)
    } {
        Ok(p) => p,
        Err(e) => {
            errln!("vsa: {e}");
            return 1;
        }
    };
    let events = match read_log(&path) {
        Ok(e) => e,
        Err(e) => {
            errln!("vsa: cannot read {}: {e}", path.display());
            return 1;
        }
    };
    outln!("log: {}", path.display());
    match RunSummary::from_events(&events) {
        Some(s) => outln!("{}", summary_text(&s)),
        None => outln!("no run in this log"),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_brain::{ActionTiming, RunStatus};

    #[test]
    fn summary_shows_task_outcome_and_timings() {
        let s = RunSummary {
            task: "scroll down\u{1b}[2J".into(),
            instant: true,
            status: Some(RunStatus::Done),
            summary: String::new(),
            turns: 0,
            commands: 1,
            error: None,
            verified_p: None,
            timings: vec![ActionTiming::at(0, 1, "scroll 1 1 0 360", 0.5)],
        };
        let text = summary_text(&s);
        assert!(
            text.starts_with("instant command: scroll down\\u{1b}[2J"),
            "{text}"
        );
        assert!(
            text.contains("result: done after 0 turn(s), 1 command(s)"),
            "{text}"
        );
        assert!(text.contains("scroll 1 1 0 360"), "{text}");
        let unfinished = RunSummary {
            status: None,
            timings: Vec::new(),
            ..s
        };
        let text = summary_text(&unfinished);
        assert!(
            text.contains("ends before") && text.contains("no actions"),
            "{text}"
        );
    }

    fn args(dir: &Path, json: bool) -> ReplayArgs {
        ReplayArgs {
            log_dir: Some(dir.to_path_buf()),
            last: 10,
            json,
            detail: false,
        }
    }

    fn lines(events: &[serde_json::Value]) -> String {
        events.iter().map(|e| format!("{e}\n")).collect()
    }

    fn old_run(task: &str) -> Vec<serde_json::Value> {
        use serde_json::json;
        vec![
            json!({"type": "run_start", "t": 0.0, "task": task}),
            json!({"type": "turn", "t": 0.2, "turn": 1, "frame_t": 0.1, "request_t": 0.2, "context": "invented"}),
            json!({"type": "turn_done", "t": 1.0, "turn": 1, "ttft_ms": 800.0}),
            json!({"type": "run_done", "t": 4.0, "status": "done", "turns": 1, "commands": 2}),
        ]
    }

    fn new_run(task: &str) -> Vec<serde_json::Value> {
        use serde_json::json;
        let mut run = old_run(task);
        run[2]["usage"] = json!({"input_tokens": 10, "output_tokens": 2,
            "cache_read_input_tokens": 3000, "cache_creation_input_tokens": 0, "stop_reason": "end_turn"});
        run[3]["done_check_ms"] = json!(500.0);
        run.push(json!({"type": "run_summary", "t": 4.0, "total_ms": 3900.0, "turns": 1, "commands": 2,
            "cache_read_tokens": 3000, "connect_ms": 35.0, "wait_requested_ms": 1000.0, "wait_actual_ms": 200.0}));
        run
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vsa-replay-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn an_old_format_log_gives_what_its_records_allow_and_blanks_the_rest() {
        let dir = temp_dir("old");
        let _ = std::fs::write(dir.join("1-1.jsonl"), lines(&old_run("invented task")));
        let events = read_log(dir.join("1-1.jsonl")).expect("read");
        let rows = rows_of("1-1.jsonl", &events);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].recorded);
        assert_eq!(rows[0].stats.total_ms, Some(4000.0));
        assert_eq!(rows[0].stats.ttft_avg_ms, Some(800.0));
        assert_eq!(rows[0].stats.cache_read_tokens, None);
        assert_eq!(rows[0].stats.connect_ms, None);
        assert_eq!(run(&args(&dir, false)), 0);
        assert_eq!(run(&args(&dir.join("1-1.jsonl"), true)), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_format_log_uses_the_recorded_summary_and_a_log_may_hold_several_runs() {
        let mut events = new_run("first");
        events.extend(new_run("second"));
        let rows = rows_of("a.jsonl", &events);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.recorded));
        assert_eq!(rows[1].task, "second");
        assert_eq!(rows[0].stats.cache_read_tokens, Some(3000));
        assert_eq!(rows[0].stats.wait_actual_ms, Some(200.0));
        assert_eq!(rows[0].status, Some(RunStatus::Done));
    }

    #[test]
    fn last_keeps_the_newest_runs_and_the_folder_is_read_oldest_first() {
        let dir = temp_dir("many");
        for n in 0..3 {
            let _ = std::fs::write(
                dir.join(format!("{n}-1.jsonl")),
                lines(&new_run(&format!("task {n}"))),
            );
        }
        let logs = logs_in(&dir).expect("logs");
        assert_eq!(logs.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(logs_in(&dir).is_err());
    }

    #[test]
    fn newest_log_needs_a_log() {
        let dir = std::env::temp_dir().join(format!("vsa-replay-empty-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert!(newest_log(&dir).unwrap_err().contains("no run logs"));
        let _ = std::fs::write(dir.join("1-1.jsonl"), "{}\n");
        assert!(newest_log(&dir).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(newest_log(&dir).is_err());
    }
}
