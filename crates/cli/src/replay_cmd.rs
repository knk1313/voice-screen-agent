//! `vsa replay <dir>`: the timing table of the last run in the newest log.

use std::path::{Path, PathBuf};

use serde_json::Value;
use vsa_brain::{ActionTiming, read_log, timing_table};

use crate::args::ReplayArgs;

/// The newest `*.jsonl` file in `dir` (by modification time, then name).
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

/// The events of the last run in a log: from the last `run_start` (or
/// `instant`) on. A log holds one session, which may hold several runs.
pub fn last_run(events: &[Value]) -> &[Value] {
    let start = events
        .iter()
        .rposition(|e| {
            matches!(
                e.get("type").and_then(Value::as_str),
                Some("run_start" | "instant")
            )
        })
        .unwrap_or(0);
    events.get(start..).unwrap_or(&[])
}

/// Timing rows of a run.
pub fn timings(events: &[Value]) -> Vec<ActionTiming> {
    events
        .iter()
        .filter(|e| e.get("type").and_then(Value::as_str) == Some("timing"))
        .filter_map(ActionTiming::from_json)
        .collect()
}

/// One line about how the run ended, from its `run_done` event.
pub fn outcome_line(events: &[Value]) -> Option<String> {
    let done = events
        .iter()
        .rev()
        .find(|e| e.get("type").and_then(Value::as_str) == Some("run_done"))?;
    let status = done.get("status").and_then(Value::as_str).unwrap_or("?");
    let summary = done.get("summary").and_then(Value::as_str).unwrap_or("");
    let turns = done.get("turns").and_then(Value::as_u64).unwrap_or(0);
    let commands = done.get("commands").and_then(Value::as_u64).unwrap_or(0);
    let mut line = format!("result: {status} after {turns} turn(s), {commands} command(s)");
    if !summary.is_empty() {
        line.push_str(&format!(": {summary}"));
    }
    Some(line)
}

pub fn run(args: &ReplayArgs) -> u8 {
    let path = match newest_log(&args.log_dir) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("vsa: {e}");
            return 1;
        }
    };
    let events = match read_log(&path) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("vsa: cannot read {}: {e}", path.display());
            return 1;
        }
    };
    let run = last_run(&events);
    println!("log: {}", path.display());
    if let Some(first) = run.first() {
        if let Some(task) = first.get("task").and_then(Value::as_str) {
            println!("task: {task}");
        } else if let Some(lines) = first.get("lines").and_then(Value::as_array) {
            let lines: Vec<&str> = lines.iter().filter_map(Value::as_str).collect();
            println!("instant command: {}", lines.join("; "));
        }
    }
    if let Some(line) = outcome_line(run) {
        println!("{line}");
    }
    let rows = timings(run);
    if rows.is_empty() {
        println!("no actions in the last run");
    } else {
        println!("{}", timing_table(&rows));
    }
    0
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn last_run_starts_at_the_last_start() {
        let events = vec![
            json!({"type": "run_start", "task": "a"}),
            json!({"type": "timing"}),
            json!({"type": "run_start", "task": "b"}),
            json!({"type": "run_done", "status": "done", "summary": "ok", "turns": 1, "commands": 2}),
        ];
        let run = last_run(&events);
        assert_eq!(run.len(), 2);
        assert_eq!(run[0]["task"], "b");
        assert_eq!(
            outcome_line(run).as_deref(),
            Some("result: done after 1 turn(s), 2 command(s): ok")
        );
        assert!(last_run(&[]).is_empty());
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
