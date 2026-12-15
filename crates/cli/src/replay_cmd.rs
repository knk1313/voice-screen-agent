//! `vsa replay <dir>`: the outcome and timing table of the last run in the
//! newest log, read back with `vsa_brain::RunSummary`.

use std::path::{Path, PathBuf};

use vsa_brain::{RunSummary, read_log, timing_table};

use crate::args::{self, ReplayArgs};
use crate::term::{errln, outln, shown};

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

/// The report for one run, without the log path.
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

pub fn run(args: &ReplayArgs) -> u8 {
    let dir = args::log_dir(args.log_dir.as_deref());
    let path = match newest_log(&dir) {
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
