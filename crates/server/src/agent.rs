//! APIの裏にいるエージェント。ランタイム(最初の指示で起動して使い回す)、指示の記録、
//! `if_busy`、待つこと、止めること、指示を受けられない理由(`ready` と `problems`)。
//!
//! 指示は受けた順に1つずつ動く。各指示のフューチャーは実行の前に順番待ちの鍵を取るので、
//! 進み具合のイベントは正しい指示を指す。止めるときは、動いている指示をすべて取り消し、
//! その指示のフューチャーが終わるまでランタイムの指示を止め続ける。そのため、実行が始まる
//! 直前に届いた停止も失われない。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use hyper::StatusCode;
use serde_json::{Value, json};
use tokio::sync::watch;
use vsa_macos::{MissingPermission, PermissionKind, PermissionNeeds, Permissions};
use vsa_runtime::{Mode, RunStatus, Runtime, RuntimeError, RuntimeOptions, wiring};
use vsa_types::text::escape_hidden;

use crate::errors::{ApiError, ErrorCode};
use crate::events::EventHub;
use crate::state::now_rfc3339;
use crate::tasks::{IfBusy, Outcome, Registry, TaskRequest};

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
    let mut fix = format!(
        "システム設定 > プライバシーとセキュリティ > {pane} で、このアプリを許可してください。"
    );
    if m.needs_restart {
        fix.push_str("許可したあと、アプリを開き直してください。");
    }
    Problem {
        code: "permission",
        message: format!("{name}の許可がありません"),
        fix: Some(fix),
    }
}

fn missing_key_problem(env: &str) -> Problem {
    Problem {
        code: "missing_key",
        message: format!("APIキーが設定されていません({})", escape_hidden(env)),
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
                message: "この環境では画面を取り込めません(--frames で画像を渡してください)"
                    .to_owned(),
                fix: None,
            });
        }
        if needs.acts {
            out.push(Problem {
                code: "unsupported",
                message: "この環境ではマウスとキーボードを動かせません".to_owned(),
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
            message: format!("macOSの許可が足りません: {}", escape_hidden(what)),
            fix: Some(escape_hidden(fix)),
        },
        RuntimeError::Unsupported(m) => Problem {
            code: "unsupported",
            message: format!("この環境ではできません: {}", escape_hidden(m)),
            fix: None,
        },
        RuntimeError::Other(m) => Problem {
            code: "start_failed",
            message: format!("エージェントを起動できませんでした: {}", escape_hidden(m)),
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

/// エージェント。設定、ランタイム、指示。
pub struct Agent {
    options: RuntimeOptions,
    protect_pids: Vec<i32>,
    hub: Arc<EventHub>,
    runtime: Mutex<Option<Arc<Runtime>>>,
    start_lock: tokio::sync::Mutex<()>,
    start_error: Mutex<Option<Problem>>,
    registry: Mutex<Registry>,
    cancels: Mutex<HashMap<String, watch::Sender<bool>>>,
    finished: watch::Sender<u64>,
    run_gate: Arc<tokio::sync::Mutex<()>>,
}

impl Agent {
    pub fn new(options: RuntimeOptions, protect_pids: Vec<i32>, hub: Arc<EventHub>) -> Self {
        let (finished, _) = watch::channel(0);
        Self {
            options,
            protect_pids,
            hub,
            runtime: Mutex::new(None),
            start_lock: tokio::sync::Mutex::new(()),
            start_error: Mutex::new(None),
            registry: Mutex::new(Registry::default()),
            cancels: Mutex::new(HashMap::new()),
            finished,
            run_gate: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    fn runtime(&self) -> Option<Arc<Runtime>> {
        lock(&self.runtime).clone()
    }

    /// いまの問題。ランタイムが動いていればない。
    pub fn problems(&self) -> Vec<Problem> {
        if self.runtime().is_some() {
            return Vec::new();
        }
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
        let stat = static_problems(&Needs::of(o), key.as_deref(), &have, macos);
        merge_problems(stat, lock(&self.start_error).clone())
    }

    /// ランタイム。要るならいま起動する。起動の失敗は `problems` に残し、次の指示でまた試す。
    async fn ensure_runtime(&self) -> Result<Arc<Runtime>, ApiError> {
        let _one = self.start_lock.lock().await;
        if let Some(rt) = self.runtime() {
            return Ok(rt);
        }
        // キーがないことは、起動しなくても確かにわかる。
        let key_problems: Vec<Problem> = self
            .problems()
            .into_iter()
            .filter(|p| p.code == "missing_key")
            .collect();
        if !key_problems.is_empty() {
            return Err(ApiError::not_ready(self.problems()));
        }
        let options = self.options.clone();
        let presenter = Arc::clone(&self.hub) as Arc<dyn vsa_types::Presenter>;
        let started = tokio::task::spawn_blocking(move || Runtime::start(options, presenter))
            .await
            .map_err(|e| RuntimeError::Other(format!("the start failed: {e}")))
            .and_then(|r| r);
        match started {
            Ok(rt) => {
                let mut pids = self.protect_pids.clone();
                if let Ok(own) = i32::try_from(std::process::id()) {
                    pids.push(own);
                }
                rt.set_protected_pids(pids);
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

    /// `POST /v1/tasks`。`202` とID、待つリクエストなら `200` と結果。
    pub async fn submit(
        self: &Arc<Self>,
        req: TaskRequest,
    ) -> Result<(StatusCode, Value), ApiError> {
        let running = lock(&self.registry).running_id().map(str::to_owned);
        if let Some(id) = running {
            match req.if_busy {
                IfBusy::Reject => return Err(ApiError::new(ErrorCode::Busy)),
                IfBusy::Steer => {
                    let steered = self.hub.task().as_deref() == Some(id.as_str())
                        && self.runtime().is_some_and(|rt| rt.steer(&req.text));
                    if !steered {
                        return Err(ApiError::new(ErrorCode::Busy));
                    }
                    if req.wait {
                        return Ok((StatusCode::OK, self.wait_for(&id).await));
                    }
                    return Ok((
                        StatusCode::ACCEPTED,
                        json!({ "id": id, "state": "running" }),
                    ));
                }
                IfBusy::Replace => {}
            }
        }
        let rt = self.ensure_runtime().await?;
        let id = {
            let mut reg = lock(&self.registry);
            if reg.running_id().is_some() && req.if_busy != IfBusy::Replace {
                return Err(ApiError::new(ErrorCode::Busy));
            }
            // replace: 動いている指示を先にすべて取り消す。
            self.cancel_all();
            let id = reg.begin(&req.text, &now_rfc3339());
            let (cancel_tx, cancel_rx) = watch::channel(false);
            lock(&self.cancels).insert(id.clone(), cancel_tx);
            (id, cancel_rx)
        };
        let (id, cancel_rx) = id;
        tokio::spawn(Arc::clone(self).run_task(rt, id.clone(), req.text, cancel_rx));
        if req.wait {
            return Ok((StatusCode::OK, self.wait_for(&id).await));
        }
        Ok((
            StatusCode::ACCEPTED,
            json!({ "id": id, "state": "running" }),
        ))
    }

    /// 1つの指示のフューチャー。順番を待ち、取り消されていなければ動かし、結果を記録する。
    async fn run_task(
        self: Arc<Self>,
        rt: Arc<Runtime>,
        id: String,
        text: String,
        mut cancel: watch::Receiver<bool>,
    ) {
        let gate = Arc::clone(&self.run_gate);
        let _turn = gate.lock().await;
        let outcome = if *cancel.borrow() {
            Outcome::not_run(RunStatus::Stopped, "始まる前に止めました")
        } else {
            self.hub.set_task(Some(&id));
            let keep_stopping = {
                let rt = Arc::clone(&rt);
                async move {
                    let _ = cancel.wait_for(|c| *c).await;
                    loop {
                        rt.stop_handle().stop("stopped");
                        tokio::time::sleep(STOP_REPEAT).await;
                    }
                }
            };
            let result = tokio::select! {
                r = rt.run(&text) => r,
                () = keep_stopping => unreachable_stop(),
            };
            Outcome::from_result(&result)
        };
        self.hub.set_task(None);
        lock(&self.cancels).remove(&id);
        let json = lock(&self.registry)
            .finish(&id, outcome, &now_rfc3339())
            .map(crate::tasks::Record::json);
        if let Some(data) = json {
            self.hub.publish("result", data);
        }
        self.finished.send_modify(|n| *n += 1);
    }

    /// 動いている指示をすべて取り消す。1つでもあれば true。
    fn cancel_all(&self) -> bool {
        let cancels = lock(&self.cancels);
        for tx in cancels.values() {
            let _ = tx.send(true);
        }
        !cancels.is_empty()
    }

    /// `POST /v1/stop`。
    pub fn stop(&self) -> bool {
        let running = lock(&self.registry).running_id().is_some();
        self.cancel_all();
        running
    }

    /// 指示が終わったら、その JSON。
    pub async fn wait_for(&self, id: &str) -> Value {
        let mut rx = self.finished.subscribe();
        loop {
            if let Some(r) = lock(&self.registry).get(id)
                && r.finished.is_some()
            {
                return r.json();
            }
            if rx.changed().await.is_err() {
                return json!({ "id": id, "state": "running" });
            }
        }
    }

    /// `GET /v1/tasks/{id}`。
    pub fn task(&self, id: &str) -> Option<Value> {
        lock(&self.registry).get(id).map(crate::tasks::Record::json)
    }

    /// `GET /v1/status`。
    pub fn status(&self) -> Value {
        let problems = self.problems();
        let (task, last) = {
            let reg = lock(&self.registry);
            (
                reg.running().map(|r| r.running_json(&self.hub.detail())),
                reg.last().and_then(crate::tasks::Record::last_json),
            )
        };
        let o = &self.options;
        json!({
            "state": if task.is_some() { "running" } else { "idle" },
            "task": task,
            "last": last,
            "model": escape_hidden(o.provider.trim()),
            "mode": o.mode.to_string(),
            "live": o.live,
            "autonomy": o.autonomy.to_string(),
            "ready": problems.is_empty(),
            "problems": problems.iter().map(Problem::json).collect::<Vec<_>>(),
        })
    }

    /// すべて止め、指示が終わるのを最大 `wait` 待ち、ランタイムを閉じる(押したままの入力は離す)。
    pub async fn shutdown(&self, wait: Duration) {
        self.cancel_all();
        let mut rx = self.finished.subscribe();
        let _ = tokio::time::timeout(wait, async {
            while !lock(&self.cancels).is_empty() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await;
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

/// 停止の繰り返しは終わらないので、いつも実行のほうが先に終わる。
fn unreachable_stop() -> vsa_runtime::RunResult {
    vsa_runtime::RunResult::failed("stopped")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn needs(acts: bool, screen: bool) -> Needs {
        Needs { acts, screen }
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
        assert_eq!(
            p[0].message,
            "APIキーが設定されていません(ANTHROPIC_API_KEY)"
        );
        assert_eq!(p[0].json().get("fix"), None);
    }

    #[test]
    fn a_live_session_on_macos_lists_every_missing_permission_in_japanese() {
        let p = static_problems(&needs(true, true), None, &Permissions::default(), true);
        let messages: Vec<&str> = p.iter().map(|p| p.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "画面収録の許可がありません",
                "アクセシビリティの許可がありません",
                "入力監視の許可がありません"
            ]
        );
        assert!(p.iter().all(|p| p.code == "permission" && p.fix.is_some()));
        assert!(
            p[0].fix
                .as_deref()
                .is_some_and(|f| f.contains("開き直して"))
        );
        // 本物の画面のドライランに要るのは画面収録だけ。
        let dry = static_problems(&needs(false, true), None, &Permissions::default(), true);
        assert_eq!(dry.len(), 1);
        assert_eq!(dry[0].message, "画面収録の許可がありません");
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
