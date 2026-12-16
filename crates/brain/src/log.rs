//! ローカルの JSONL イベントログ。1 行に 1 つの JSON オブジェクトで、どこにも送らない。
//!
//! 各行は `t`（セッション秒）、`type`、そのイベントのフィールドを持つ。
//! 入力したテキストとプランナーのコンテキストを記録するので、ログファイルと
//! そのフォルダは、所有者だけが読める権限で作る。[`kinds`] は、brain が
//! 書くすべてのイベントの type を名づける。[`RunSummary`] は、文字列リテラルなしで
//! 実行を読み戻す。

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use vsa_types::{EventLog, SessionClock};

use crate::result::RunStatus;
use crate::timing::ActionTiming;

/// brain が記録するすべてのイベントの `type`。
pub mod kinds {
    /// 実行が始まった。`task`、`mode`、`live`、`provider`、`space`、`effort`、`loop_check`。
    /// モデルを使わないコマンドでは、`instant: true` と `lines`。
    pub const RUN_START: &str = "run_start";
    /// 実行が終わった。`status`、`summary`、`turns`、`commands`、`error`、
    /// `verified_p`、`done_check_ms`。
    pub const RUN_DONE: &str = "run_done";
    /// プランナーのターンが始まった。`turn`、`frame_seq`、`frame_t`、`request_t`、
    /// `context`、`images`、`elements`。
    pub const TURN: &str = "turn";
    /// ターンの画面の指紋。`turn`、`digest`、`changed_cells`(前のターンの番号 -> 変わった
    /// マスの数)、`loop`(見つけたループ。`since_turn`、`lines`、`count`)、`effort`。
    pub const SCREEN: &str = "screen";
    /// プランナーのターンが終わった。`turn`、`commands`、`text`、`prose`、`ttft_ms`、
    /// `stopped`、`usage`(`input_tokens`、`output_tokens`、`cache_read_input_tokens`、
    /// `cache_creation_input_tokens`、`stop_reason`、`headers_ms`。報告のない項目は
    /// `null`)。
    pub const TURN_DONE: &str = "turn_done";
    /// タスクを受けたとき、モデルへの接続を先に開いた。`connect_ms`。直近に使った
    /// 接続があって省いたときは書かない。
    pub const WARM_UP: &str = "warm_up";
    /// 完結したコマンド行をキューに入れた。`turn`、`index`、`line`、`written`。
    pub const LINE: &str = "line";
    /// パーサーが行を却下した。`turn`、`raw`、`reason`。
    pub const REJECTED: &str = "rejected";
    /// `done` のあとの行を無視した。`turn`、`raw`。
    pub const AFTER_DONE: &str = "after_done";
    /// ターンごとのコマンド数の上限を超えた行を無視した。`turn`、`limit`。
    pub const OVER_LIMIT: &str = "over_limit";
    /// 返信がトークン上限に達し、終わっていない末尾を捨てた。
    /// `turn`、`tail`。
    pub const TRUNCATED: &str = "truncated";
    /// プロバイダが失敗した。`turn`、`error`。
    pub const PROVIDER_ERROR: &str = "provider_error";
    /// コマンドを実行した（またはシミュレートした）。`turn`、`index`、`line`、`written`、
    /// `verdict`、`risk`、`status`、`via`、`injected`、`events`、`clocks`。
    pub const COMMAND: &str = "command";
    /// gate がコマンドを拒否した。`turn`、`line`、`reason`。
    pub const DENIED: &str = "denied";
    /// live でない実行で、gate が尋ねたはずのコマンド。`turn`、`line`、
    /// `reason`。
    pub const WOULD_ASK: &str = "would_ask";
    /// 実行が stop された、またはユーザーが操作を取り戻したため、コマンドが
    /// 実行されなかった、または途中で打ち切られた。`turn`、`line`、`reason`。
    pub const SKIPPED: &str = "skipped";
    /// Guide モードが、操作する行を拒否した。`turn`、`line`。
    pub const GUIDE_REFUSED: &str = "guide_refused";
    /// Background モードが、システムのショートカットを拒否した。`turn`、`line`。
    pub const BACKGROUND_REFUSED: &str = "background_refused";
    /// 押されていたキーとボタンを離した。`events`。
    pub const RELEASED: &str = "released";
    /// ユーザーが操作を取り戻した。ループは、ユーザーが終えるのを待つ。
    pub const INTERRUPT: &str = "interrupt";
    /// 次の指示が来たので、区切りで実行を終えた。`turn`。
    pub const WRAP_UP: &str = "wrap_up";
    /// 実行が、ユーザーへの質問で終わった。`turn`、`said`。
    pub const ASKED: &str = "asked";
    /// `step_done` が、まだ完了していないと答えた。`turn`、`p`。
    pub const NOT_DONE: &str = "not_done";
    /// 確かめる前か確かめている間に割り込まれた `done` を、割り込みのあとに
    /// 確かめ直す。`turn`。
    pub const DONE_AFTER_INTERRUPT: &str = "done_after_interrupt";
    /// `done` の事前確認（最前面のアプリ）。`ok`、`reason`。
    pub const DONE_CHECK: &str = "done_check";
    /// `done` の確認が終わった。`turn`、`latency_ms`、`p`、`reused_frame`（そのターンの
    /// フレームと表を使った）、`cached`（同じ主張を同じ画面で確かめ済みで、答えを
    /// 使い回した）。
    pub const DONE_CHECK_TIMING: &str = "done_check_timing";
    /// 並行して走らせた `step_done` が答えた。`turn`、`p`。
    pub const EARLY_DONE_CHECK: &str = "early_done_check";
    /// Autonomy auto が、ルールなら尋ねるはずのコマンドの前で
    /// 一時停止した。`turn`、`line`、`reason`、`seconds`。
    pub const AUTO_PAUSE: &str = "auto_pause";
    /// 並行して走らせた `step_done` が実行を終わらせた。`turn`、`p`。
    pub const EARLY_DONE: &str = "early_done";
    /// decider が答えた。`backend`、`questions`、`answers`。
    pub const DECISION: &str = "decision";
    /// decider が失敗した、またはタイムアウトした。`questions`、`error`。
    pub const DECISION_ERROR: &str = "decision_error";
    /// 再計画の監視がターンを中断した。`p`。
    pub const NEEDS_REPLAN: &str = "needs_replan";
    /// キャプチャが失敗していて、画面が古すぎるため操作できない。`error`、
    /// `age_s`。
    pub const STALE_SCREEN: &str = "stale_screen";
    /// 実行の終わりに 1 つ。時間がどこへ行ったかの内訳(数字だけ。知らない値は `null`)。
    /// フィールドは [`crate::RunStats::to_json`]。
    pub const RUN_SUMMARY: &str = "run_summary";
    /// コマンド 1 つ分の時計（[`crate::ActionTiming::to_json`]）。
    /// 実行の終わりに書き出す。
    pub const TIMING: &str = "timing";
}

#[derive(Debug)]
pub struct JsonlLog {
    file: Mutex<File>,
    clock: SessionClock,
    path: PathBuf,
}

impl JsonlLog {
    /// `path` に追記する。なければ作成する（所有者だけが読める権限で）。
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

    /// `dir` の中に新しいログファイルを作る（なければ、所有者だけが読める権限で
    /// フォルダを作る）。名前は、実時間の時刻とプロセス id から付ける。
    pub fn in_dir(dir: impl AsRef<Path>, clock: SessionClock) -> io::Result<Self> {
        Self::in_dir_numbered(dir, clock, 0)
    }

    /// [`JsonlLog::in_dir`] と同じ。複数のタスクを実行するプロセスの、
    /// `n` 番目のタスク用（`n > 0` なら名前に `-n` を足すので、同じ秒に始まる
    /// 2 つのタスクが、それぞれ自分のファイルを持つ）。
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
        // ログのせいで実行が失敗してはならない。書き込みのエラーは捨てる。
        let _ = file.write_all(line.as_bytes());
    }
}

/// JSONL ログを読み戻す。空でない行ごとに 1 つのオブジェクト。最後の行が
/// 途中で切れていれば（書き込みの途中でプロセスが死んだ）飛ばす。ほかの不正な行はエラー。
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

/// ログのイベントから読み戻した、1 回の実行。
#[derive(Clone, Debug, PartialEq)]
pub struct RunSummary {
    /// タスク。即時コマンドならそのテキスト。
    pub task: String,
    /// 実行はモデルを使わなかった（即時コマンド、または明示的なコマンド）。
    pub instant: bool,
    /// 実行が終わる前にログが終わっている（プロセスが死んだ）ときは `None`。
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
    /// セッションのイベントのうち、最後の実行（ログには 1 つのセッションが入り、
    /// その中に複数の実行があってよい）。最後の [`kinds::RUN_START`] から先。
    /// 実行が 1 つも始まっていなければ `None`。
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

    /// `events` の中の [`kinds::TIMING`] の行。
    pub fn timings(events: &[Value]) -> Vec<ActionTiming> {
        events
            .iter()
            .filter(|e| kind(e) == Some(kinds::TIMING))
            .filter_map(ActionTiming::from_json)
            .collect()
    }

    /// `result: done after 2 turn(s), 3 command(s): summary`。実行が
    /// 終わっていなければ `None`。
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
