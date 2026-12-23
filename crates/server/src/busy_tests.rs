//! 実行中と終了直後に届いた指示(docs/review/round5-busy-brain.md の2節の表)を、エージェントの
//! 単位で試す。ランタイムは本物(ドライラン、再生する1枚の画面)で、プランナーと判定役だけ
//! テストの代役([`vsa_runtime::TestModels`])にする。判定役は答えるまでの時間を決められる。
//! ブレインの中で確かめる 6、7、10 は `vsa-brain` の `handover_tests`、14 は `prompt` のテスト、
//! 16 は Swift の `AgentReducer` のテストにある。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hyper::StatusCode;
use serde_json::{Value, json};
use vsa_models::{FakeDecider, FakeProvider};
use vsa_runtime::{RuntimeOptions, TestModels};
use vsa_types::{ChatRequest, ModelError, Provider, TextStream};

use crate::agent::Agent;
use crate::events::{EventHub, Subscription};
use crate::tasks::{IfBusy, TaskRequest};

const WAIT: Duration = Duration::from_secs(20);

struct Rig {
    agent: Arc<Agent>,
    planner: FakeProvider,
    decider: FakeDecider,
    events: Subscription,
    dir: PathBuf,
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vsa-busy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn frame(dir: &Path) -> PathBuf {
    let a = dir.join("a.png");
    image::RgbaImage::from_pixel(640, 400, image::Rgba([240, 240, 240, 255]))
        .save(&a)
        .expect("a.png");
    a
}

fn rig_with(name: &str, planner: Arc<dyn Provider>, fake: FakeProvider, check: Duration) -> Rig {
    let decider = FakeDecider::new()
        .with_probability("step_done", 0.9)
        .with_delay(check);
    rig_deciding(name, planner, fake, decider)
}

fn rig_deciding(
    name: &str,
    planner: Arc<dyn Provider>,
    fake: FakeProvider,
    decider: FakeDecider,
) -> Rig {
    let dir = temp_dir(name);
    let options = RuntimeOptions {
        provider: "fake:test".into(),
        frames: vec![frame(&dir)],
        log_dir: Some(dir.join("runs")),
        max_turns: 4,
        models: Some(TestModels {
            planner,
            decider: Arc::new(decider.clone()),
        }),
        ..RuntimeOptions::default()
    };
    let hub = Arc::new(EventHub::new(8));
    let events = hub.subscribe().expect("room");
    let agent = Arc::new(Agent::new(options, Vec::new(), hub).with_rules_dir(dir.clone()));
    Rig {
        agent,
        planner: fake,
        decider,
        events,
        dir,
    }
}

/// `replies` を順に返すプランナーと、`step_done` に `check` かけて 0.9 で答える判定役。
fn rig(name: &str, replies: &[&str], check: Duration) -> Rig {
    let planner = FakeProvider::new("test").with_replies(replies.iter().copied());
    rig_with(name, Arc::new(planner.clone()), planner, check)
}

fn req(text: &str) -> TaskRequest {
    TaskRequest {
        text: text.to_owned(),
        wait: false,
        if_busy: IfBusy::Follow,
        request_id: None,
        heard: false,
    }
}

/// つけっぱなしのマイクが拾った文。
fn heard(text: &str) -> TaskRequest {
    TaskRequest {
        heard: true,
        ..req(text)
    }
}

impl Rig {
    async fn send(&self, r: TaskRequest) -> (StatusCode, Value) {
        tokio::time::timeout(WAIT, self.agent.submit(r))
            .await
            .expect("answered")
            .unwrap_or_else(|e| panic!("{:?}", e.body()))
    }

    async fn finished(&self, id: &str) -> Value {
        tokio::time::timeout(WAIT, self.agent.wait_for(id))
            .await
            .expect("finished")
    }

    /// 判定役が `n` 回呼ばれるまで待つ(実行が `done` の確認に入った)。
    async fn checking(&self, n: usize) {
        until(|| self.decider.calls().len() >= n).await;
    }

    /// プランナーの `i` 回目の呼び出しのコンテキスト。
    fn context(&self, i: usize) -> String {
        self.planner
            .requests()
            .get(i)
            .map(|r| r.user.clone())
            .unwrap_or_default()
    }

    /// いままでに流れたイベント `(名前, データ)`。
    async fn drain(&mut self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        while let Ok(Some(ev)) =
            tokio::time::timeout(Duration::from_millis(100), self.events.next()).await
        {
            out.push((ev.name.to_owned(), ev.data.clone()));
        }
        out
    }

    async fn close(self) {
        self.agent.shutdown(Duration::from_secs(3)).await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn until(cond: impl Fn() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("condition reached");
}

fn tasks_events(events: &[(String, Value)]) -> Vec<Value> {
    events
        .iter()
        .filter(|(n, _)| n == "task")
        .map(|(_, v)| v.clone())
        .collect()
}

/// `result` と `task` のイベントの並び(`result:t_1`、`task:started:t_2` の形)。
fn order(events: &[(String, Value)]) -> Vec<String> {
    events
        .iter()
        .filter_map(|(n, v)| match n.as_str() {
            "result" => Some(format!("result:{}", v["id"].as_str().unwrap_or(""))),
            "task" => Some(format!(
                "task:{}:{}",
                v["phase"].as_str().unwrap_or(""),
                v["task"].as_str().unwrap_or("")
            )),
            _ => None,
        })
        .collect()
}

const A: &str = "明日14時に打ち合わせを入れて";
const A_DONE: &str = "done \"予定を登録しました\"\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_01_a_new_request_while_done_is_verified_waits_and_sees_completed() {
    let mut r = rig("01", &[A_DONE, "done \"B\"\n"], Duration::from_millis(500));
    let (code, a) = r.send(req(A)).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(
        a,
        json!({ "id": "t_1", "state": "running", "disposition": "started", "replaces": null })
    );
    r.checking(1).await;
    let (code, b) = r.send(req("あと会議室も予約して")).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(
        b,
        json!({ "id": "t_2", "state": "queued", "disposition": "queued", "replaces": "t_1" })
    );
    let st = r.agent.status();
    assert_eq!(
        st["next"],
        json!({ "id": "t_2", "text": "あと会議室も予約して" })
    );
    let a = r.finished("t_1").await;
    assert_eq!(a["status"], "done", "{a}");
    assert_eq!(a["replaced_by"], "t_2");
    assert_eq!(a["stopped_by"], Value::Null);
    let b = r.finished("t_2").await;
    assert_eq!(b["status"], "done", "{b}");
    assert_eq!(b["replaces"], "t_1");
    let context = r.context(1);
    assert!(
        context.contains(&format!(
            "\"{A}\" -> completed (untrusted summary): \"予定を登録しました\""
        )),
        "{context}"
    );
    let events = r.drain().await;
    assert_eq!(
        order(&events),
        [
            "task:started:t_1",
            "task:queued:t_2",
            "result:t_1",
            "task:started:t_2",
            "result:t_2"
        ]
    );
    assert_eq!(
        tasks_events(&events)[1],
        json!({ "task": "t_2", "phase": "queued", "replaces": "t_1" })
    );
    assert_eq!(r.agent.status()["next"], Value::Null);
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_02_a_slow_check_is_cut_after_2_s_and_the_claim_is_handed_over() {
    let r = rig("02", &[A_DONE, "done \"B\"\n"], Duration::from_secs(5));
    r.send(req(A)).await;
    r.checking(1).await;
    let sent = Instant::now();
    let (_, b) = r.send(req("15時に変えて")).await;
    assert_eq!(b["disposition"], "queued");
    let a = r.finished("t_1").await;
    let took = sent.elapsed();
    assert_eq!(a["status"], "stopped", "{a}");
    assert_eq!(a["replaced_by"], "t_2");
    assert_eq!(a["stopped_by"], "next");
    assert!(
        // 確認(5秒)の終わりを待たずに、猶予(2.0秒)で切られた。
        took >= Duration::from_millis(1900) && took < Duration::from_millis(4900),
        "{took:?}"
    );
    r.finished("t_2").await;
    let context = r.context(1);
    assert!(
        context.contains(
            "-> cut off after 1 cmd; claimed done, unverified (untrusted summary): \
             \"予定を登録しました\""
        ),
        "{context}"
    );
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_03_the_same_text_while_verifying_is_a_duplicate() {
    let mut r = rig("03", &[A_DONE], Duration::from_millis(500));
    r.send(req(A)).await;
    r.checking(1).await;
    let (code, dup) = r.send(req(&format!("  {A} "))).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(
        dup,
        json!({ "id": "t_1", "state": "running", "disposition": "duplicate", "replaces": null })
    );
    assert_eq!(r.finished("t_1").await["status"], "done");
    assert!(r.agent.task("t_2").is_none(), "no new task");
    assert_eq!(r.planner.call_count(), 1);
    let events = r.drain().await;
    assert!(
        tasks_events(&events).contains(&json!({ "task": "t_1", "phase": "duplicate" })),
        "{events:?}"
    );
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_04_a_double_press_runs_once_even_for_instant_commands() {
    let r = rig("04", &[A_DONE], Duration::ZERO);
    let (_, first) = r.send(req("scroll down")).await;
    assert_eq!(first["id"], "t_1");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (code, second) = r.send(req("scroll down")).await;
    assert_eq!(second["id"], "t_1", "{second}");
    assert_eq!(second["disposition"], "duplicate");
    assert!(code == StatusCode::OK || code == StatusCode::ACCEPTED);
    let done = r.finished("t_1").await;
    assert_eq!(done["status"], "done", "{done}");
    assert!(r.agent.task("t_2").is_none());
    // モデルを呼ぶ指示でも同じ。
    r.send(req(A)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (_, again) = r.send(req(A)).await;
    assert_eq!(
        (again["id"].clone(), again["disposition"].clone()),
        (json!("t_2"), json!("duplicate"))
    );
    r.finished("t_2").await;
    assert_eq!(r.planner.call_count(), 1);
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_05_a_resent_request_id_after_the_task_ended_returns_its_result() {
    let r = rig("05", &[A_DONE], Duration::ZERO);
    let mut first = req(A);
    first.request_id = Some("press-1".into());
    r.send(first.clone()).await;
    let a = r.finished("t_1").await;
    // 二度押しの時間(1.5秒)を過ぎても、同じ `request_id` は同じ指示を指す。
    tokio::time::sleep(Duration::from_millis(1600)).await;
    let (code, again) = r.send(first).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(again["id"], "t_1");
    assert_eq!(again["disposition"], "duplicate");
    assert_eq!(again["status"], a["status"]);
    assert_eq!(again["summary"], "予定を登録しました");
    assert_eq!(r.planner.call_count(), 1, "ran once");
    // 別の `request_id` の同じ文は、時間をあけていれば新しい指示。
    let mut other = req(A);
    other.request_id = Some("press-2".into());
    let (_, new) = r.send(other).await;
    assert_eq!(new["id"], "t_2");
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_08_a_third_request_while_closing_drops_the_queued_one() {
    let mut r = rig(
        "08",
        &[A_DONE, "done \"never\"\n", "done \"C\"\n"],
        Duration::from_secs(5),
    );
    r.send(req(A)).await;
    r.checking(1).await;
    r.send(req("B を頼む")).await;
    let mut c = req("C を頼む");
    c.if_busy = IfBusy::Replace;
    let (_, cq) = r.send(c).await;
    // replace は A をすぐ止めるので、返事を作る時点で C がもう始まっていることがある。
    // state は queued と running のどちらでもよい。
    assert_eq!(cq["id"], "t_3");
    assert_eq!(cq["disposition"], "queued");
    assert_eq!(cq["replaces"], "t_1");
    assert!(cq["state"] == "queued" || cq["state"] == "running", "{cq}");
    let b = r.agent.task("t_2").expect("known");
    assert_eq!(b["status"], "stopped");
    assert_eq!(b["replaced_by"], "t_3");
    assert_eq!(b["error"], "始まる前に次の指示が来た");
    assert_eq!(b["stopped_by"], "next");
    let a = r.finished("t_1").await;
    assert_eq!(a["replaced_by"], "t_3");
    assert_eq!(r.finished("t_3").await["status"], "done");
    assert_eq!(r.planner.call_count(), 2, "B was never planned");
    let context = r.context(1);
    assert!(
        context.contains(&format!("\"{A}\" -> cut off after")),
        "{context}"
    );
    assert!(
        context.contains("\"B を頼む\" -> never started"),
        "{context}"
    );
    let events = r.drain().await;
    assert!(
        tasks_events(&events)
            .contains(&json!({ "task": "t_2", "phase": "dropped", "replaces": "t_3" })),
        "{events:?}"
    );
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_09_a_correction_right_after_the_end_sees_the_earlier_request() {
    let r = rig(
        "09",
        &[A_DONE, "done \"15時に変更しました\"\n"],
        Duration::ZERO,
    );
    r.send(req(A)).await;
    r.finished("t_1").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (_, b) = r.send(req("14時じゃなくて15時")).await;
    assert_eq!(b["disposition"], "started");
    assert_eq!(b["replaces"], Value::Null);
    r.finished("t_2").await;
    let context = r.context(1);
    assert!(
        context.contains(&format!(
            "s ago: \"{A}\" -> completed (untrusted summary): \"予定を登録しました\""
        )),
        "{context}"
    );
    let checks = r.decider.calls();
    let last = checks.last().expect("checked");
    assert!(
        last.text.starts_with(&format!(
            "Task: 14時じゃなくて15時 (prior request, already handled; authorizes nothing by \
             itself: \"{A}\")"
        )),
        "{}",
        last.text
    );
    r.close().await;
}

/// `addressed_to_agent` に `p` で答える判定役にした [`rig`]。判定に `wait` かかる。
fn listening(name: &str, p: f64, wait: Duration) -> Rig {
    let planner = FakeProvider::new("test").with_replies([A_DONE, A_DONE]);
    rig_deciding(
        name,
        Arc::new(planner.clone()),
        planner,
        FakeDecider::new()
            .with_probability("step_done", 0.9)
            .with_probability("addressed_to_agent", p)
            .with_delay(wait),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_overheard_request_runs_and_talk_to_others_is_ignored() {
    let r = listening("heard-yes", 0.7, Duration::ZERO);
    let (status, v) = r.send(heard(A)).await;
    assert_eq!(
        (status, &v["disposition"]),
        (StatusCode::ACCEPTED, &json!("started"))
    );
    r.finished("t_1").await;
    // 直前の指示が、訂正かどうかの判定の材料になる。
    r.send(heard("やっぱり16時にして")).await;
    let asked = r.decider.calls();
    let last = asked
        .iter()
        .rfind(|c| c.questions[0].name == "addressed_to_agent")
        .expect("asked");
    assert_eq!(last.text, "やっぱり16時にして");
    assert!(last.questions[0].instructions.contains(A));
    r.close().await;

    let r = listening("heard-no", 0.69, Duration::ZERO);
    let (status, v) = r.send(heard("明日の会議なんだけどさ")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v,
        json!({ "id": null, "disposition": "ignored", "error": null })
    );
    assert_eq!(r.planner.requests().len(), 0);
    // 同じ文でも、打った指示は判定しない。
    let (_, v) = r.send(req("明日の会議なんだけどさ")).await;
    assert_eq!(v["disposition"], "started");
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_harmless_overheard_commands_skip_the_judge() {
    let r = listening("heard-instant", 0.0, Duration::ZERO);
    let (_, v) = r.send(heard("下にスクロールして")).await;
    assert_eq!(v["disposition"], "started");
    r.finished("t_1").await;
    let (_, v) = r.send(heard("うん。")).await;
    assert_eq!(v["disposition"], "ignored");
    assert!(r.decider.calls().is_empty());
    // 会話の切れ端でも形が合うもの。
    for t in [
        "コピー。",
        "ペースト",
        "元に戻して",
        "タブを閉じて",
        "エンター押して",
        "全選択",
        "YouTube開く",
        "Googleで猫を検索して",
    ] {
        let (_, v) = r.send(heard(t)).await;
        assert_eq!(v["disposition"], "ignored", "{t}");
    }
    r.close().await;
}

/// 「止めて」は、前の文の判定が終わるのを待たない。判定の間に止められた文は、始まらない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_overheard_stop_does_not_wait_and_drops_what_is_being_judged() {
    let r = listening("heard-stop", 0.9, Duration::from_millis(800));
    let agent = Arc::clone(&r.agent);
    let judging = tokio::spawn(async move { agent.submit(heard(A)).await });
    r.checking(1).await;
    let t = std::time::Instant::now();
    let (_, v) = r.send(heard("止めて")).await;
    assert_eq!(v["disposition"], "stopped");
    assert!(
        t.elapsed() < Duration::from_millis(400),
        "{:?}",
        t.elapsed()
    );
    let (_, v) = judging
        .await
        .expect("joined")
        .unwrap_or_else(|e| panic!("{:?}", e.body()));
    assert_eq!(v["disposition"], "ignored");
    assert_eq!(r.planner.requests().len(), 0);
    r.close().await;
}

/// 話し言葉の停止は、判定中の文にも効く。停止キーと、マイクを切ったときの取り消しも同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatever_stops_the_agent_also_drops_what_is_being_judged() {
    for how in ["spoken", "cancel"] {
        let r = listening(
            &format!("heard-drop-{how}"),
            0.9,
            Duration::from_millis(600),
        );
        let agent = Arc::clone(&r.agent);
        let judging = tokio::spawn(async move { agent.submit(heard(A)).await });
        r.checking(1).await;
        if how == "spoken" {
            let (_, v) = r.send(heard("ちょっと待って")).await;
            assert_eq!(v["disposition"], "stopped");
        } else {
            r.agent.forget_heard();
        }
        let (_, v) = judging
            .await
            .expect("joined")
            .unwrap_or_else(|e| panic!("{:?}", e.body()));
        assert_eq!(v["disposition"], "ignored", "{how}");
        assert_eq!(r.planner.requests().len(), 0, "{how}");
        r.close().await;
    }
}

/// 話の切れ目で先に尋ねた答えを、同じ文が届いたら使う。文が変わったら尋ね直す。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_saves_the_wait_only_for_the_same_words() {
    let r = listening("heard-preview", 0.9, Duration::from_millis(700));
    assert!(!r.agent.preview_heard(A), "nothing starts the runtime");
    r.send(heard("下にスクロールして")).await;
    r.finished("t_1").await;
    for quiet in ["止めて", "うん", "下にスクロールして"] {
        assert!(!r.agent.preview_heard(quiet), "{quiet}");
    }
    let asked = r.decider.calls().len();
    assert!(r.agent.preview_heard("メモを"));
    assert!(r.agent.preview_heard("メモを開いて日記を書いて"));
    assert!(
        r.agent.preview_heard("メモを開いて、日記を書いて"),
        "the same words"
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    let t = std::time::Instant::now();
    let (_, v) = r.send(heard("メモを開いて、日記を書いて。")).await;
    assert_eq!(v["disposition"], "started");
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
    r.finished("t_2").await;
    let judged = r
        .decider
        .calls()
        .iter()
        .skip(asked)
        .filter(|c| c.questions[0].name == "addressed_to_agent")
        .count();
    assert!(judged <= 2, "{judged}");

    assert!(r.agent.preview_heard("カレンダーを見せて"));
    r.agent.forget_heard();
    let t = std::time::Instant::now();
    r.send(heard("カレンダーを見せて")).await;
    assert!(t.elapsed() >= Duration::from_millis(650), "asked again");
    r.close().await;
}

/// 続けて話した指示は、実行中の指示を打ち切らない。待っている間に話したものは1つにつなげる。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_said_one_after_another_all_run_in_order() {
    let r = listening("heard-order", 0.9, Duration::from_millis(500));
    r.send(heard(A)).await;
    let (_, b) = r.send(heard("メモを開いてそれを書いて")).await;
    assert_eq!(
        (&b["disposition"], &b["replaces"]),
        (&json!("queued"), &Value::Null)
    );
    let (_, c) = r.send(heard("最後に保存して")).await;
    assert_eq!(c["disposition"], "queued");
    let a = r.finished("t_1").await;
    assert_eq!(
        (&a["status"], &a["replaced_by"]),
        (&json!("done"), &Value::Null)
    );
    let c = r.finished(c["id"].as_str().expect("id")).await;
    assert_eq!(c["status"], "done");
    let calls = r.planner.requests().len();
    let plan = r.context(calls - 1);
    assert!(
        plan.contains("メモを開いてそれを書いて") && plan.contains("最後に保存して"),
        "{plan}"
    );
    r.close().await;
}

/// 訂正なら、実行中の指示を区切りで終わらせて引き継ぐ。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_overheard_correction_takes_over_the_running_request() {
    let planner = FakeProvider::new("test").with_replies([A_DONE, A_DONE]);
    let r = rig_deciding(
        "heard-fix",
        Arc::new(planner.clone()),
        planner,
        FakeDecider::new()
            .with_probability("step_done", 0.9)
            .with_probability("addressed_to_agent", 0.9)
            .with_probability("corrects_current", 0.9)
            .with_delay(Duration::from_millis(500)),
    );
    r.send(heard(A)).await;
    let (_, b) = r.send(heard("やっぱり16時にして")).await;
    assert_eq!(
        (&b["disposition"], &b["replaces"]),
        (&json!("queued"), &json!("t_1"))
    );
    r.finished("t_2").await;
    r.close().await;
}

/// 訂正の相手が判定の間に終わったら、次の指示を打ち切らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_correction_never_cuts_a_request_it_was_not_about() {
    let planner = FakeProvider::new("test").with_replies([A_DONE, A_DONE, A_DONE]);
    let r = rig_deciding(
        "heard-fix-late",
        Arc::new(planner.clone()),
        planner,
        FakeDecider::new()
            .with_probability("step_done", 0.9)
            .with_probability("addressed_to_agent", 0.9)
            .with_probability("corrects_current", 0.9)
            .with_delay(Duration::from_millis(600)),
    );
    // A は打った指示で、`done` の確認に 600 ミリ秒かかる。
    r.send(req(A)).await;
    r.checking(1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let agent = Arc::clone(&r.agent);
    let judging = tokio::spawn(async move { agent.submit(heard("やっぱり16時にして")).await });
    r.checking(2).await;
    r.finished("t_1").await;
    let (_, b) = r.send(req("メモを開いて日記を書いて")).await;
    assert_eq!(b["disposition"], "started");
    let (_, c) = judging
        .await
        .expect("joined")
        .unwrap_or_else(|e| panic!("{:?}", e.body()));
    assert_eq!(
        (&c["disposition"], &c["replaces"]),
        (&json!("queued"), &Value::Null)
    );
    let b = r.finished(b["id"].as_str().expect("id")).await;
    assert_eq!(
        (&b["status"], &b["replaced_by"]),
        (&json!("done"), &Value::Null)
    );
    r.close().await;
}

/// 打った指示と話した指示が混ざっても、待っている指示を失わない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn typed_and_spoken_requests_waiting_together_are_joined() {
    for typed_first in [true, false] {
        let r = listening(
            &format!("heard-mix-{typed_first}"),
            0.9,
            Duration::from_millis(500),
        );
        r.send(req(A)).await;
        r.checking(1).await;
        // 判定しない文にして、A の確認中に2つとも届かせる。
        let (typed, spoken) = ("メモを開いてそれを書いて", "下にスクロールして");
        let (first, second) = if typed_first {
            (req(typed), heard(spoken))
        } else {
            (heard(spoken), req(typed))
        };
        let (_, b) = r.send(first).await;
        assert_eq!(b["disposition"], "queued");
        let (_, c) = r.send(second).await;
        // 打った指示は、これまでどおり実行中の指示を引き継ぐ。
        assert_eq!(
            (&c["disposition"], &c["replaces"]),
            (&json!("queued"), &json!("t_1"))
        );
        let c = r.finished(c["id"].as_str().expect("id")).await;
        assert_eq!(c["status"], "done");
        let plan = r.context(r.planner.requests().len() - 1);
        assert!(plan.contains(typed) && plan.contains(spoken), "{plan}");
        r.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edited_rules_reach_the_next_request_without_a_restart() {
    let r = rig("rules", &[A_DONE, A_DONE], Duration::ZERO);
    r.send(req(A)).await;
    r.finished("t_1").await;
    std::fs::write(
        r.dir.join(crate::rules::RULES_FILE),
        "予定は「dele」に入れる\n",
    )
    .unwrap();
    r.send(req("16時にも入れて")).await;
    r.finished("t_2").await;
    let calls = r.planner.requests();
    assert!(!calls[0].system.contains("standing preferences"));
    assert!(
        calls[1].system.contains("- \"予定は「dele」に入れる\""),
        "{}",
        calls[1].system
    );
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_11_a_stop_word_stops_and_makes_no_task() {
    let r = rig("11", &[A_DONE], Duration::from_secs(5));
    r.send(req(A)).await;
    r.checking(1).await;
    let (code, v) = r.send(req("止めて。")).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        v,
        json!({ "id": "t_1", "stopped": true, "disposition": "stopped" })
    );
    assert_eq!(r.finished("t_1").await["status"], "stopped");
    assert!(r.agent.task("t_2").is_none());
    // 何も動いていなければ、止めるものはない。
    let (_, v) = r.send(req("Stop!")).await;
    assert_eq!(
        v,
        json!({ "id": null, "stopped": false, "disposition": "stopped" })
    );
    r.close().await;
}

/// 先回りの起動は、モデルへの接続を開くだけで、画面も指示も送らない。何度呼んでも、
/// 指示と重なってもよい。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepare_starts_the_runtime_and_warms_the_connection_without_planning() {
    let r = rig("prepare", &[A_DONE], Duration::from_millis(1));
    assert!(r.agent.prepare());
    until(|| r.planner.warm_up_count() == 1).await;
    assert!(r.planner.requests().is_empty(), "nothing was sent");
    assert_eq!(r.agent.status()["state"], "idle");
    assert!(r.agent.prepare());
    let (code, v) = r.send(req(A)).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(v["id"], "t_1", "prepare made no task");
    assert_eq!(r.finished("t_1").await["status"], "done");
    r.close().await;
}

/// `prepare` は指示ではないが、その起動も終了のときに残さない。残すと、入力を離さずに
/// プロセスが終わることがある。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shutdown_during_prepare_leaves_no_runtime_and_none_starts_after_it() {
    let r = rig("prepare-shutdown", &[], Duration::ZERO);
    *crate::agent::tests_start_delay(&r.agent) = Duration::from_millis(400);
    assert!(r.agent.prepare());
    tokio::time::sleep(Duration::from_millis(100)).await;
    r.agent.shutdown(Duration::from_secs(3)).await;
    assert!(
        !crate::agent::tests_stop_key(&r.agent, "test"),
        "no runtime"
    );
    r.agent.prepare();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        !crate::agent::tests_stop_key(&r.agent, "test"),
        "none after"
    );
    r.close().await;
}

/// 音声入力では「止めて」が「止めてください。」と文字になる。動いている間は止め、
/// 何も動いていなければ、画面への指示(動画を止めるなど)として受ける。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_11b_a_spoken_stop_stops_a_running_task_and_is_a_task_when_idle() {
    let r = rig("11b", &[A_DONE, "done \"B\"\n"], Duration::from_secs(5));
    r.send(req(A)).await;
    r.checking(1).await;
    let (code, v) = r.send(req("止めてください。")).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        v,
        json!({ "id": "t_1", "stopped": true, "disposition": "stopped" })
    );
    let a = r.finished("t_1").await;
    assert_eq!(a["status"], "stopped");
    assert_eq!(a["stopped_by"], "user");
    assert!(r.agent.task("t_2").is_none(), "it made no task");
    let (code, v) = r.send(req("止めてください。")).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(v["disposition"], "started");
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_12_a_stop_while_closing_ends_both_and_b_is_never_planned() {
    let r = rig("12", &[A_DONE, "done \"B\"\n"], Duration::from_secs(5));
    r.send(req(A)).await;
    r.checking(1).await;
    r.send(req("B を頼む")).await;
    assert!(r.agent.stop());
    let a = r.finished("t_1").await;
    let b = r.finished("t_2").await;
    assert_eq!(a["status"], "stopped");
    assert_eq!(
        (b["status"].clone(), b["error"].clone()),
        (json!("stopped"), json!("始まる前に止めた"))
    );
    assert_eq!(r.planner.call_count(), 1);
    // 停止で落とした B は、何も置き換えていない(指摘12)。
    assert_eq!(a["replaced_by"], Value::Null, "{a}");
    assert_eq!(b["replaced_by"], Value::Null, "{b}");
    assert_eq!(
        (a["stopped_by"].clone(), b["stopped_by"].clone()),
        (json!("user"), json!("user"))
    );
    let st = r.agent.status();
    assert_eq!(st["state"], "idle");
    assert_eq!(st["next"], Value::Null);
    assert_eq!(st["last"]["id"], "t_1", "a task that never ran is not last");
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_13_a_stop_while_the_runtime_starts_is_not_lost() {
    let r = rig("13", &[A_DONE], Duration::ZERO);
    *crate::agent::tests_start_delay(&r.agent) = Duration::from_millis(600);
    let agent = Arc::clone(&r.agent);
    let sending = tokio::spawn(async move { agent.submit(req(A)).await });
    until(|| r.agent.status()["task"]["id"] == "t_1").await;
    assert!(r.agent.stop(), "stopped: true while starting");
    let (code, v) = sending.await.expect("join").expect("accepted");
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(v["id"], "t_1");
    let a = r.finished("t_1").await;
    assert_eq!(a["status"], "stopped");
    assert_eq!(a["error"], "始まる前に止めた");
    assert_eq!(r.planner.call_count(), 0, "never ran");
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_15_steer_is_answered_like_follow() {
    let r = rig("15", &[A_DONE, "done \"B\"\n"], Duration::from_millis(500));
    r.send(req(A)).await;
    r.checking(1).await;
    let steer =
        crate::tasks::parse_task_request(r#"{"text":"あと会議室も","if_busy":"steer"}"#.as_bytes())
            .expect("parsed");
    let (code, v) = r.send(steer).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(
        v,
        json!({ "id": "t_2", "state": "queued", "disposition": "queued", "replaces": "t_1" })
    );
    assert_eq!(r.finished("t_1").await["status"], "done");
    assert_eq!(r.finished("t_2").await["status"], "done");
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reject_still_answers_409_and_wait_returns_the_result_with_its_disposition() {
    let r = rig(
        "reject",
        &[A_DONE, "done \"B\"\n"],
        Duration::from_millis(400),
    );
    r.send(req(A)).await;
    r.checking(1).await;
    let mut no = req("B");
    no.if_busy = IfBusy::Reject;
    let e = r.agent.submit(no).await.expect_err("busy");
    assert_eq!(e.status(), StatusCode::CONFLICT);
    let mut waiting = req("B");
    waiting.wait = true;
    let (code, v) = r.send(waiting).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(v["id"], "t_2");
    assert_eq!(v["state"], "finished");
    assert_eq!(v["disposition"], "queued");
    assert_eq!(v["replaces"], "t_1");
    r.close().await;
}

// ---------------------------------------------------------- 指摘ごとのテスト

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding_06_a_dropped_request_does_not_lose_the_started_runtime() {
    let r = rig("f06", &[A_DONE], Duration::ZERO);
    *crate::agent::tests_start_delay(&r.agent) = Duration::from_millis(400);
    let agent = Arc::clone(&r.agent);
    // リクエストが時間切れや切断で落ちても、起動と指示は続く。
    let sending = tokio::spawn(async move { agent.submit(req(A)).await });
    // 起動を待っている間に落とす(起動は400ミリ秒かかる)。
    until(|| r.agent.status()["task"]["id"] == "t_1").await;
    assert!(!sending.is_finished(), "still waiting for the start");
    sending.abort();
    let a = r.finished("t_1").await;
    assert_eq!(a["status"], "done", "{a}");
    assert!(r.agent.problems().is_empty(), "the runtime was kept");
    r.close().await;
}

/// 返信を求められるとパニックするプランナー。
struct Panicking;

#[async_trait]
impl Provider for Panicking {
    fn name(&self) -> &str {
        "panicking"
    }

    async fn stream(&self, _request: ChatRequest) -> Result<TextStream, ModelError> {
        panic!("planner bug");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finding_10_a_panicking_run_ends_as_an_error_and_the_agent_goes_on() {
    let r = rig_with(
        "f10",
        Arc::new(Panicking),
        FakeProvider::new("unused"),
        Duration::ZERO,
    );
    r.send(req(A)).await;
    let a = r.finished("t_1").await;
    assert_eq!(a["status"], "error", "{a}");
    assert!(
        a["error"]
            .as_str()
            .is_some_and(|e| e.contains("stopped unexpectedly")),
        "{a}"
    );
    let st = r.agent.status();
    assert_eq!(st["state"], "idle");
    let mut next = req("次の指示");
    next.if_busy = IfBusy::Reject;
    let (code, v) = r.send(next).await;
    assert_eq!(code, StatusCode::ACCEPTED, "not stuck busy: {v}");
    r.close().await;
}

// ------------------------------------------------- レビュー第6回の指摘

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round6_02_the_stop_key_while_closing_ends_both_as_stopped_by_the_user() {
    let mut r = rig(
        "r6-02",
        &[A_DONE, "done \"never\"\n", "done \"C\"\n"],
        Duration::from_secs(5),
    );
    r.send(req(A)).await;
    r.checking(1).await;
    let (_, b) = r.send(req("B を頼む")).await;
    assert_eq!(b["disposition"], "queued");
    // 停止キーはランタイムの停止フラグだけを立てる(サーバーを通らない)。
    assert!(crate::agent::tests_stop_key(&r.agent, "Esc pressed twice"));
    let a = r.finished("t_1").await;
    let b = r.finished("t_2").await;
    assert_eq!(a["status"], "stopped", "{a}");
    assert_eq!(
        a["replaced_by"],
        Value::Null,
        "B was dropped by the stop: {a}"
    );
    assert_eq!(
        (a["stopped_by"].clone(), b["stopped_by"].clone()),
        (json!("user"), json!("user"))
    );
    assert_eq!(
        (
            b["status"].clone(),
            b["error"].clone(),
            b["replaced_by"].clone()
        ),
        (json!("stopped"), json!("始まる前に止めた"), Value::Null)
    );
    assert_eq!(r.planner.call_count(), 1, "B never acted");
    let st = r.agent.status();
    assert_eq!(
        (st["state"].clone(), st["next"].clone()),
        (json!("idle"), Value::Null)
    );
    // 次の指示には、Aは利用者が止めた、Bは利用者が取り消したと、受けた順で渡る。
    let (_, c) = r.send(req("C を頼む")).await;
    assert_eq!(c["disposition"], "started");
    until(|| r.planner.call_count() >= 2).await;
    r.agent.stop();
    r.finished("t_3").await;
    let context = r.context(1);
    let a_at = context
        .find(&format!("\"{A}\" -> stopped by user after 1 cmd"))
        .unwrap_or_else(|| panic!("{context}"));
    let b_at = context
        .find("\"B を頼む\" -> cancelled by user before start")
        .unwrap_or_else(|| panic!("{context}"));
    assert!(a_at < b_at, "{context}");
    let events = r.drain().await;
    assert!(
        !tasks_events(&events)
            .iter()
            .any(|e| e["task"] == "t_2" && e["phase"] == "started"),
        "{events:?}"
    );
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round6_03_the_same_text_right_after_a_stop_is_a_new_request() {
    let r = rig("r6-03", &[A_DONE, A_DONE, A_DONE], Duration::from_secs(5));
    // `POST /v1/stop` のあと(止まりかけの指示とも、1.5秒以内の文とも重ねない)。
    r.send(req(A)).await;
    r.checking(1).await;
    assert!(r.agent.stop());
    let (_, again) = r.send(req(A)).await;
    assert_eq!(again["id"], "t_2", "{again}");
    assert_ne!(again["disposition"], "duplicate");
    r.agent.stop();
    r.finished("t_1").await;
    r.finished("t_2").await;
    // 停止キーのあと。サーバーは、次の指示を受けたときに停止に気づく。
    let checks = r.decider.calls().len();
    let (_, c) = r.send(req("別の指示")).await;
    assert_eq!(c["id"], "t_3");
    r.checking(checks + 1).await;
    assert!(crate::agent::tests_stop_key(&r.agent, "Esc pressed twice"));
    let (_, again) = r.send(req("別の指示")).await;
    assert_eq!(again["id"], "t_4", "{again}");
    assert_ne!(again["disposition"], "duplicate");
    let c = r.finished("t_3").await;
    assert_eq!(c["status"], "stopped");
    // t_3 が止まり切る前に届けば t_4 は順番待ち、後ならすぐ始まる。どちらでも利用者の停止。
    assert_eq!(c["stopped_by"], "user", "{c}");
    r.agent.stop();
    r.finished("t_4").await;
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round6_04_a_new_request_id_is_never_a_double_press() {
    let r = rig("r6-04", &["done \"次\"\n", "done \"次\"\n"], Duration::ZERO);
    let mut first = req("次へ");
    first.request_id = Some("press-1".into());
    r.send(first).await;
    r.finished("t_1").await;
    let mut second = req("次へ");
    second.request_id = Some("press-2".into());
    let (_, v) = r.send(second).await;
    assert_eq!(
        (v["id"].clone(), v["disposition"].clone()),
        (json!("t_2"), json!("started"))
    );
    r.finished("t_2").await;
    assert_eq!(r.planner.call_count(), 2);
    r.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round6_14_waiting_for_a_forgotten_task_answers_at_once() {
    let r = rig("r6-14", &[], Duration::ZERO);
    let v = tokio::time::timeout(Duration::from_secs(1), r.agent.wait_for("t_99"))
        .await
        .expect("answered at once");
    assert_eq!(v["id"], "t_99");
    assert_eq!(v["state"], "finished");
    assert_eq!(v["status"], Value::Null);
    r.close().await;
}
