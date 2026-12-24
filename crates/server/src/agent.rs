//! APIの裏にいるエージェント。ランタイム(最初の指示で起動して使い回す)、指示の記録、
//! `if_busy`、待つこと、止めること、指示を受けられない理由(`ready` と `problems`)。
//!
//! 指示は受けた順に1つずつ動く。各指示のフューチャーは切り離したタスクで、実行の前に順番待ちの
//! 鍵を取るので、進み具合のイベントは正しい指示を指す。実行中に新しい指示が来たら、前の指示に
//! 区切りフラグを立て(`follow`)、猶予を過ぎても終わらなければ止める。新しい指示は前の指示が
//! 終わってから、その結末を「前の指示」として受け取って始まる。止めるときは、その指示の
//! フューチャーが終わるまでランタイムの指示を止め続ける。そのため、実行が始まる直前(起動中を
//! 含む)に届いた停止も失われない。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use hyper::StatusCode;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use vsa_macos::{MissingPermission, PermissionKind, PermissionNeeds, Permissions};
use vsa_runtime::{
    Mode, RunContext, RunResult, RunStatus, Runtime, RuntimeError, RuntimeOptions, wiring,
};
use vsa_types::text::escape_hidden;
use vsa_types::{InterruptFlag, StopFlag};

use crate::confirm::{AppConfirmer, Pending};
use crate::errors::{ApiError, ErrorCode};
use crate::events::EventHub;
use crate::rules;
use crate::state::now_rfc3339;
use crate::tasks::{
    IfBusy, Outcome, Phase, Record, Registry, Remembered, StopCause, TaskRequest, is_spoken_stop,
    is_stop_word, normalize, too_short_to_be_heard,
};

/// 取り消した指示の停止を、実行が終わるまで繰り返す間隔。
const STOP_REPEAT: Duration = Duration::from_millis(50);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// エージェントが指示を受けられない理由(`problems` の1件)。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub message: String,
    pub fix: Option<String>,
}

impl Problem {
    pub fn json(&self) -> Value {
        match &self.fix {
            Some(fix) => json!({ "code": self.code, "message": self.message, "fix": fix }),
            None => json!({ "code": self.code, "message": self.message }),
        }
    }
}

/// 許可の日本語の名前と、許可する場所。
fn permission_words(kind: PermissionKind) -> (&'static str, &'static str) {
    match kind {
        PermissionKind::ScreenRecording => ("画面収録", "画面とシステムオーディオ録音"),
        PermissionKind::Accessibility => ("アクセシビリティ", "アクセシビリティ"),
        PermissionKind::InputMonitoring => ("入力監視", "入力監視"),
        PermissionKind::Microphone => ("マイク", "マイク"),
    }
}

fn permission_problem(m: &MissingPermission) -> Problem {
    let (name, pane) = permission_words(m.kind);
    let mut fix =
        format!("システム設定 > プライバシーとセキュリティ > {pane} で、このアプリを許可する。");
    if m.needs_restart {
        fix.push_str("許可したあと、アプリを開き直す。");
    }
    Problem {
        code: "permission",
        message: format!("{name}の許可がない"),
        fix: Some(fix),
    }
}

fn missing_key_problem(env: &str) -> Problem {
    Problem {
        code: "missing_key",
        message: format!("APIキーが設定されていない({})", escape_hidden(env)),
        fix: None,
    }
}

/// 起動する前にわかる範囲で、セッションが必要とするもの。
pub struct Needs {
    /// 入力がOSに届く(ライブで、ガイドモードでない)。
    pub acts: bool,
    /// 本物の画面のスクリーンショット(`--frames` がない)。
    pub screen: bool,
}

impl Needs {
    pub fn of(o: &RuntimeOptions) -> Self {
        Self {
            acts: o.live && o.mode != Mode::Guide,
            screen: o.frames.is_empty(),
        }
    }
}

/// ランタイムの起動前にわかる問題。キーがない、macOSの許可がない(何も表示しない問い合わせで
/// 調べる)、macOS以外ではこの環境でできないこと。
pub fn static_problems(
    needs: &Needs,
    missing_key: Option<&str>,
    have: &Permissions,
    macos: bool,
) -> Vec<Problem> {
    let mut out = Vec::new();
    if let Some(env) = missing_key {
        out.push(missing_key_problem(env));
    }
    if macos {
        let wanted = if needs.acts {
            vsa_runtime::permission_needs(false)
        } else {
            PermissionNeeds {
                screen_recording: needs.screen,
                ..PermissionNeeds::default()
            }
        };
        out.extend(
            vsa_macos::missing_permissions(have, &wanted)
                .iter()
                .map(permission_problem),
        );
    } else {
        if needs.screen {
            out.push(Problem {
                code: "unsupported",
                message: "この環境では画面を取り込めない(--frames で画像を渡す)".to_owned(),
                fix: None,
            });
        }
        if needs.acts {
            out.push(Problem {
                code: "unsupported",
                message: "この環境ではマウスとキーボードを動かせない".to_owned(),
                fix: None,
            });
        }
    }
    out
}

/// 起動の失敗が報告する問題。
pub fn start_problem(e: &RuntimeError) -> Problem {
    match e {
        RuntimeError::MissingKey { env } => missing_key_problem(env),
        RuntimeError::Permission { what, fix } => Problem {
            code: "permission",
            message: format!("macOSの許可が足りない: {}", escape_hidden(what)),
            fix: Some(escape_hidden(fix)),
        },
        RuntimeError::Unsupported(m) => Problem {
            code: "unsupported",
            message: format!("この環境ではできない: {}", escape_hidden(m)),
            fix: None,
        },
        RuntimeError::Other(m) => Problem {
            code: "start_failed",
            message: format!("エージェントを起動できなかった: {}", escape_hidden(m)),
            fix: None,
        },
    }
}

/// 起動の失敗の問題を、前もってわかる問題に加える(キーと許可は重ねない)。
pub fn merge_problems(mut stat: Vec<Problem>, start: Option<Problem>) -> Vec<Problem> {
    if let Some(p) = start
        && !(matches!(p.code, "missing_key" | "permission")
            && stat.iter().any(|s| s.code == p.code))
    {
        stat.push(p);
    }
    stat
}

/// 区切りフラグを立ててから、今の停止に切り替えるまでの既定の猶予。
pub const WRAP_UP_GRACE: Duration = Duration::from_millis(2000);

/// まだ終わっていない指示の、止める手段。
struct Slot {
    /// 止める理由が入ると、その指示を止め続ける。
    cancel: watch::Sender<Option<StopCause>>,
    /// 区切りフラグ(`follow`)。
    wrap_up: InterruptFlag,
    /// この指示の実行の停止フラグ(ランタイムに渡す)。停止キーもこれを立てる。
    stop: StopFlag,
}

/// 記録と、終わっていない指示の止める手段。同じ鍵で守る。
#[derive(Default)]
struct Inner {
    reg: Registry,
    slots: HashMap<String, Slot>,
}

/// 聞こえてきた文を指示とみなす確率。勝手に動くより、聞き逃すほうを選ぶ。
const HEARD_THRESHOLD: f64 = 0.7;
/// 終わった指示を、判定の材料にする時間。
const HEARD_RECENT: Duration = Duration::from_secs(60);

/// 実行中の指示の訂正とみなす確率。
const CORRECTS_THRESHOLD: f64 = 0.6;
/// 同時に判定を待てる文の数(判定中のものを含む)。
const HEARD_PLACES: usize = 3;

/// [`Agent::overhear`] の結果。
enum Verdict<'a> {
    /// 指示として受ける。判定しなかった文(停止の言葉、再送)では `None`。
    Request(Option<Heard<'a>>),
    /// 受けない。判定そのものができなかったなら、その理由。
    Ignored(Option<&'static str>),
}

/// 話し終わる前に始めた判定([`Agent::preview_heard`])。
struct Preview {
    text: String,
    /// 判定の材料。変わっていたら、答えを使わない。
    context: (String, Option<String>),
    answer: tokio::task::JoinHandle<Option<vsa_runtime::Overheard>>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.answer.abort();
    }
}

/// 句読点と空白を除いた文。話し終わると、音声認識が足したり変えたりする。
fn spoken_part(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// 判定を通った文。
struct Heard<'a> {
    /// 判定を始めたときの [`Agent::stop_epoch`]。
    epoch: (u64, u64),
    /// 訂正なら、その相手の指示(判定を始めたときに実行中だったもの)。
    corrects: Option<String>,
    /// 記録するまで、次の文を判定させない。
    _turn: tokio::sync::MutexGuard<'a, ()>,
}

fn ignored_json(error: Option<&str>) -> Value {
    json!({ "id": null, "disposition": "ignored", "error": error })
}

/// `submit` の、鍵を外したあとにすること。
enum Plan {
    /// 新しい指示は作っていない。当たった指示。
    Duplicate(String),
    /// 停止の言葉(または、その `request_id` の再送)。返す本文。
    Stopped(Value),
    /// すぐに始める。ランタイムの起動を待つときは、その結果が届く。
    Started(String, Option<oneshot::Receiver<Result<(), ApiError>>>),
    /// 前の指示が終わってから始める。
    Queued(String),
    /// 判定の間に止められた、聞こえてきた文。
    Ignored,
}

/// 守るプロセス(`--protect-pid`。メニューバーのアプリ)のウィンドウも、スクリーンショットに
/// 写さない。アプリが出す「作業中」の表示とパネルをモデルが読み、押そうとしないようにする。
fn with_hidden(mut options: RuntimeOptions, protect_pids: &[i32]) -> RuntimeOptions {
    for p in protect_pids {
        if !options.capture_hidden_pids.contains(p) {
            options.capture_hidden_pids.push(*p);
        }
    }
    options
}

/// エージェント。設定、ランタイム、指示。
pub struct Agent {
    options: RuntimeOptions,
    protect_pids: Vec<i32>,
    /// 利用者の決まりごと([`crate::rules`])を読むフォルダー。
    rules_dir: Option<PathBuf>,
    hub: Arc<EventHub>,
    runtime: Mutex<Option<Arc<Runtime>>>,
    /// アプリの答えを待っている確認([`crate::confirm`])。
    confirms: Arc<Pending>,
    start_lock: tokio::sync::Mutex<()>,
    /// 聞こえてきた文を判定する順番([`Agent::overhear`])。
    heard_turn: tokio::sync::Mutex<()>,
    /// 判定を待てる文の数。
    heard_places: tokio::sync::Semaphore,
    /// 話し終わる前に始めた、いちばん新しい判定。
    preview: Mutex<Option<Preview>>,
    /// 止められた回数。判定の間に止められたことを見分ける。
    stops: AtomicU64,
    /// 終了が始まった。もうランタイムを起動しない。
    closing: AtomicBool,
    start_error: Mutex<Option<Problem>>,
    inner: Mutex<Inner>,
    finished: watch::Sender<u64>,
    run_gate: Arc<tokio::sync::Mutex<()>>,
    grace: Duration,
    /// テスト用: ランタイムの起動の前に待つ時間。
    #[cfg(test)]
    start_delay: Mutex<Duration>,
}

impl Agent {
    pub fn new(options: RuntimeOptions, protect_pids: Vec<i32>, hub: Arc<EventHub>) -> Self {
        let (finished, _) = watch::channel(0);
        Self {
            options: with_hidden(options, &protect_pids),
            protect_pids,
            rules_dir: None,
            hub,
            runtime: Mutex::new(None),
            confirms: Arc::new(Pending::default()),
            start_lock: tokio::sync::Mutex::new(()),
            heard_turn: tokio::sync::Mutex::new(()),
            heard_places: tokio::sync::Semaphore::new(HEARD_PLACES),
            preview: Mutex::new(None),
            stops: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            start_error: Mutex::new(None),
            inner: Mutex::new(Inner::default()),
            finished,
            run_gate: Arc::new(tokio::sync::Mutex::new(())),
            grace: WRAP_UP_GRACE,
            #[cfg(test)]
            start_delay: Mutex::new(Duration::ZERO),
        }
    }

    /// 区切りフラグから今の停止に切り替えるまでの猶予を変える。
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// `dir` の決まりごとを、指示のたびに読んでプランナーに渡す。
    pub fn with_rules_dir(mut self, dir: PathBuf) -> Self {
        self.rules_dir = Some(dir);
        self
    }

    fn runtime(&self) -> Option<Arc<Runtime>> {
        lock(&self.runtime).clone()
    }

    /// いまの問題。ランタイムが動いていればない。
    pub fn problems(&self) -> Vec<Problem> {
        if self.runtime().is_some() {
            return Vec::new();
        }
        merge_problems(self.lacking(), lock(&self.start_error).clone())
    }

    /// 起動しなくてもわかる不足(キー、許可)。
    fn lacking(&self) -> Vec<Problem> {
        let o = &self.options;
        let cfg = wiring::model_config(&o.key_envs, &o.base_urls, o.key_lookup.as_ref());
        let present = |n: &str| wiring::key_is_set(o.key_lookup.as_ref(), n);
        let key = wiring::missing_key_env(&o.provider, &cfg, &present);
        let macos = cfg!(target_os = "macos");
        let have = if macos {
            vsa_macos::permissions()
        } else {
            Permissions::default()
        };
        static_problems(&Needs::of(o), key.as_deref(), &have, macos)
    }

    /// 起動しなくても確かにわかる、指示を受けられない理由(キーがない)。
    fn key_missing(&self) -> Option<ApiError> {
        if self.runtime().is_some() {
            return None;
        }
        let problems = self.problems();
        problems
            .iter()
            .any(|p| p.code == "missing_key")
            .then(|| ApiError::not_ready(problems))
    }

    /// ランタイム。要るならいま起動する。起動の失敗は `problems` に残し、次の指示でまた試す。
    /// 指示のフューチャー([`Self::run_task`]、切り離したタスク)からだけ呼ぶので、リクエストの
    /// 時間切れや切断で起動の結果が失われることはない。
    async fn ensure_runtime(&self) -> Result<Arc<Runtime>, ApiError> {
        let _one = self.start_lock.lock().await;
        if self.closing.load(Ordering::SeqCst) {
            return Err(ApiError::not_ready(Vec::new()));
        }
        if let Some(rt) = self.runtime() {
            return Ok(rt);
        }
        if let Some(e) = self.key_missing() {
            return Err(e);
        }
        #[cfg(test)]
        {
            let delay = *lock(&self.start_delay);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
        }
        let options = self.options.clone();
        let presenter = Arc::clone(&self.hub) as Arc<dyn vsa_types::Presenter>;
        let started = tokio::task::spawn_blocking(move || Runtime::start(options, presenter))
            .await
            .map_err(|e| RuntimeError::Other(format!("the start failed: {e}")))
            .and_then(|r| r);
        match started {
            Ok(rt) if self.closing.load(Ordering::SeqCst) => {
                // 起動の間に終了が始まった。残さずに閉じる。
                let _ = tokio::task::spawn_blocking(move || rt.shutdown()).await;
                Err(ApiError::not_ready(Vec::new()))
            }
            Ok(rt) => {
                let mut pids = self.protect_pids.clone();
                if let Ok(own) = i32::try_from(std::process::id()) {
                    pids.push(own);
                }
                rt.set_protected_pids(pids);
                // 取り消せない操作の前に、アプリに尋ねる。
                rt.set_confirmer(Some(Arc::new(AppConfirmer::new(
                    Arc::clone(&self.hub),
                    rt.arbiter(),
                    Arc::clone(&self.confirms),
                ))));
                let rt = Arc::new(rt);
                *lock(&self.runtime) = Some(Arc::clone(&rt));
                *lock(&self.start_error) = None;
                Ok(rt)
            }
            Err(e) => {
                *lock(&self.start_error) = Some(start_problem(&e));
                Err(ApiError::not_ready(self.problems()))
            }
        }
    }

    /// `POST /v1/prepare`。次の指示がすぐ始まるように、ランタイムの起動とモデルへの接続を
    /// 先に済ませる。待たずに返し、始めたかを答える。画面は撮らず、モデルには何も送らない。
    /// 足りないもの(キー、許可)があるときは始めない。ここで始めると、頼んでいない許可の
    /// ダイアログが出るためである。
    pub fn prepare(self: &Arc<Self>) -> bool {
        if !self.problems().is_empty() {
            return false;
        }
        let agent = Arc::clone(self);
        tokio::spawn(async move {
            // ランタイムは持ち続けない。接続を待つ間に終了しても、すぐ閉じられる。
            let warm_up = agent.ensure_runtime().await.map(|rt| rt.warm_up());
            if let Ok(warm_up) = warm_up {
                warm_up.await;
            }
        });
        true
    }

    fn publish_task(&self, id: &str, phase: &str, replaces: Option<&str>) {
        let data = match phase {
            "duplicate" => json!({ "task": id, "phase": phase }),
            _ => json!({ "task": id, "phase": phase, "replaces": replaces }),
        };
        self.hub.publish("task", data);
    }

    /// `POST /v1/tasks`。docs/API.md と docs/review/round5-busy-design.md の3節と4節。
    /// 重複と停止の言葉を先に調べ、それから状態(`Idle`、`Running`、`Closing`)と `if_busy` で
    /// 決める。指示は、ランタイムの起動より前に記録する(起動中の停止を取りこぼさない)。
    pub async fn submit(
        self: &Arc<Self>,
        req: TaskRequest,
    ) -> Result<(StatusCode, Value), ApiError> {
        let heard = if req.heard {
            match self.overhear(&req).await? {
                Verdict::Request(heard) => heard,
                Verdict::Ignored(error) => return Ok((StatusCode::OK, ignored_json(error))),
            }
        } else {
            None
        };
        let plan = self.plan(&req, heard.as_ref())?;
        // 記録したので、次の文の判定に移ってよい。`wait` の間は持たない。
        drop(heard);
        let (id, disposition) = match plan {
            Plan::Stopped(v) => return Ok((StatusCode::OK, v)),
            Plan::Ignored => return Ok((StatusCode::OK, ignored_json(None))),
            Plan::Duplicate(id) => (id, "duplicate"),
            Plan::Queued(id) => (id, "queued"),
            Plan::Started(id, start) => {
                if let Some(rx) = start
                    && let Ok(Err(e)) = rx.await
                {
                    return Err(e);
                }
                (id, "started")
            }
        };
        if req.wait {
            let mut v = self.wait_for(&id).await;
            if let Some(map) = v.as_object_mut() {
                map.insert("disposition".to_owned(), json!(disposition));
            }
            return Ok((StatusCode::OK, v));
        }
        let (finished, body) = {
            let inner = lock(&self.inner);
            match inner.reg.get(&id) {
                Some(r) if r.finished.is_some() && disposition == "duplicate" => {
                    let mut v = r.json();
                    if let Some(map) = v.as_object_mut() {
                        map.insert("disposition".to_owned(), json!(disposition));
                    }
                    (true, v)
                }
                Some(r) => (false, r.accepted_json(disposition)),
                None => (
                    false,
                    json!({ "id": id, "state": "finished", "disposition": disposition, "replaces": null }),
                ),
            }
        };
        let status = if finished {
            StatusCode::OK
        } else {
            StatusCode::ACCEPTED
        };
        Ok((status, body))
    }

    /// 聞こえてきた文を、指示として受けるか。停止の言葉と再送は、判定を待たせずに [`Agent::plan`] に
    /// 任せる。害の小さい即時コマンドはそのまま受け、ほかは判定役に尋ねる。迷ったら受けない。
    ///
    /// 話した順に始まるように、判定は1つずつ行う。判定の間に止められた文は、[`Agent::plan`] が
    /// 捨てる。
    async fn overhear(self: &Arc<Self>, req: &TaskRequest) -> Result<Verdict<'_>, ApiError> {
        let epoch = self.stop_epoch();
        if is_stop_word(&req.text) || is_spoken_stop(&req.text) {
            return Ok(Verdict::Request(None));
        }
        let rid = req.request_id.as_deref();
        if rid.is_some_and(|r| lock(&self.inner).reg.recall(r).is_some()) {
            return Ok(Verdict::Request(None));
        }
        if too_short_to_be_heard(&req.text) {
            return Ok(Verdict::Ignored(None));
        }
        // 判定が遅れてたまった文は、受けても間が抜けている。
        let Ok(_place) = self.heard_places.try_acquire() else {
            return Ok(Verdict::Ignored(Some("判定が追いつかない")));
        };
        let turn = self.heard_turn.lock().await;
        if self.stop_epoch() != epoch {
            return Ok(Verdict::Ignored(None));
        }
        // 独り言をきっかけに、許可のダイアログを出さない。前の起動の失敗は理由にせず、また試す。
        if self.runtime().is_none() {
            let lacking = self.lacking();
            if !lacking.is_empty() {
                return Err(ApiError::not_ready(lacking));
            }
        }
        // リクエストが切れても、起動は途中でやめない。
        let agent = Arc::clone(self);
        let rt = tokio::spawn(async move { agent.ensure_runtime().await })
            .await
            .map_err(|_| ApiError::not_ready(Vec::new()))??;
        if rt.is_harmless_request(&req.text) {
            return Ok(Verdict::Request(Some(Heard {
                epoch,
                corrects: None,
                _turn: turn,
            })));
        }
        let (context, running) = self.heard_context();
        let Some(p) = self.judge_heard(&rt, &req.text, &context, &running).await else {
            return Ok(Verdict::Ignored(Some("指示かどうかを判定できなかった")));
        };
        if p.addressed < HEARD_THRESHOLD {
            return Ok(Verdict::Ignored(None));
        }
        Ok(Verdict::Request(Some(Heard {
            epoch,
            corrects: running.filter(|_| p.corrects >= CORRECTS_THRESHOLD),
            _turn: turn,
        })))
    }

    /// `text` が指示かを判定役に尋ねる。同じ文を、同じ材料で先に尋ねていれば、その答えを待つ。
    async fn judge_heard(
        &self,
        rt: &Runtime,
        text: &str,
        context: &str,
        running: &Option<String>,
    ) -> Option<vsa_runtime::Overheard> {
        let early = lock(&self.preview).take().filter(|p| {
            p.text == spoken_part(text) && p.context.0 == context && p.context.1 == *running
        });
        if let Some(mut early) = early
            && let Ok(Some(p)) = (&mut early.answer).await
        {
            return Some(p);
        }
        rt.overheard(text, context, running.is_some()).await
    }

    /// `POST /v1/heard/preview`。話の切れ目で、そこまでの文が指示かを先に尋ね始める。待たずに
    /// 返し、始めたかを答える。何も実行しない。同じ文が `heard` の指示として届いたら、その答えを
    /// 使う。判定の要らない文、ランタイムがまだないとき、判定が待っているときは始めない。
    pub fn preview_heard(&self, text: &str) -> bool {
        let Some(rt) = self.runtime() else {
            return false;
        };
        let skip = is_stop_word(text)
            || is_spoken_stop(text)
            || too_short_to_be_heard(text)
            || rt.is_harmless_request(text)
            || self.heard_places.available_permits() < HEARD_PLACES;
        if skip {
            return false;
        }
        let context = self.heard_context();
        let said = spoken_part(text);
        let mut preview = lock(&self.preview);
        if preview
            .as_ref()
            .is_some_and(|p| p.text == said && p.context == context)
        {
            return true;
        }
        let (text, about, busy) = (text.to_owned(), context.0.clone(), context.1.is_some());
        *preview = Some(Preview {
            text: said,
            context,
            answer: tokio::spawn(async move { rt.overheard(&text, &about, busy).await }),
        });
        true
    }

    /// 止められた回数。前が停止、停止の言葉、[`Agent::forget_heard`]、後ろが停止キー。
    fn stop_epoch(&self) -> (u64, u64) {
        (
            self.stops.load(Ordering::SeqCst),
            self.runtime().map_or(0, |rt| rt.stop_presses()),
        )
    }

    /// `POST /v1/heard/cancel`。判定中の文を、指示として受けない。実行中の指示は続ける。
    pub fn forget_heard(&self) {
        let _inner = lock(&self.inner);
        self.stops.fetch_add(1, Ordering::SeqCst);
        lock(&self.preview).take();
    }

    /// 判定役に渡す、実行中か直前の指示と、実行中の指示のID。訂正や追加(「やっぱり16時で」)を見分けるため。
    fn heard_context(&self) -> (String, Option<String>) {
        let inner = lock(&self.inner);
        let quoted = |r: &Record| Value::from(r.text.as_str()).to_string();
        if let Some(r) = inner.reg.cur().and_then(|id| inner.reg.get(id)) {
            let next = inner
                .reg
                .waiting()
                .map_or_else(String::new, |q| format!(" Next it will do: {}.", quoted(q)));
            let now = format!("The assistant is now working on: {}.{next}", quoted(r));
            return (now, Some(r.id.clone()));
        }
        let last = inner
            .reg
            .last()
            .filter(|r| r.finished_at.is_some_and(|t| t.elapsed() < HEARD_RECENT))
            .map_or_else(String::new, |r| {
                format!("Moments ago it finished: {}.", quoted(r))
            });
        (last, None)
    }

    /// 鍵の中で決めて、記録し、指示のフューチャーを始める。
    fn plan(
        self: &Arc<Self>,
        req: &TaskRequest,
        heard: Option<&Heard<'_>>,
    ) -> Result<Plan, ApiError> {
        let now = Instant::now();
        let mut inner = lock(&self.inner);
        self.note_stop_key(&mut inner);
        let rid = req.request_id.as_deref();
        // 1. 同じ `request_id` の再送。
        if let Some(seen) = rid.and_then(|r| inner.reg.recall(r)).cloned() {
            return Ok(match seen {
                Remembered::Task(id) => {
                    self.publish_task(&id, "duplicate", None);
                    Plan::Duplicate(id)
                }
                Remembered::Stop(v) => Plan::Stopped(v),
            });
        }
        // 2. 停止の言葉。話し言葉の言い方は、指示が動いているときだけ停止とみなす。
        // 聞こえてきた文なら、判定中の指示を止めたいこともあるので、いつでも停止とみなす。
        let spoken = req.heard || inner.reg.cur().is_some();
        if is_stop_word(&req.text) || (spoken && is_spoken_stop(&req.text)) {
            let (id, stopped) = self.stop_locked(&mut inner);
            let v = json!({ "id": id, "stopped": stopped, "disposition": "stopped" });
            if let Some(r) = rid {
                inner.reg.remember(r, Remembered::Stop(v.clone()));
            }
            return Ok(Plan::Stopped(v));
        }
        if heard.is_some_and(|h| h.epoch != self.stop_epoch()) {
            return Ok(Plan::Ignored);
        }
        // 3. 実行中か順番待ちと同じ文、二度押し。
        if let Some(id) = inner
            .reg
            .duplicate_of(&normalize(&req.text), now, rid.is_some())
        {
            if let Some(r) = rid {
                inner.reg.remember(r, Remembered::Task(id.clone()));
            }
            self.publish_task(&id, "duplicate", None);
            return Ok(Plan::Duplicate(id));
        }
        let cur = inner.reg.cur().map(str::to_owned);
        let if_busy = if req.heard {
            IfBusy::Follow
        } else {
            req.if_busy
        };
        if cur.is_some() && if_busy == IfBusy::Reject {
            return Err(ApiError::new(ErrorCode::Busy));
        }
        if let Some(e) = self.key_missing() {
            return Err(e);
        }
        let at = now_rfc3339();
        let (cancel, cancel_rx) = watch::channel(None);
        let wrap_up = InterruptFlag::new();
        let stop = StopFlag::new();
        let slot = Slot {
            cancel,
            wrap_up: wrap_up.clone(),
            stop: stop.clone(),
        };
        let Some(cur) = cur else {
            // Idle -> Running。
            let id = inner
                .reg
                .add(&req.text, rid, Phase::Running, None, now, &at);
            inner.reg.set_cur(Some(id.clone()));
            inner.slots.insert(id.clone(), slot);
            let start = if self.runtime().is_none() {
                let (tx, rx) = oneshot::channel();
                tokio::spawn(Arc::clone(self).run_task(
                    id.clone(),
                    req.text.clone(),
                    cancel_rx,
                    (wrap_up, stop),
                    Some(tx),
                ));
                Some(rx)
            } else {
                tokio::spawn(Arc::clone(self).run_task(
                    id.clone(),
                    req.text.clone(),
                    cancel_rx,
                    (wrap_up, stop),
                    None,
                ));
                None
            };
            return Ok(Plan::Started(id, start));
        };
        // 話した指示は、ほかの指示を打ち切らず、ほかの指示に消されもしない。待っている指示が
        // あれば(どちらかを話したなら)、1つの指示につなげる。
        let waiting = inner
            .reg
            .waiting()
            .filter(|q| req.heard || (q.heard && if_busy != IfBusy::Replace))
            .map(|q| (q.text.clone(), q.replaces.is_some()));
        // 実行中の指示を終わらせずに待つか。訂正なら引き継ぐ。判定の間に訂正の相手が終わって
        // いたら、訂正ではなく次の指示として待つ。つなげる相手がもう引き継ぐ形なら、それに従う。
        let after = heard.is_some_and(|h| h.corrects.as_ref() != Some(&cur))
            && !waiting.as_ref().is_some_and(|(_, takes_over)| *takes_over);
        let joined = waiting.is_some();
        let text = match waiting {
            Some((first, _)) => format!("{first}\n{}", req.text),
            None => req.text.clone(),
        };
        // Running か Closing -> Closing(`after` なら Running のまま)。
        let replaces = (!after).then(|| cur.clone());
        let id = inner
            .reg
            .add(&text, rid, Phase::Queued, replaces.clone(), now, &at);
        if let Some(old) = inner.reg.take_queued() {
            self.drop_queued(&mut inner, &old, Some(&id), StopCause::Next);
        }
        inner.reg.set_queued(Some(id.clone()));
        if let Some(r) = inner.reg.get_mut(&id) {
            r.heard = req.heard || joined;
        }
        if !after && let Some(r) = inner.reg.get_mut(&cur) {
            r.replaced_by = Some(id.clone());
        }
        if !after && let Some(s) = inner.slots.get(&cur) {
            match if_busy {
                IfBusy::Replace => {
                    if let Some(r) = inner.reg.get_mut(&cur)
                        && r.stop_cause.is_none()
                    {
                        r.stop_cause = Some(StopCause::Next);
                    }
                    if let Some(s) = inner.slots.get(&cur) {
                        s.cancel.send_if_modified(|c| {
                            if c.is_none() {
                                *c = Some(StopCause::Next);
                                true
                            } else {
                                false
                            }
                        });
                    }
                }
                // 猶予は最初に立てたときから数える(延ばさない)。
                IfBusy::Follow | IfBusy::Reject => s.wrap_up.set(),
            }
        }
        inner.slots.insert(id.clone(), slot);
        self.publish_task(&id, "queued", replaces.as_deref());
        tokio::spawn(Arc::clone(self).run_task(id.clone(), text, cancel_rx, (wrap_up, stop), None));
        Ok(Plan::Queued(id))
    }

    /// 順番待ちの指示を、始めずに終える。`by` は置き換えた指示。
    fn drop_queued(&self, inner: &mut Inner, id: &str, by: Option<&str>, cause: StopCause) {
        if let Some(r) = inner.reg.get_mut(id) {
            r.replaced_by = by.map(str::to_owned);
            r.stop_cause = Some(cause);
        }
        if let Some(s) = inner.slots.remove(id) {
            let _ = s.cancel.send(Some(cause));
        }
        let why = match cause {
            StopCause::User => "始まる前に止めた",
            StopCause::Next => "始まる前に次の指示が来た",
        };
        let json = inner
            .reg
            .finish(
                id,
                Outcome::not_run(RunStatus::Stopped, why),
                &now_rfc3339(),
                Instant::now(),
            )
            .map(Record::json);
        if let Some(by) = by {
            self.publish_task(id, "dropped", Some(by));
        }
        if let Some(data) = json {
            self.hub.publish("result", data);
        }
        self.finished.send_modify(|n| *n += 1);
    }

    /// 動かさずに終えた指示を記録する(すでに終わっていれば何もしない)。
    fn end_unstarted(&self, id: &str, outcome: Outcome) {
        let json = {
            let mut inner = lock(&self.inner);
            inner.slots.remove(id);
            inner
                .reg
                .finish(id, outcome, &now_rfc3339(), Instant::now())
                .map(Record::json)
        };
        if let Some(data) = json {
            self.hub.publish("result", data);
        }
        self.finished.send_modify(|n| *n += 1);
    }

    /// 1つの指示のフューチャー(切り離したタスク)。順番を待ち、ランタイムを用意し、取り消されて
    /// いなければ動かし、結果を記録する。
    async fn run_task(
        self: Arc<Self>,
        id: String,
        text: String,
        cancel: watch::Receiver<Option<StopCause>>,
        (wrap_up, stop): (InterruptFlag, StopFlag),
        started: Option<oneshot::Sender<Result<(), ApiError>>>,
    ) {
        let gate = Arc::clone(&self.run_gate);
        let _turn = gate.lock().await;
        let not_started = |cause: StopCause| {
            let why = match cause {
                StopCause::User => "始まる前に止めた",
                StopCause::Next => "始まる前に次の指示が来た",
            };
            Outcome::not_run(RunStatus::Stopped, why)
        };
        let report = |r: Result<(), ApiError>| {
            if let Some(tx) = started {
                let _ = tx.send(r);
            }
        };
        if let Some(cause) = *cancel.borrow() {
            self.end_unstarted(&id, not_started(cause));
            report(Ok(()));
            return;
        }
        let rt = match self.ensure_runtime().await {
            Ok(rt) => rt,
            Err(e) => {
                let mut why = e.message.clone();
                for p in &e.problems {
                    why.push_str(": ");
                    why.push_str(&p.message);
                }
                lock(&self.inner).reg.forget_request(&id);
                self.end_unstarted(&id, Outcome::not_run(RunStatus::Error, &why));
                report(Err(e));
                return;
            }
        };
        // 起動の間に止められたか、次の指示が来た。
        let early = (*cancel.borrow()).or(wrap_up.is_set().then_some(StopCause::Next));
        if let Some(cause) = early {
            if let Some(r) = lock(&self.inner).reg.get_mut(&id)
                && r.stop_cause.is_none()
            {
                r.stop_cause = Some(cause);
            }
            self.end_unstarted(&id, not_started(cause));
            report(Ok(()));
            return;
        }
        let (earlier, replaces) = {
            let mut inner = lock(&self.inner);
            let earlier = inner.reg.earlier(Instant::now());
            let replaces = inner.reg.get_mut(&id).and_then(|r| {
                r.phase = Phase::Running;
                r.ran = true;
                r.instant = rt.is_instant(&text);
                r.replaces.clone()
            });
            (earlier, replaces)
        };
        report(Ok(()));
        self.hub.set_task(Some(&id));
        self.publish_task(&id, "started", replaces.as_deref());
        let result = self
            .run_guarded(&rt, &text, cancel, (wrap_up.clone(), stop), earlier)
            .await;
        self.hub.set_task(None);
        let json = {
            let mut inner = lock(&self.inner);
            inner.slots.remove(&id);
            let stopped_here = result.status == RunStatus::Stopped
                && inner.reg.get(&id).is_some_and(|r| r.stop_cause.is_none());
            if stopped_here {
                // サーバーが止めていない。区切りか猶予切れ(要約が `superseded`)でなければ、
                // 停止キーなどで利用者が止めた。`POST /v1/stop` と同じく、順番待ちも落とす。
                let cause = if wrap_up.is_set() && result.summary == StopCause::Next.reason() {
                    StopCause::Next
                } else {
                    StopCause::User
                };
                if let Some(r) = inner.reg.get_mut(&id) {
                    r.stop_cause = Some(cause);
                }
                if cause == StopCause::User {
                    self.drop_queued_by_user(&mut inner);
                }
            }
            if let Some(r) = inner.reg.get_mut(&id) {
                // アプリがなくてプランナーに回った指示は、ふつうの指示として次に渡す。
                r.instant &= result.turns == 0;
            }
            inner
                .reg
                .finish(
                    &id,
                    Outcome::from_result(&result),
                    &now_rfc3339(),
                    Instant::now(),
                )
                .map(Record::json)
        };
        // 次の指示の `task: started` より先に流す(次の指示は、この鍵が外れるのを待っている)。
        if let Some(data) = json {
            self.hub.publish("result", data);
        }
        self.finished.send_modify(|n| *n += 1);
    }

    /// 実行を内側のタスクで動かす。パニックはエラーの結果にする(指摘10)。取り消されたら、
    /// 実行が終わるまで止め続ける。区切りフラグが立ってから猶予を過ぎても終わらなければ、
    /// 同じように止める。
    async fn run_guarded(
        &self,
        rt: &Arc<Runtime>,
        text: &str,
        mut cancel: watch::Receiver<Option<StopCause>>,
        (wrap_up, stop): (InterruptFlag, StopFlag),
        earlier: Vec<vsa_runtime::Earlier>,
    ) -> RunResult {
        let rules = rules::read(self.rules_dir.clone()).await;
        let mut run = {
            let rt = Arc::clone(rt);
            let text = text.to_owned();
            let ctx = RunContext {
                earlier,
                rules,
                wrap_up: wrap_up.clone(),
                stop: Some(stop.clone()),
            };
            tokio::spawn(async move { rt.run_with(&text, ctx).await })
        };
        let grace = self.grace;
        let stopper = async {
            let reason = tokio::select! {
                r = async {
                    let cause = cancel
                        .wait_for(Option::is_some)
                        .await
                        .map(|c| c.map_or("stopped", StopCause::reason));
                    match cause {
                        Ok(reason) => reason,
                        Err(_) => std::future::pending().await,
                    }
                } => r,
                () = async {
                    wrap_up.wait_set().await;
                    tokio::time::sleep(grace).await;
                } => StopCause::Next.reason(),
            };
            loop {
                // この指示のフラグを立てる(実行が始まる前でも効く)。
                stop.trigger(reason);
                rt.stop_handle().stop(reason);
                tokio::time::sleep(STOP_REPEAT).await;
            }
        };
        tokio::select! {
            r = &mut run => r.unwrap_or_else(|e| {
                RunResult::failed(format!("the agent stopped unexpectedly: {e}"))
            }),
            () = stopper => unreachable_stop(),
        }
    }

    /// 停止キー(Esc)など、サーバーを通らない停止で実行中の指示が止まりかけていれば、
    /// `POST /v1/stop` と同じく利用者の停止として記録し、順番待ちを落とす。止まりかけの間に
    /// 届いた指示を、止めた指示の重複にせず、順番待ちの後ろにも並べないため。
    fn note_stop_key(&self, inner: &mut Inner) {
        let Some(cur) = inner.reg.cur().map(str::to_owned) else {
            return;
        };
        // 停止フラグは指示ごとに作るので、ほかの指示の停止と取り違えない。
        let Some(reason) = inner.slots.get(&cur).and_then(|s| s.stop.reason()) else {
            return;
        };
        if reason == StopCause::Next.reason() {
            return;
        }
        match inner.reg.get_mut(&cur) {
            Some(r) if r.ran && r.stop_cause.is_none() => r.stop_cause = Some(StopCause::User),
            _ => return,
        }
        self.drop_queued_by_user(inner);
    }

    /// 利用者が止めた。順番待ちの指示を始めずに終え、それを指す `replaced_by` を消し、
    /// 止める前に受けた文を二度押しの相手から外す。順番待ちがあれば true。
    fn drop_queued_by_user(&self, inner: &mut Inner) -> bool {
        inner.reg.forget_last_received();
        let Some(q) = inner.reg.take_queued() else {
            return false;
        };
        inner.reg.unlink_replaced_by(&q);
        self.drop_queued(inner, &q, None, StopCause::User);
        true
    }

    /// 実行中の指示を止め、順番待ちの指示を始めずに終える。(止めた指示のID、何か止めたか)。
    fn stop_locked(&self, inner: &mut Inner) -> (Option<String>, bool) {
        self.stops.fetch_add(1, Ordering::SeqCst);
        let mut any = self.drop_queued_by_user(inner);
        let cur = inner.reg.cur().map(str::to_owned);
        // 置き換えられて終わりかけの指示も含め、終わっていない指示をすべて止める。
        for id in inner.reg.in_flight() {
            if let Some(r) = inner.reg.get_mut(&id) {
                r.stop_cause = Some(StopCause::User);
            }
            if let Some(s) = inner.slots.get(&id) {
                let _ = s.cancel.send(Some(StopCause::User));
                any = true;
            }
        }
        (cur, any)
    }

    /// `POST /v1/stop`。
    /// `POST /v1/confirm`。待っている確認 `id` に答える。待っていなければ false。
    pub fn answer_confirm(&self, id: u64, approved: bool) -> bool {
        self.confirms.answer(id, approved)
    }

    pub fn stop(&self) -> bool {
        let mut inner = lock(&self.inner);
        self.stop_locked(&mut inner).1
    }

    /// 指示が終わったら、その JSON。記録から消えた指示は、すでに終わっているので、待たずに
    /// 結果のない形で返す。
    pub async fn wait_for(&self, id: &str) -> Value {
        let mut rx = self.finished.subscribe();
        loop {
            match lock(&self.inner).reg.get(id) {
                Some(r) if r.finished.is_some() => return r.json(),
                Some(_) => {}
                None => return forgotten_json(id),
            }
            if rx.changed().await.is_err() {
                return json!({ "id": id, "state": "running" });
            }
        }
    }

    /// `GET /v1/tasks/{id}`。
    pub fn task(&self, id: &str) -> Option<Value> {
        lock(&self.inner).reg.get(id).map(Record::json)
    }

    /// `GET /v1/status`。
    pub fn status(&self) -> Value {
        let problems = self.problems();
        let (task, next, last) = {
            let inner = lock(&self.inner);
            let reg = &inner.reg;
            (
                reg.running().map(|r| r.running_json(&self.hub.detail())),
                reg.queued()
                    .and_then(|id| reg.get(id))
                    .map(Record::next_json),
                reg.last().and_then(Record::last_json),
            )
        };
        let o = &self.options;
        json!({
            "state": if task.is_some() { "running" } else { "idle" },
            "task": task,
            "next": next,
            "last": last,
            "model": escape_hidden(o.provider.trim()),
            "mode": o.mode.to_string(),
            "live": o.live,
            "autonomy": o.autonomy.to_string(),
            "ready": problems.is_empty(),
            "problems": problems.iter().map(Problem::json).collect::<Vec<_>>(),
            "confirm": self.confirms.current(),
        })
    }

    /// すべて止め、指示が終わるのを最大 `wait` 待ち、ランタイムを閉じる(押したままの入力は離す)。
    pub async fn shutdown(&self, wait: Duration) {
        self.closing.store(true, Ordering::SeqCst);
        self.stop();
        let mut rx = self.finished.subscribe();
        let _ = tokio::time::timeout(wait, async {
            while !lock(&self.inner).slots.is_empty() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
        // `prepare` が始めた起動は指示ではないので、上では待っていない。
        let _ = tokio::time::timeout(wait, self.start_lock.lock()).await;
        let rt = lock(&self.runtime).take();
        if let Some(rt) = rt {
            rt.stop_handle().stop("shut down");
            match Arc::try_unwrap(rt) {
                Ok(rt) => {
                    let _ = tokio::task::spawn_blocking(move || rt.shutdown()).await;
                }
                // まだ指示が持っている。その指示が終わったときに閉じる。
                Err(rt) => drop(rt),
            }
        }
    }

    pub fn hub(&self) -> &Arc<EventHub> {
        &self.hub
    }
}

/// テスト用: ランタイムの起動の前に待つ時間。
#[cfg(test)]
pub(crate) fn tests_start_delay(agent: &Agent) -> MutexGuard<'_, Duration> {
    lock(&agent.start_delay)
}

/// テスト用: 停止キー(Esc)と同じく、ランタイムの停止だけを使って実行中の指示を止める。
#[cfg(test)]
pub(crate) fn tests_stop_key(agent: &Agent, reason: &str) -> bool {
    match agent.runtime() {
        Some(rt) => {
            rt.stop_handle().stop(reason);
            true
        }
        None => false,
    }
}

/// 記録から消えた(古くなって忘れた)指示の形。項目は [`Record::json`] と同じで、
/// 結果の項目は `null`。
fn forgotten_json(id: &str) -> Value {
    json!({
        "id": id,
        "state": "finished",
        "status": null,
        "summary": null,
        "error": null,
        "turns": null,
        "commands": null,
        "replaces": null,
        "replaced_by": null,
        "stopped_by": null,
    })
}

/// 停止の繰り返しは終わらないので、いつも実行のほうが先に終わる。
fn unreachable_stop() -> RunResult {
    RunResult::failed("stopped")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn needs(acts: bool, screen: bool) -> Needs {
        Needs { acts, screen }
    }

    #[test]
    fn protected_pids_are_also_hidden_from_the_screenshots() {
        let options = RuntimeOptions {
            host_app_pid: Some(7),
            capture_hidden_pids: vec![42],
            ..RuntimeOptions::default()
        };
        let merged = with_hidden(options, &[42, 4242]);
        assert_eq!(merged.capture_hidden_pids, vec![42, 4242]);
        // ランタイムが grabber に渡す一覧は、UI のホストを先にして重複を除く。
        assert_eq!(vsa_runtime::hidden_pids(&merged), vec![7, 42, 4242]);
        let agent = Agent::new(
            RuntimeOptions::default(),
            vec![300],
            Arc::new(EventHub::new(1)),
        );
        assert_eq!(agent.options.capture_hidden_pids, vec![300]);
    }

    #[test]
    fn a_dry_run_with_frames_needs_nothing_anywhere() {
        let none = Permissions::default();
        assert!(static_problems(&needs(false, false), None, &none, true).is_empty());
        assert!(static_problems(&needs(false, false), None, &none, false).is_empty());
    }

    #[test]
    fn a_missing_key_is_reported_with_its_variable() {
        let p = static_problems(
            &needs(false, false),
            Some("ANTHROPIC_API_KEY"),
            &Permissions::default(),
            false,
        );
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].code, "missing_key");
        assert_eq!(p[0].message, "APIキーが設定されていない(ANTHROPIC_API_KEY)");
        assert_eq!(p[0].json().get("fix"), None);
    }

    #[test]
    fn a_live_session_on_macos_lists_every_missing_permission_in_japanese() {
        let p = static_problems(&needs(true, true), None, &Permissions::default(), true);
        let messages: Vec<&str> = p.iter().map(|p| p.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "画面収録の許可がない",
                "アクセシビリティの許可がない",
                "入力監視の許可がない"
            ]
        );
        assert!(p.iter().all(|p| p.code == "permission" && p.fix.is_some()));
        assert!(p[0].fix.as_deref().is_some_and(|f| f.contains("開き直す")));
        // 本物の画面のドライランに要るのは画面収録だけ。
        let dry = static_problems(&needs(false, true), None, &Permissions::default(), true);
        assert_eq!(dry.len(), 1);
        assert_eq!(dry[0].message, "画面収録の許可がない");
    }

    #[test]
    fn other_systems_say_what_they_cannot_do() {
        let p = static_problems(&needs(true, true), None, &Permissions::default(), false);
        assert_eq!(p.len(), 2);
        assert!(p.iter().all(|p| p.code == "unsupported"));
    }

    #[test]
    fn a_start_error_adds_a_problem_without_duplicating_the_key() {
        let key = RuntimeError::MissingKey {
            env: "OPENAI_API_KEY".into(),
        };
        let stat = vec![missing_key_problem("OPENAI_API_KEY")];
        assert_eq!(
            merge_problems(stat.clone(), Some(start_problem(&key))).len(),
            1
        );
        let other = start_problem(&RuntimeError::Other("cannot\u{1b} post".into()));
        assert_eq!(other.code, "start_failed");
        assert!(other.message.contains("cannot\\u{1b} post"));
        assert_eq!(merge_problems(stat, Some(other)).len(), 2);
    }
}
