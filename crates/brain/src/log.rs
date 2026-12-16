//! A local JSONL event log: one JSON object per line, never sent anywhere.
//!
//! Each line carries `t` (session seconds), `type` and the event's fields.
//! Typed text and the planner's context are logged, so log files and their
//! folder are created owner-only. [`kinds`] names every event type the
//! brain writes; [`RunSummary`] reads a run back without string literals.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use vsa_types::{EventLog, SessionClock};

use crate::result::RunStatus;
use crate::timing::ActionTiming;

/// The `type` of every event the brain logs.
pub mod kinds {
    /// A run started: `task`, `mode`, `live`, `provider`, `space`, and
    /// `instant: true` with `lines` for commands that skip the model.
    pub const RUN_START: &str = "run_start";
    /// A run ended: `status`, `summary`, `turns`, `commands`, `error`,
    /// `verified_p`.
    pub const RUN_DONE: &str = "run_done";
    /// A planner turn started: `turn`, `frame_seq`, `frame_t`, `request_t`,
    /// `context`, `images`, `elements`.
    pub const TURN: &str = "turn";
    /// A planner turn ended: `turn`, `commands`, `text`, `prose`, `ttft_ms`,
    /// `stopped`.
    pub const TURN_DONE: &str = "turn_done";
    /// A complete command line was queued: `turn`, `index`, `line`, `written`.
    pub const LINE: &str = "line";
    /// The parser rejected a line: `turn`, `raw`, `reason`.
    pub const REJECTED: &str = "rejected";
    /// A line after `done` was ignored: `turn`, `raw`.
    pub const AFTER_DONE: &str = "after_done";
    /// Lines past the per-turn command limit were ignored: `turn`, `limit`.
    pub const OVER_LIMIT: &str = "over_limit";
    /// The reply hit the token limit; its unfinished tail was dropped:
    /// `turn`, `tail`.
    pub const TRUNCATED: &str = "truncated";
    /// The provider failed: `turn`, `error`.
    pub const PROVIDER_ERROR: &str = "provider_error";
    /// A command ran (or was simulated): `turn`, `index`, `line`, `written`,
    /// `verdict`, `risk`, `status`, `via`, `injected`, `events`, `clocks`.
    pub const COMMAND: &str = "command";
    /// The gate denied a command: `turn`, `line`, `reason`.
    pub const DENIED: &str = "denied";
    /// Not live: a command the gate would have asked about: `turn`, `line`,
    /// `reason`.
    pub const WOULD_ASK: &str = "would_ask";
    /// A command was not run or was cut short because the run stopped or
    /// the user took over: `turn`, `line`, `reason`.
    pub const SKIPPED: &str = "skipped";
    /// Guide mode refused an acting line: `turn`, `line`.
    pub const GUIDE_REFUSED: &str = "guide_refused";
    /// Background mode refused a system shortcut: `turn`, `line`.
    pub const BACKGROUND_REFUSED: &str = "background_refused";
    /// Held keys and buttons were released: `events`.
    pub const RELEASED: &str = "released";
    /// The user took over; the loop waits for them to finish.
    pub const INTERRUPT: &str = "interrupt";
    /// The run ended with a question for the user: `turn`, `said`.
    pub const ASKED: &str = "asked";
    /// `step_done` said not done yet: `turn`, `p`.
    pub const NOT_DONE: &str = "not_done";
    /// The pre-check of a `done` (frontmost app): `ok`, `reason`.
    pub const DONE_CHECK: &str = "done_check";
    /// The overlapped `step_done` answered: `turn`, `p`.
    pub const EARLY_DONE_CHECK: &str = "early_done_check";
    /// Autonomy auto paused before a command a rule would have asked
    /// about: `turn`, `line`, `reason`, `seconds`.
    pub const AUTO_PAUSE: &str = "auto_pause";
    /// The overlapped `step_done` ended the run: `turn`, `p`.
    pub const EARLY_DONE: &str = "early_done";
    /// A decider answered: `backend`, `questions`, `answers`.
    pub const DECISION: &str = "decision";
    /// A decider failed or timed out: `questions`, `error`.
    pub const DECISION_ERROR: &str = "decision_error";
    /// The replan watch interrupted the turn: `p`.
    pub const NEEDS_REPLAN: &str = "needs_replan";
    /// Capture is failing and the screen is too old to act on: `error`,
    /// `age_s`.
    pub const STALE_SCREEN: &str = "stale_screen";
    /// One command's clocks ([`crate::ActionTiming::to_json`]), written at
    /// the end of a run.
    pub const TIMING: &str = "timing";
}

#[derive(Debug)]
pub struct JsonlLog {
    file: Mutex<File>,
    clock: SessionClock,
    path: PathBuf,
}

impl JsonlLog {
    /// Append to `path`, creating it (owner-only) when missing.
    pub fn create(path: impl AsRef<Path>, clock: SessionClock) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&path)?;
        Ok(Self {
            file: Mutex::new(file),
            clock,
            path,
        })
    }

    /// A new log file in `dir` (created owner-only when missing), named
    /// after the wall-clock time and the process id.
    pub fn in_dir(dir: impl AsRef<Path>, clock: SessionClock) -> io::Result<Self> {
        Self::in_dir_numbered(dir, clock, 0)
    }

    /// Like [`JsonlLog::in_dir`], for the `n`-th task of a process that
    /// runs several (`n > 0` adds `-n` to the name, so two tasks in the
    /// same second get files of their own).
    pub fn in_dir_numbered(dir: impl AsRef<Path>, clock: SessionClock, n: u32) -> io::Result<Self> {
        let dir = dir.as_ref();
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let name = if n == 0 {
            format!("{secs}-{}.jsonl", std::process::id())
        } else {
            format!("{secs}-{}-{n}.jsonl", std::process::id())
        };
        Self::create(dir.join(name), clock)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl EventLog for JsonlLog {
    fn event(&self, kind: &str, fields: Value) {
        let mut record = Map::new();
        record.insert(
            "t".to_owned(),
            Value::from((self.clock.now() * 10_000.0).round() / 10_000.0),
        );
        record.insert("type".to_owned(), Value::from(kind));
        match fields {
            Value::Object(map) => {
                for (k, v) in map {
                    if k != "t" && k != "type" {
                        record.insert(k, v);
                    }
                }
            }
            Value::Null => {}
            other => {
                record.insert("data".to_owned(), other);
            }
        }
        let mut line = Value::Object(record).to_string();
        line.push('\n');
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        // A log must never fail the run: write errors are dropped.
        let _ = file.write_all(line.as_bytes());
    }
}

/// Read a JSONL log back: one object per non-blank line. A torn last line
/// (the process died mid-write) is skipped; any other bad line is an error.
pub fn read_log(path: impl AsRef<Path>) -> io::Result<Vec<Value>> {
    let reader = BufReader::new(File::open(path)?);
    let lines: Vec<String> = reader.lines().collect::<Result<_, _>>()?;
    let last = lines.iter().rposition(|l| !l.trim().is_empty());
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(v) if v.is_object() => out.push(v),
            _ if Some(i) == last => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("line {}: not a JSON object", i + 1),
                ));
            }
        }
    }
    Ok(out)
}

/// One run read back from its log events.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSummary {
    /// The task, or the instant command's text.
    pub task: String,
    /// The run skipped the model (instant command or explicit commands).
    pub instant: bool,
    /// `None` when the log ends before the run did (the process died).
    pub status: Option<RunStatus>,
    pub summary: String,
    pub turns: u32,
    pub commands: u32,
    pub error: Option<String>,
    pub verified_p: Option<f64>,
    pub timings: Vec<ActionTiming>,
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn u32_field(v: &Value, key: &str) -> u32 {
    v.get(key)
        .and_then(Value::as_u64)
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

fn kind(v: &Value) -> Option<&str> {
    v.get("type").and_then(Value::as_str)
}

impl RunSummary {
    /// The last run in a session's events (a log holds one session, which
    /// may hold several runs): from the last [`kinds::RUN_START`] on.
    /// `None` when no run started.
    pub fn from_events(events: &[Value]) -> Option<Self> {
        let start = events
            .iter()
            .rposition(|e| kind(e) == Some(kinds::RUN_START))?;
        let run = events.get(start..)?;
        let first = run.first()?;
        let mut out = Self {
            task: str_field(first, "task").unwrap_or_default(),
            instant: first
                .get("instant")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            status: None,
            summary: String::new(),
            turns: 0,
            commands: 0,
            error: None,
            verified_p: None,
            timings: Self::timings(run),
        };
        if let Some(done) = run.iter().rev().find(|e| kind(e) == Some(kinds::RUN_DONE)) {
            out.status = done
                .get("status")
                .and_then(Value::as_str)
                .and_then(RunStatus::from_name);
            out.summary = str_field(done, "summary").unwrap_or_default();
            out.turns = u32_field(done, "turns");
            out.commands = u32_field(done, "commands");
            out.error = str_field(done, "error");
            out.verified_p = done.get("verified_p").and_then(Value::as_f64);
        }
        Some(out)
    }

    /// The [`kinds::TIMING`] rows among `events`.
    pub fn timings(events: &[Value]) -> Vec<ActionTiming> {
        events
            .iter()
            .filter(|e| kind(e) == Some(kinds::TIMING))
            .filter_map(ActionTiming::from_json)
            .collect()
    }

    /// `result: done after 2 turn(s), 3 command(s): summary`, or `None`
    /// when the run did not finish.
    pub fn outcome_line(&self) -> Option<String> {
        let status = self.status?;
        let mut line = format!(
            "result: {status} after {} turn(s), {} command(s)",
            self.turns, self.commands
        );
        if !self.summary.is_empty() {
            line.push_str(&format!(": {}", self.summary));
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn run_summary_reads_the_last_run() {
        let events = vec![
            json!({"type": kinds::RUN_START, "task": "a"}),
            json!({"type": kinds::RUN_DONE, "status": "error", "turns": 1, "commands": 0}),
            json!({"type": kinds::RUN_START, "task": "scroll down", "instant": true}),
            ActionTiming::at(0, 1, "scroll 1 1 0 360", 0.5).to_json(),
            json!({"type": kinds::RUN_DONE, "status": "done", "summary": "ok", "turns": 0,
                   "commands": 1, "error": null, "verified_p": null}),
        ];
        let mut events = events;
        if let Some(Value::Object(m)) = events.get_mut(3) {
            m.insert("type".into(), json!(kinds::TIMING));
        }
        let s = RunSummary::from_events(&events).expect("a run");
        assert_eq!(s.task, "scroll down");
        assert!(s.instant);
        assert_eq!(s.status, Some(RunStatus::Done));
        assert_eq!(s.commands, 1);
        assert_eq!(s.timings.len(), 1);
        assert_eq!(
            s.outcome_line().as_deref(),
            Some("result: done after 0 turn(s), 1 command(s): ok")
        );
        let unfinished = RunSummary::from_events(&events[..4]).expect("a run");
        assert_eq!(unfinished.status, None);
        assert_eq!(unfinished.outcome_line(), None);
        assert_eq!(RunSummary::from_events(&[json!({"type": "x"})]), None);
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "vsa-brain-log-{}-{name}-{:?}.jsonl",
            std::process::id(),
            SystemTime::now()
        ))
    }

    #[test]
    fn writes_one_object_per_line_with_t_and_type() {
        let path = temp("lines");
        let log = JsonlLog::create(&path, SessionClock::new()).expect("create");
        log.event("a", json!({ "x": 1, "type": "spoofed" }));
        log.event("b", json!([1, 2]));
        log.event("c", Value::Null);
        let events = read_log(&path).expect("read");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0]["type"], "a");
        assert_eq!(events[0]["x"], 1);
        assert_eq!(events[1]["data"], json!([1, 2]));
        assert_eq!(events[2]["type"], "c");
        assert!(events.iter().all(|e| e["t"].is_f64()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_torn_last_line_is_skipped_but_other_bad_lines_are_errors() {
        let path = temp("torn");
        fs::write(&path, "{\"type\":\"a\",\"t\":0.0}\n{\"type\":\"b\",\"t\"").expect("write");
        assert_eq!(read_log(&path).expect("read").len(), 1);
        fs::write(&path, "nope\n{\"type\":\"a\",\"t\":0.0}\n").expect("write");
        assert!(read_log(&path).is_err());
        let _ = fs::remove_file(&path);
    }
}
