//! 指示の記録と、`POST /v1/tasks` の本文。
//!
//! IDはこのサーバーが動いている間 `t_1`、`t_2`、…と数える。記録には、動いている指示と、直近
//! [`KEEP_FINISHED`] 件の結果を残す。「実行中の指示」は多くても1つ(置き換えられた指示は、まだ
//! 終わりかけのことがある)。ここはただのデータで、待つことと動かすことは HTTP の層と
//! [`crate::agent`] が受け持つ。

use std::collections::VecDeque;

use serde_json::{Value, json};
use vsa_runtime::{RunResult, RunStatus};
use vsa_types::text::escape_hidden;

use crate::errors::ApiError;
use crate::guards::check_text;

/// `GET /v1/tasks/{id}` のために覚えておく、終わった指示の数。
pub const KEEP_FINISHED: usize = 20;

/// 実行中に新しい指示が来たときの扱い。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IfBusy {
    /// `409 busy`。
    #[default]
    Reject,
    /// 実行中の指示に、追加の指示として文を渡す。
    Steer,
    /// 実行中の指示を止めてから、この指示を始める。
    Replace,
}

impl IfBusy {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "reject" => Some(Self::Reject),
            "steer" => Some(Self::Steer),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }
}

/// 確かめた `POST /v1/tasks` の本文。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRequest {
    pub text: String,
    pub wait: bool,
    pub if_busy: IfBusy,
}

/// `POST /v1/tasks` の本文を読んで確かめる。`text`(必須)、`wait`、`if_busy` を持つ JSON の
/// オブジェクト。ほかの項目は無視する。
pub fn parse_task_request(body: &[u8]) -> Result<TaskRequest, ApiError> {
    let v: Value = serde_json::from_slice(body)
        .map_err(|_| ApiError::invalid("本文がJSONとして読めません"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| ApiError::invalid("本文はJSONのオブジェクトにしてください"))?;
    let text = match obj.get("text") {
        Some(Value::String(s)) => check_text(s)?,
        Some(_) => return Err(ApiError::invalid("text は文字列にしてください")),
        None => return Err(ApiError::invalid("text がありません")),
    };
    let wait = match obj.get("wait") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(ApiError::invalid("wait は true か false にしてください")),
    };
    let if_busy = match obj.get("if_busy") {
        None | Some(Value::Null) => IfBusy::default(),
        Some(Value::String(s)) => IfBusy::parse(s).ok_or_else(|| {
            ApiError::invalid("if_busy は reject、steer、replace のどれかにしてください")
        })?,
        Some(_) => {
            return Err(ApiError::invalid(
                "if_busy は reject、steer、replace のどれかにしてください",
            ));
        }
    };
    Ok(TaskRequest {
        text,
        wait,
        if_busy,
    })
}

/// 指示の終わり方。そのまま見せられる形(モデルから来た文字は置き換え済み)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub status: &'static str,
    pub summary: String,
    pub error: Option<String>,
    pub turns: u32,
    pub commands: u32,
}

impl Outcome {
    pub fn from_result(r: &RunResult) -> Self {
        Self {
            status: r.status.name(),
            summary: escape_hidden(&r.summary),
            error: r.error.as_deref().map(escape_hidden),
            turns: r.turns,
            commands: r.commands,
        }
    }

    /// 動かなかった指示(待っている間に止められたか、先にサーバーが終わった)。
    pub fn not_run(status: RunStatus, error: &str) -> Self {
        Self {
            status: status.name(),
            summary: String::new(),
            error: Some(error.to_owned()),
            turns: 0,
            commands: 0,
        }
    }
}

/// 1つの指示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub id: String,
    pub text: String,
    pub started_at: String,
    /// 結果と終わった時刻。動いている間は `None`。
    pub finished: Option<(Outcome, String)>,
}

impl Record {
    /// `GET /v1/tasks/{id}`、`wait: true`、`result` のイベントの形。
    pub fn json(&self) -> Value {
        match &self.finished {
            Some((o, _)) => json!({
                "id": self.id,
                "state": "finished",
                "status": o.status,
                "summary": o.summary,
                "error": o.error,
                "turns": o.turns,
                "commands": o.commands,
            }),
            None => json!({
                "id": self.id,
                "state": "running",
                "status": null,
                "summary": null,
                "error": null,
                "turns": null,
                "commands": null,
            }),
        }
    }

    /// `GET /v1/status` の `last`。
    pub fn last_json(&self) -> Option<Value> {
        let (o, at) = self.finished.as_ref()?;
        Some(json!({
            "id": self.id,
            "status": o.status,
            "summary": o.summary,
            "error": o.error,
            "turns": o.turns,
            "commands": o.commands,
            "finished_at": at,
        }))
    }

    /// `GET /v1/status` の `task`。
    pub fn running_json(&self, detail: &str) -> Value {
        json!({
            "id": self.id,
            "text": escape_hidden(&self.text),
            "started_at": self.started_at,
            "detail": detail,
        })
    }
}

/// 動いている指示と、直近の結果。
#[derive(Debug, Default)]
pub struct Registry {
    next: u64,
    records: VecDeque<Record>,
    running: Option<String>,
    last: Option<String>,
}

impl Registry {
    /// いま始まる指示を記録する。それが実行中の指示になる。
    pub fn begin(&mut self, text: &str, now: &str) -> String {
        self.next += 1;
        let id = format!("t_{}", self.next);
        self.records.push_back(Record {
            id: id.clone(),
            text: text.to_owned(),
            started_at: now.to_owned(),
            finished: None,
        });
        self.running = Some(id.clone());
        self.prune();
        id
    }

    /// 実行中の指示のID。
    pub fn running_id(&self) -> Option<&str> {
        self.running.as_deref()
    }

    pub fn running(&self) -> Option<&Record> {
        self.running.as_deref().and_then(|id| self.get(id))
    }

    /// `id` の終わり方を記録する。知らないIDや終わったIDは無視する。
    pub fn finish(&mut self, id: &str, outcome: Outcome, now: &str) -> Option<&Record> {
        let pos = self
            .records
            .iter()
            .position(|r| r.id == id && r.finished.is_none())?;
        if self.running.as_deref() == Some(id) {
            self.running = None;
        }
        self.last = Some(id.to_owned());
        if let Some(r) = self.records.get_mut(pos) {
            r.finished = Some((outcome, now.to_owned()));
        }
        self.prune();
        self.get(id)
    }

    pub fn get(&self, id: &str) -> Option<&Record> {
        self.records.iter().find(|r| r.id == id)
    }

    /// 最後に終わった指示。
    pub fn last(&self) -> Option<&Record> {
        self.last.as_deref().and_then(|id| self.get(id))
    }

    /// まだ終わっていない指示のID(実行中の指示と、終わりかけの置き換えられた指示)。
    pub fn in_flight(&self) -> Vec<String> {
        self.records
            .iter()
            .filter(|r| r.finished.is_none())
            .map(|r| r.id.clone())
            .collect()
    }

    /// [`KEEP_FINISHED`] 件を超えた古い結果を忘れる。
    fn prune(&mut self) {
        let mut finished = self.records.iter().filter(|r| r.finished.is_some()).count();
        while finished > KEEP_FINISHED {
            match self.records.iter().position(|r| r.finished.is_some()) {
                Some(pos) => {
                    self.records.remove(pos);
                    finished -= 1;
                }
                None => break,
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.records.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(n: u32) -> Outcome {
        Outcome {
            status: "done",
            summary: format!("ok {n}"),
            error: None,
            turns: n,
            commands: n,
        }
    }

    #[test]
    fn bodies_parse_with_defaults_and_bad_shapes_are_invalid() {
        let r = parse_task_request(br#"{"text":" hi "}"#).expect("ok");
        assert_eq!(
            r,
            TaskRequest {
                text: "hi".into(),
                wait: false,
                if_busy: IfBusy::Reject
            }
        );
        let r = parse_task_request(br#"{"text":"x","wait":true,"if_busy":"steer","extra":1}"#)
            .expect("ok");
        assert!(r.wait);
        assert_eq!(r.if_busy, IfBusy::Steer);
        assert_eq!(
            parse_task_request(br#"{"text":"x","if_busy":"replace"}"#)
                .expect("ok")
                .if_busy,
            IfBusy::Replace
        );
        for bad in [
            &b""[..],
            b"not json",
            b"[]",
            b"\"text\"",
            br#"{}"#,
            br#"{"text":1}"#,
            br#"{"text":"   "}"#,
            br#"{"text":"x","wait":"yes"}"#,
            br#"{"text":"x","if_busy":"queue"}"#,
            br#"{"text":"x","if_busy":1}"#,
        ] {
            let e = parse_task_request(bad).expect_err("invalid");
            assert_eq!(e.status().as_u16(), 422, "{}", String::from_utf8_lossy(bad));
        }
        let long = format!("{{\"text\":\"{}\"}}", "a".repeat(4001));
        assert_eq!(
            parse_task_request(long.as_bytes())
                .expect_err("long")
                .status()
                .as_u16(),
            422
        );
    }

    #[test]
    fn ids_count_up_and_the_running_task_is_tracked() {
        let mut r = Registry::default();
        let a = r.begin("one", "t0");
        assert_eq!(a, "t_1");
        assert_eq!(r.running_id(), Some("t_1"));
        assert_eq!(
            r.get("t_1").map(Record::json).expect("known")["state"],
            "running"
        );
        let rec = r.finish("t_1", done(1), "t1").expect("finished");
        assert_eq!(rec.json()["status"], "done");
        assert_eq!(r.running_id(), None);
        assert_eq!(
            r.last().and_then(Record::last_json).expect("last")["finished_at"],
            "t1"
        );
        assert_eq!(r.begin("two", "t2"), "t_2");
        assert!(r.get("t_9").is_none());
        // 2回目の終了は無視する。
        assert!(r.finish("t_1", done(9), "t9").is_none());
    }

    #[test]
    fn a_replaced_task_finishing_late_does_not_clear_the_new_one() {
        let mut r = Registry::default();
        let old = r.begin("old", "t0");
        let new = r.begin("new", "t1");
        assert_eq!(r.in_flight(), vec![old.clone(), new.clone()]);
        r.finish(&old, Outcome::not_run(RunStatus::Stopped, "replaced"), "t2");
        assert_eq!(r.running_id(), Some(new.as_str()));
        assert_eq!(r.in_flight(), vec![new]);
    }

    #[test]
    fn only_the_last_20_results_are_kept() {
        let mut r = Registry::default();
        for i in 0..25 {
            let id = r.begin("x", "t");
            r.finish(&id, done(i), "t");
        }
        let id = r.begin("running", "t");
        assert_eq!(r.len(), KEEP_FINISHED + 1);
        assert!(r.get("t_5").is_none());
        assert!(r.get("t_6").is_some());
        assert!(r.get(&id).is_some(), "the running task is never dropped");
    }

    #[test]
    fn text_from_the_model_is_escaped() {
        let mut res = RunResult::failed("bad\u{1b}[2J");
        res.summary = "hi\u{202e}".into();
        let o = Outcome::from_result(&res);
        assert_eq!(o.status, "error");
        assert_eq!(o.summary, "hi\\u{202e}");
        assert_eq!(o.error.as_deref(), Some("bad\\u{1b}[2J"));
        let rec = Record {
            id: "t_1".into(),
            text: "a\u{7}".into(),
            started_at: "s".into(),
            finished: None,
        };
        assert_eq!(rec.running_json("d")["text"], "a\\u{7}");
    }
}
