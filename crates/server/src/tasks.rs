//! 指示の記録と、`POST /v1/tasks` の本文。
//!
//! IDはこのサーバーが動いている間 `t_1`、`t_2`、…と数える。記録には、まだ終わっていない指示
//! (実行中の `cur` と、順番待ちの `queued` は多くても1件ずつ。置き換えられて終わりかけの指示も
//! ある)と、直近 [`KEEP_FINISHED`] 件の結果を残す。重複の判定(`request_id` と同じ文)と、
//! 次の指示に渡す前の指示([`Registry::earlier`])もここで決める。ここはただのデータで、
//! 待つことと動かすことは HTTP の層と [`crate::agent`] が受け持つ。

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;
use vsa_runtime::{Earlier, EarlierEnd, RunResult, RunStatus};
use vsa_types::text::escape_hidden;

use crate::errors::ApiError;
use crate::guards::check_text;

/// `GET /v1/tasks/{id}` のために覚えておく、終わった指示の数。
pub const KEEP_FINISHED: usize = 20;
/// 覚えておく `request_id` の数。
pub const KEEP_REQUEST_IDS: usize = 20;
/// 同じ文を、キーの二度押しとみなす間隔。
pub const DOUBLE_PRESS: Duration = Duration::from_millis(1500);
/// `request_id` の長さの上限。
pub const MAX_REQUEST_ID: usize = 64;

/// 実行中に新しい指示が来たときの扱い。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IfBusy {
    /// 前の指示を区切りで終わらせ(2.0秒で止める)、終わってから始める。`steer` もこれになる。
    #[default]
    Follow,
    /// 前の指示を待たずに止め、終わってから始める。
    Replace,
    /// `409 busy`。
    Reject,
}

impl IfBusy {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "follow" | "steer" => Some(Self::Follow),
            "replace" => Some(Self::Replace),
            "reject" => Some(Self::Reject),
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
    pub request_id: Option<String>,
    /// つけっぱなしのマイクが拾った文。指示かどうかを確かめてから受ける。
    pub heard: bool,
}

const IF_BUSY_VALUES: &str = "if_busy が follow、replace、reject、steer のどれでもない";

/// `POST /v1/tasks` の本文を読んで確かめる。`text`(必須)、`wait`、`if_busy`、`request_id`、
/// `heard` を持つ JSON のオブジェクト。ほかの項目は無視する。
pub fn parse_task_request(body: &[u8]) -> Result<TaskRequest, ApiError> {
    let v: Value =
        serde_json::from_slice(body).map_err(|_| ApiError::invalid("本文がJSONとして読めない"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| ApiError::invalid("本文がJSONのオブジェクトではない"))?;
    let text = match obj.get("text") {
        Some(Value::String(s)) => check_text(s)?,
        Some(_) => return Err(ApiError::invalid("text が文字列ではない")),
        None => return Err(ApiError::invalid("text がない")),
    };
    let wait = match obj.get("wait") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(ApiError::invalid("wait が true でも false でもない")),
    };
    let heard = match obj.get("heard") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(ApiError::invalid("heard が true でも false でもない")),
    };
    let if_busy = match obj.get("if_busy") {
        None | Some(Value::Null) => IfBusy::default(),
        Some(Value::String(s)) => {
            IfBusy::parse(s).ok_or_else(|| ApiError::invalid(IF_BUSY_VALUES))?
        }
        Some(_) => return Err(ApiError::invalid(IF_BUSY_VALUES)),
    };
    let request_id = match obj.get("request_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if valid_request_id(s) => Some(s.clone()),
        Some(_) => {
            return Err(ApiError::invalid(
                "request_id は英数字と - と _ で64文字までにする",
            ));
        }
    };
    Ok(TaskRequest {
        text,
        wait,
        if_busy,
        request_id,
        heard,
    })
}

fn valid_request_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_REQUEST_ID
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 比べる形の文。前後の空白を除き、続く空白を1つにする。
pub fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 指示にせず、`POST /v1/stop` と同じ処理をする文。
const STOP_WORDS: [&str; 9] = [
    "止めて",
    "とめて",
    "やめて",
    "ストップ",
    "停止",
    "中止",
    "キャンセル",
    "stop",
    "cancel",
];

/// 文が停止の言葉か。末尾の句点、ピリオド、感嘆符(全角と半角)を除き、英字を小文字にして比べる。
pub fn is_stop_word(text: &str) -> bool {
    let t = normalize(text);
    let t = t
        .trim_end_matches(['。', '.', '．', '!', '！', ' '])
        .to_ascii_lowercase();
    STOP_WORDS.contains(&t.as_str())
}

/// 話し言葉の停止で、止める意味を持つ部分。
const SPOKEN_STOPS: [&str; 18] = [
    "止めて",
    "とめて",
    "やめて",
    "止まって",
    "とまって",
    "待って",
    "まって",
    "ストップして",
    "ストップ",
    "停止して",
    "停止",
    "中止して",
    "中止",
    "キャンセルして",
    "キャンセル",
    "stopit",
    "stop",
    "cancel",
];

/// 話し言葉の停止の前後に付く、それだけでは止める意味を持たない部分。
const SPOKEN_AROUND: [&str; 16] = [
    "えーっと",
    "えっと",
    "えーと",
    "あの",
    "あっ",
    "あ",
    "ちょっと",
    "もう",
    "一旦",
    "いったん",
    "ください",
    "下さい",
    "くれ",
    "よ",
    "ね",
    "please",
];

/// 音声入力で届く停止の言い方か(「止めてください。」「えっと、ストップ、ストップ！」)。
/// 文のすべてが [`SPOKEN_STOPS`] と [`SPOKEN_AROUND`] だけでできているときに限る。「動画を
/// 止めて」や「止めてから保存して」は指示である。何も動いていないときの「止めてください」は
/// 画面への指示でありうるので、呼び出し側は指示が動いているときだけこれを使う。
pub fn is_spoken_stop(text: &str) -> bool {
    let t: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && !"、。，．,.!！?？…".contains(*c))
        .collect::<String>()
        .to_ascii_lowercase();
    let mut rest = t.as_str();
    let mut stops = false;
    while !rest.is_empty() {
        // 長いものから当てる(「ストップして」を「ストップ」と読まない)。
        let hit = SPOKEN_STOPS
            .iter()
            .map(|w| (*w, true))
            .chain(SPOKEN_AROUND.iter().map(|w| (*w, false)))
            .filter(|(w, _)| rest.starts_with(w))
            .max_by_key(|(w, _)| w.len());
        let Some((word, is_stop)) = hit else {
            return false;
        };
        stops |= is_stop;
        rest = &rest[word.len()..];
    }
    stops
}

/// 止めた理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopCause {
    /// 利用者(`POST /v1/stop`、停止の言葉、サーバーの終了)。
    User,
    /// 次の指示(`replace`、`follow` の猶予切れ、順番待ちの置き換え)。
    Next,
}

impl StopCause {
    /// 結果の `stopped_by` の値。
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Next => "next",
        }
    }

    /// ランタイムに渡す停止の理由。
    pub fn reason(self) -> &'static str {
        match self {
            Self::User => "stopped",
            Self::Next => "superseded",
        }
    }
}

/// 指示の終わり方。見せる項目は置き換え済み(モデルから来た文字を `escape_hidden` に通した)。
/// 次の指示に渡す項目は生のまま持つ(プロンプトで引用符に収める)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub status: &'static str,
    pub summary: String,
    pub error: Option<String>,
    pub turns: u32,
    pub commands: u32,
    /// モデルが書いた要約(生)。
    pub raw_summary: String,
    /// 止められる前に書いた `done` の要約(生)。
    pub claimed_done: Option<String>,
    /// 最後に確定した行(生)。
    pub recent: Vec<String>,
}

impl Outcome {
    pub fn from_result(r: &RunResult) -> Self {
        Self {
            status: r.status.name(),
            summary: escape_hidden(&r.summary),
            error: r.error.as_deref().map(escape_hidden),
            turns: r.turns,
            commands: r.commands,
            raw_summary: r.summary.clone(),
            claimed_done: r.claimed_done.clone(),
            recent: r.recent.clone(),
        }
    }

    /// 動かなかった指示(始まる前に止められたか、起動に失敗した)。
    pub fn not_run(status: RunStatus, error: &str) -> Self {
        Self {
            status: status.name(),
            summary: String::new(),
            error: Some(error.to_owned()),
            turns: 0,
            commands: 0,
            raw_summary: String::new(),
            claimed_done: None,
            recent: Vec::new(),
        }
    }
}

/// 指示の段階。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// 前の指示が終わるのを待っている。
    Queued,
    /// 動いている(ランタイムの起動中も含む)。
    Running,
    Finished,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Finished => "finished",
        }
    }
}

/// 1つの指示。
#[derive(Clone, Debug)]
pub struct Record {
    pub id: String,
    pub text: String,
    /// 比べる形の文([`normalize`])。
    pub norm: String,
    pub request_id: Option<String>,
    /// 受けた時刻(表示用)。
    pub started_at: String,
    pub phase: Phase,
    /// この指示が引き継ぐ指示。
    pub replaces: Option<String>,
    /// この指示を引き継いだ(置き換えた)指示。
    pub replaced_by: Option<String>,
    pub stop_cause: Option<StopCause>,
    /// ランタイムで実際に動いた。動いた指示だけが `last` になり、前の指示として結末を渡す。
    pub ran: bool,
    /// モデルを呼ばない即時コマンド(前の指示として渡さない)。
    pub instant: bool,
    /// 聞こえてきた文から作った指示。始まる前に次が聞こえたら、つなげる。
    pub heard: bool,
    /// 結果と終わった時刻。終わるまでは `None`。
    pub finished: Option<(Outcome, String)>,
    pub finished_at: Option<Instant>,
}

impl Record {
    /// `GET /v1/tasks/{id}`、`wait: true`、`result` のイベントの形。
    pub fn json(&self) -> Value {
        let (status, summary, error, turns, commands) = match &self.finished {
            Some((o, _)) => (
                json!(o.status),
                json!(o.summary),
                json!(o.error),
                json!(o.turns),
                json!(o.commands),
            ),
            None => (
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
            ),
        };
        json!({
            "id": self.id,
            "state": self.phase.name(),
            "status": status,
            "summary": summary,
            "error": error,
            "turns": turns,
            "commands": commands,
            "replaces": self.replaces,
            "replaced_by": self.replaced_by,
            "stopped_by": self.stopped_by(),
        })
    }

    /// `stopped` で終わった指示を止めたもの(`user` か `next`)。ほかは `None`。
    pub fn stopped_by(&self) -> Option<&'static str> {
        match &self.finished {
            Some((o, _)) if o.status == RunStatus::Stopped.name() => {
                self.stop_cause.map(StopCause::name)
            }
            _ => None,
        }
    }

    /// `POST /v1/tasks` の `202` の本文。
    pub fn accepted_json(&self, disposition: &str) -> Value {
        json!({
            "id": self.id,
            "state": self.phase.name(),
            "disposition": disposition,
            "replaces": self.replaces,
        })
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

    /// `GET /v1/status` の `next`。
    pub fn next_json(&self) -> Value {
        json!({ "id": self.id, "text": escape_hidden(&self.text) })
    }

    /// 次の指示のプランナーに渡す形。終わっていない指示と即時コマンドは `None`。
    pub fn earlier(&self, now: Instant) -> Option<Earlier> {
        let (o, _) = self.finished.as_ref()?;
        if self.instant {
            return None;
        }
        let age = now.saturating_duration_since(self.finished_at?);
        let status = RunStatus::from_name(o.status).unwrap_or(RunStatus::Error);
        let end = if !self.ran {
            if self.stop_cause == Some(StopCause::User) {
                EarlierEnd::CancelledByUser
            } else {
                EarlierEnd::NotStarted
            }
        } else {
            match status {
                RunStatus::Done => EarlierEnd::Done,
                RunStatus::Unverified => EarlierEnd::Unverified,
                RunStatus::Asked => EarlierEnd::Asked,
                RunStatus::Stopped if self.stop_cause == Some(StopCause::Next) => {
                    EarlierEnd::CutOff
                }
                RunStatus::Stopped => EarlierEnd::StoppedByUser,
                other => EarlierEnd::Failed(other),
            }
        };
        let summary = match end {
            EarlierEnd::Done | EarlierEnd::Unverified | EarlierEnd::Asked => {
                Some(o.raw_summary.clone())
            }
            EarlierEnd::CutOff | EarlierEnd::StoppedByUser | EarlierEnd::Failed(_) => {
                o.claimed_done.clone()
            }
            EarlierEnd::NotStarted | EarlierEnd::CancelledByUser => None,
        };
        Some(Earlier {
            text: self.text.clone(),
            age,
            end,
            summary,
            commands: o.commands,
            ran: o.recent.clone(),
        })
    }
}

/// 覚えている `request_id` が指すもの。
#[derive(Clone, Debug, PartialEq)]
pub enum Remembered {
    /// この指示を作った(または重複として当たった)。
    Task(String),
    /// 停止の言葉だった。そのときの応答。
    Stop(Value),
}

/// 指示の記録。
#[derive(Debug, Default)]
pub struct Registry {
    next: u64,
    records: VecDeque<Record>,
    /// 実行中(ランタイムの起動中と、区切りで終わりかけのときも含む)の指示。
    cur: Option<String>,
    /// 順番待ちの指示(多くても1件)。
    queued: Option<String>,
    last: Option<String>,
    ids: VecDeque<(String, Remembered)>,
    /// 最後に受けた指示の、比べる形の文、時刻、ID。
    last_received: Option<(String, Instant, String)>,
}

impl Registry {
    /// 指示を記録する。`cur` と `queued` は呼び出し側が決める。
    pub fn add(
        &mut self,
        text: &str,
        request_id: Option<&str>,
        phase: Phase,
        replaces: Option<String>,
        now: Instant,
        at: &str,
    ) -> String {
        self.next += 1;
        let id = format!("t_{}", self.next);
        let norm = normalize(text);
        self.records.push_back(Record {
            id: id.clone(),
            text: text.to_owned(),
            norm: norm.clone(),
            request_id: request_id.map(str::to_owned),
            started_at: at.to_owned(),
            phase,
            replaces,
            replaced_by: None,
            stop_cause: None,
            ran: false,
            instant: false,
            heard: false,
            finished: None,
            finished_at: None,
        });
        self.last_received = Some((norm, now, id.clone()));
        if let Some(rid) = request_id {
            self.remember(rid, Remembered::Task(id.clone()));
        }
        self.prune();
        id
    }

    /// 実行中の指示のID。
    pub fn cur(&self) -> Option<&str> {
        self.cur.as_deref()
    }

    pub fn set_cur(&mut self, id: Option<String>) {
        self.cur = id;
    }

    /// 順番待ちの指示のID。
    pub fn queued(&self) -> Option<&str> {
        self.queued.as_deref()
    }

    /// 順番待ちの指示の記録。
    pub fn waiting(&self) -> Option<&Record> {
        self.queued.as_deref().and_then(|id| self.get(id))
    }

    pub fn set_queued(&mut self, id: Option<String>) {
        self.queued = id;
    }

    pub fn take_queued(&mut self) -> Option<String> {
        self.queued.take()
    }

    pub fn running(&self) -> Option<&Record> {
        self.cur.as_deref().and_then(|id| self.get(id))
    }

    /// `id` の終わり方を記録する。知らないIDや終わったIDは無視する。実行中の指示なら、
    /// 順番待ちの指示が次の実行中の指示になる。
    pub fn finish(
        &mut self,
        id: &str,
        outcome: Outcome,
        at: &str,
        now: Instant,
    ) -> Option<&Record> {
        let r = self
            .records
            .iter_mut()
            .find(|r| r.id == id && r.finished.is_none())?;
        r.finished = Some((outcome, at.to_owned()));
        r.finished_at = Some(now);
        r.phase = Phase::Finished;
        let ran = r.ran;
        if self.cur.as_deref() == Some(id) {
            self.cur = self.queued.take();
        }
        if self.queued.as_deref() == Some(id) {
            self.queued = None;
        }
        if ran {
            self.last = Some(id.to_owned());
        }
        self.prune();
        self.get(id)
    }

    pub fn get(&self, id: &str) -> Option<&Record> {
        self.records.iter().find(|r| r.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Record> {
        self.records.iter_mut().find(|r| r.id == id)
    }

    /// 最後に終わった、実際に動いた指示。
    pub fn last(&self) -> Option<&Record> {
        self.last.as_deref().and_then(|id| self.get(id))
    }

    /// `request_id` を覚える(新しい [`KEEP_REQUEST_IDS`] 件まで)。
    pub fn remember(&mut self, request_id: &str, what: Remembered) {
        self.ids.retain(|(r, _)| r != request_id);
        self.ids.push_back((request_id.to_owned(), what));
        while self.ids.len() > KEEP_REQUEST_IDS {
            self.ids.pop_front();
        }
    }

    pub fn recall(&self, request_id: &str) -> Option<&Remembered> {
        self.ids
            .iter()
            .find(|(r, _)| r == request_id)
            .map(|(_, w)| w)
    }

    /// 起動できなかった指示を、送り直せば始められるようにする(重複とみなさない)。
    pub fn forget_request(&mut self, id: &str) {
        self.ids
            .retain(|(_, w)| !matches!(w, Remembered::Task(t) if t == id));
        if self.last_received.as_ref().is_some_and(|(_, _, t)| t == id) {
            self.last_received = None;
        }
    }

    /// 文で見た重複。実行中か順番待ちの指示と同じ文(止めている指示は除く)、または
    /// `request_id` のないリクエストで、最後に受けた指示と同じ文で [`DOUBLE_PRESS`] 以内。
    /// `request_id` があれば再送はそれで見分けるので、続けて送った同じ文は別の指示とする。
    pub fn duplicate_of(&self, norm: &str, now: Instant, has_request_id: bool) -> Option<String> {
        for id in [self.cur.as_deref(), self.queued.as_deref()]
            .into_iter()
            .flatten()
        {
            if self
                .get(id)
                .is_some_and(|r| r.norm == norm && r.stop_cause.is_none())
            {
                return Some(id.to_owned());
            }
        }
        if has_request_id {
            return None;
        }
        match &self.last_received {
            Some((n, at, id))
                if n == norm && now.saturating_duration_since(*at) <= DOUBLE_PRESS =>
            {
                Some(id.clone())
            }
            _ => None,
        }
    }

    /// 利用者が止めた。止める前に受けた文は、二度押しの相手にしない(止めたあとの同じ文は、
    /// わざと頼み直したもの)。
    pub fn forget_last_received(&mut self) {
        self.last_received = None;
    }

    /// `id` を指す `replaced_by` を消す(始まる前に利用者が止めた指示は、何も置き換えていない)。
    pub fn unlink_replaced_by(&mut self, id: &str) {
        for r in &mut self.records {
            if r.replaced_by.as_deref() == Some(id) {
                r.replaced_by = None;
            }
        }
    }

    /// 次の指示に渡す前の指示。受けた順(古い順)。終わった順にすると、始まる前に止めた
    /// 指示が、先に受けた指示より前に並ぶ。数と時間の上限はブレインが当てる。
    pub fn earlier(&self, now: Instant) -> Vec<Earlier> {
        self.records.iter().filter_map(|r| r.earlier(now)).collect()
    }

    /// まだ終わっていない指示のID。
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

/// 判定するまでもなく短い、聞こえてきた文(「うん」「はい」)。
pub fn too_short_to_be_heard(text: &str) -> bool {
    text.chars().filter(|c| c.is_alphanumeric()).count() < 3
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(n: u32) -> Outcome {
        Outcome {
            status: "done",
            summary: format!("ok {n}"),
            raw_summary: format!("ok {n}"),
            error: None,
            turns: n,
            commands: n,
            claimed_done: None,
            recent: Vec::new(),
        }
    }

    fn begin(r: &mut Registry, text: &str, now: Instant) -> String {
        let id = r.add(text, None, Phase::Running, None, now, "t");
        r.set_cur(Some(id.clone()));
        if let Some(rec) = r.get_mut(&id) {
            rec.ran = true;
        }
        id
    }

    #[test]
    fn bodies_parse_with_defaults_and_bad_shapes_are_invalid() {
        let r = parse_task_request(br#"{"text":" hi "}"#).expect("ok");
        assert_eq!(
            r,
            TaskRequest {
                text: "hi".into(),
                wait: false,
                if_busy: IfBusy::Follow,
                request_id: None,
                heard: false,
            }
        );
        let r = parse_task_request(
            br#"{"text":"x","wait":true,"if_busy":"replace","request_id":"A-1_b","extra":1}"#,
        )
        .expect("ok");
        assert!(r.wait);
        assert_eq!(r.if_busy, IfBusy::Replace);
        assert_eq!(r.request_id.as_deref(), Some("A-1_b"));
        for (v, want) in [
            ("steer", IfBusy::Follow),
            ("follow", IfBusy::Follow),
            ("reject", IfBusy::Reject),
        ] {
            let body = format!(r#"{{"text":"x","if_busy":"{v}"}}"#);
            assert_eq!(
                parse_task_request(body.as_bytes()).expect("ok").if_busy,
                want
            );
        }
        let long_id = format!(r#"{{"text":"x","request_id":"{}"}}"#, "a".repeat(65));
        for bad in [
            &b""[..],
            b"not json",
            b"[]",
            b"\"text\"",
            br#"{}"#,
            br#"{"text":1}"#,
            br#"{"text":"   "}"#,
            br#"{"text":"x","wait":"yes"}"#,
            br#"{"text":"x","heard":1}"#,
            br#"{"text":"x","if_busy":"queue"}"#,
            br#"{"text":"x","if_busy":1}"#,
            br#"{"text":"x","request_id":""}"#,
            br#"{"text":"x","request_id":"a b"}"#,
            br#"{"text":"x","request_id":7}"#,
            long_id.as_bytes(),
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
    fn stop_words_ignore_trailing_marks_and_case() {
        for w in [
            "止めて",
            "止めて。",
            "とめて！",
            "やめて!",
            "ストップ",
            "停止",
            "中止。",
            "キャンセル",
            "stop",
            "Stop.",
            " STOP! ",
            "cancel",
            "Cancel．",
        ] {
            assert!(is_stop_word(w), "{w}");
        }
        for w in [
            "止めてから保存して",
            "stop the music",
            "保存",
            "",
            "stopper",
        ] {
            assert!(!is_stop_word(w), "{w}");
        }
        assert_eq!(normalize("  a \n b\t c "), "a b c");
    }

    #[test]
    fn spoken_stops_are_understood_but_instructions_that_contain_them_are_not() {
        for w in [
            "止めてください。",
            "止めて下さい",
            "とめてくれ！",
            "ストップして",
            "ストップ、ストップ！",
            "止まって。",
            "もうやめて。",
            "えっと、止めて。",
            "あ、ちょっと待って！",
            "待って、止めて。",
            "停止してください。",
            "中止してください",
            "キャンセルして。",
            "一旦止めて",
            "停止、停止！",
            "いったん停止。",
            "ちょっと中止",
            "えっと、キャンセル。",
            "キャンセル、キャンセル！",
            "Please stop.",
            "Stop, stop!",
            "stop it",
        ] {
            assert!(is_spoken_stop(w), "{w}");
        }
        for w in STOP_WORDS {
            let said = format!("えっと、{w}、{w}！");
            assert!(is_spoken_stop(&said), "{said}");
        }
        for w in [
            "",
            "。",
            "えっと",
            "ください",
            "please",
            "動画を止めて",
            "予約をキャンセルして",
            "止めてから保存して",
            "やめておいて",
            "待っているメールに返信して",
            "停止してから再起動して",
            "一時停止",
            "会議を中止",
            "キャンセル待ち",
            "stop the music",
            "stopit now",
        ] {
            assert!(!is_spoken_stop(w), "{w}");
        }
    }

    #[test]
    fn ids_count_up_and_the_running_task_is_tracked() {
        let now = Instant::now();
        let mut r = Registry::default();
        let a = begin(&mut r, "one", now);
        assert_eq!(a, "t_1");
        assert_eq!(r.cur(), Some("t_1"));
        assert_eq!(
            r.get("t_1").map(Record::json).expect("known")["state"],
            "running"
        );
        let rec = r.finish("t_1", done(1), "t1", now).expect("finished");
        assert_eq!(rec.json()["status"], "done");
        assert_eq!(rec.json()["replaced_by"], Value::Null);
        assert_eq!(rec.json()["stopped_by"], Value::Null);
        assert_eq!(r.cur(), None);
        assert_eq!(
            r.last().and_then(Record::last_json).expect("last")["finished_at"],
            "t1"
        );
        assert_eq!(begin(&mut r, "two", now), "t_2");
        assert!(r.get("t_9").is_none());
        assert!(r.finish("t_1", done(9), "t9", now).is_none(), "ignored");
    }

    #[test]
    fn the_queued_task_becomes_current_and_unrun_tasks_never_become_last() {
        let now = Instant::now();
        let mut r = Registry::default();
        let a = begin(&mut r, "a", now);
        let b = r.add("b", None, Phase::Queued, Some(a.clone()), now, "t");
        r.set_queued(Some(b.clone()));
        assert_eq!(r.in_flight(), vec![a.clone(), b.clone()]);
        r.finish(&a, done(1), "t", now);
        assert_eq!(r.cur(), Some(b.as_str()));
        assert_eq!(r.queued(), None);
        // 始まらなかった指示は `last` にならない(指摘15)。
        r.finish(
            &b,
            Outcome::not_run(RunStatus::Stopped, "始まる前に止めました"),
            "t",
            now,
        );
        assert_eq!(r.last().map(|x| x.id.as_str()), Some(a.as_str()));
    }

    #[test]
    fn duplicates_by_request_id_by_running_text_and_by_a_double_press() {
        let t0 = Instant::now();
        let mut r = Registry::default();
        let a = r.add("明日 14時", Some("k1"), Phase::Running, None, t0, "t");
        r.set_cur(Some(a.clone()));
        assert_eq!(r.recall("k1"), Some(&Remembered::Task(a.clone())));
        assert_eq!(
            r.duplicate_of("明日 14時", t0 + Duration::from_secs(60), true),
            Some(a.clone())
        );
        r.finish(&a, done(1), "t", t0);
        assert_eq!(
            r.duplicate_of("明日 14時", t0 + Duration::from_millis(1500), false),
            Some(a.clone())
        );
        assert_eq!(
            r.duplicate_of("明日 14時", t0 + Duration::from_millis(1501), false),
            None
        );
        // `request_id` のあるリクエストは、二度押しの決まりで捨てない(指摘4)。
        assert_eq!(
            r.duplicate_of("明日 14時", t0 + Duration::from_millis(200), true),
            None
        );
        r.forget_request(&a);
        assert_eq!(r.recall("k1"), None);
        for i in 0..25 {
            r.remember(&format!("x{i}"), Remembered::Task("t".into()));
        }
        assert!(r.recall("x4").is_none());
        assert!(r.recall("x5").is_some());
    }

    #[test]
    fn earlier_requests_map_each_ending() {
        let t0 = Instant::now();
        let mut r = Registry::default();
        let a = begin(&mut r, "A", t0);
        let mut cut = done(4);
        cut.status = "stopped";
        cut.claimed_done = Some("予定を登録しました".into());
        cut.recent = vec!["click 1 1 left (ok)".into()];
        if let Some(rec) = r.get_mut(&a) {
            rec.stop_cause = Some(StopCause::Next);
        }
        r.finish(&a, cut, "t", t0);
        let b = r.add("B", None, Phase::Queued, None, t0, "t");
        r.finish(&b, Outcome::not_run(RunStatus::Stopped, "x"), "t", t0);
        let c = begin(&mut r, "scroll down", t0);
        if let Some(rec) = r.get_mut(&c) {
            rec.instant = true;
        }
        r.finish(&c, done(1), "t", t0);
        let list = r.earlier(t0 + Duration::from_secs(14));
        assert_eq!(list.len(), 2, "instant commands are left out");
        assert_eq!(list[0].end, EarlierEnd::CutOff);
        assert_eq!(list[0].summary.as_deref(), Some("予定を登録しました"));
        assert_eq!(list[0].age, Duration::from_secs(14));
        assert_eq!(list[0].ran, ["click 1 1 left (ok)"]);
        assert_eq!(list[1].end, EarlierEnd::NotStarted);
    }

    #[test]
    fn a_stopped_task_is_no_duplicate_and_a_user_stop_is_told_apart_in_receipt_order() {
        let t0 = Instant::now();
        let mut r = Registry::default();
        let a = begin(&mut r, "A", t0);
        let b = r.add("B", None, Phase::Queued, Some(a.clone()), t0, "t");
        r.set_queued(Some(b.clone()));
        if let Some(rec) = r.get_mut(&a) {
            rec.replaced_by = Some(b.clone());
            rec.stop_cause = Some(StopCause::User);
        }
        // 止めている指示と同じ文は重複にしない(指摘3)。
        assert_eq!(r.duplicate_of("A", t0, false), None);
        assert_eq!(r.duplicate_of("B", t0, true), Some(b.clone()), "queued");
        if let Some(rec) = r.get_mut(&b) {
            rec.stop_cause = Some(StopCause::User);
        }
        assert_eq!(
            r.duplicate_of("B", t0, false),
            Some(b.clone()),
            "double press"
        );
        r.forget_last_received();
        assert_eq!(r.duplicate_of("B", t0, false), None);
        // 利用者が落とした順番待ちは、何も置き換えていない(指摘12)。
        r.unlink_replaced_by(&b);
        assert_eq!(r.get(&a).and_then(|x| x.replaced_by.clone()), None);
        r.finish(&b, Outcome::not_run(RunStatus::Stopped, "x"), "t", t0);
        let mut failed = done(2);
        failed.status = "timeout";
        failed.claimed_done = Some("済み".into());
        r.finish(&a, failed, "t", t0 + Duration::from_secs(1));
        let list = r.earlier(t0 + Duration::from_secs(2));
        // 受けた順(Aが先)。Bは先に終わっても後ろに並ぶ(指摘5)。
        assert_eq!(
            list.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
            ["A", "B"]
        );
        assert_eq!(list[0].end, EarlierEnd::Failed(RunStatus::Timeout));
        assert_eq!(list[0].summary.as_deref(), Some("済み"), "指摘6");
        assert_eq!(list[1].end, EarlierEnd::CancelledByUser);
    }

    #[test]
    fn only_the_last_20_results_are_kept() {
        let now = Instant::now();
        let mut r = Registry::default();
        for i in 0..25 {
            let id = begin(&mut r, "x", now);
            r.finish(&id, done(i), "t", now);
        }
        let id = begin(&mut r, "running", now);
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
        assert_eq!(o.raw_summary, "hi\u{202e}");
        assert_eq!(o.error.as_deref(), Some("bad\\u{1b}[2J"));
        let mut r = Registry::default();
        let id = r.add("a\u{7}", None, Phase::Running, None, Instant::now(), "s");
        let rec = r.get(&id).expect("known");
        assert_eq!(rec.running_json("d")["text"], "a\\u{7}");
        assert_eq!(rec.next_json()["text"], "a\\u{7}");
    }
}
