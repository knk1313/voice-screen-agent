//! A local JSONL event log: one JSON object per line, never sent anywhere.
//!
//! Each line carries `t` (session seconds), `type` and the event's fields.
//! Typed text and the planner's context are logged, so log files and their
//! folder are created owner-only.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use vsa_types::{EventLog, SessionClock};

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
        let name = format!("{secs}-{}.jsonl", std::process::id());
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
