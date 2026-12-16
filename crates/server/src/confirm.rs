//! アプリに確認を求める confirmer。取り消せない操作の前に `confirm` のイベントを出し、
//! アプリが `POST /v1/confirm` で答えるまで待つ。
//!
//! Freefallの対応箇所：`server/dispatch.py` の `WireGate.ask`(`confirm.request`)。
//! 決まりは同じである。承認は明示の「実行する」だけで、時間切れ、停止、切断はどれも
//! 「いいえ」。1回の承認は、その1行にしか効かない。確認の間の利用者の入力は答えであって、
//! 割り込みではない([`InputArbiter::open_prompt`])。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use vsa_safety::InputArbiter;
use vsa_types::text::escape_hidden;
use vsa_types::{Assessment, Confirmer, ParsedCommand};

use crate::events::EventHub;

/// 答えを待つ時間。過ぎたら「いいえ」。
pub const CONFIRM_WAIT: Duration = Duration::from_secs(30);

/// 答えを待っている確認。HTTP の層が答えを届け、`/v1/status` が示す。
#[derive(Default)]
pub struct Pending {
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, Waiting>>,
}

struct Waiting {
    tx: oneshot::Sender<bool>,
    line: String,
    reason: String,
    deadline: Instant,
}

impl Pending {
    fn open(&self, line: String, reason: String, wait: Duration) -> (u64, oneshot::Receiver<bool>) {
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        let deadline = Instant::now() + wait;
        self.lock().insert(
            id,
            Waiting {
                tx,
                line,
                reason,
                deadline,
            },
        );
        (id, rx)
    }

    fn close(&self, id: u64) {
        self.lock().remove(&id);
    }

    /// 確認 `id` に答える。待っている確認がなければ false。
    pub fn answer(&self, id: u64, approved: bool) -> bool {
        match self.lock().remove(&id) {
            Some(w) => w.tx.send(approved).is_ok(),
            None => false,
        }
    }

    /// 待っている確認(`confirm` のイベントと同じ形、`seconds` は残り)。つなぎ直した
    /// アプリが、見落とした確認を出せるようにする。
    pub fn current(&self) -> Option<Value> {
        let waiting = self.lock();
        let (id, w) = waiting.iter().max_by_key(|(id, _)| **id)?;
        let left = w.deadline.saturating_duration_since(Instant::now());
        Some(json!({
            "id": id,
            "line": w.line,
            "reason": w.reason,
            "seconds": left.as_secs_f64(),
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Waiting>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 開いている確認。答えを待つ途中で捨てられても(実行の停止や割り込み)、待ちを消し、
/// アプリが窓を閉じられるように `confirmed` を出す。
struct Open<'a> {
    pending: &'a Pending,
    hub: &'a EventHub,
    id: u64,
    finished: bool,
}

impl Open<'_> {
    fn finish(mut self, approved: bool, why: &str) {
        self.finished = true;
        self.end(approved, why);
    }

    fn end(&self, approved: bool, why: &str) {
        self.pending.close(self.id);
        self.hub.publish(
            "confirmed",
            json!({ "task": self.hub.task(), "id": self.id, "approved": approved, "why": why }),
        );
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.end(false, "stopped");
        }
    }
}

/// アプリに尋ねる confirmer。
pub struct AppConfirmer {
    hub: Arc<EventHub>,
    arbiter: Arc<InputArbiter>,
    pending: Arc<Pending>,
    wait: Duration,
}

impl AppConfirmer {
    pub fn new(hub: Arc<EventHub>, arbiter: Arc<InputArbiter>, pending: Arc<Pending>) -> Self {
        Self {
            hub,
            arbiter,
            pending,
            wait: CONFIRM_WAIT,
        }
    }

    #[cfg(test)]
    fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }
}

#[async_trait]
impl Confirmer for AppConfirmer {
    async fn confirm(&self, cmd: &ParsedCommand, assessment: &Assessment) -> bool {
        let stop = self.arbiter.stop_flag();
        if stop.is_stopped() {
            return false;
        }
        let line = escape_hidden(&cmd.line);
        let reason = escape_hidden(&assessment.reason);
        let (id, rx) = self.pending.open(line.clone(), reason.clone(), self.wait);
        let open = Open {
            pending: &self.pending,
            hub: &self.hub,
            id,
            finished: false,
        };
        let guard = self.arbiter.open_prompt();
        self.hub.publish(
            "confirm",
            json!({
                "task": self.hub.task(),
                "id": id,
                "line": line,
                "reason": reason,
                "seconds": self.wait.as_secs_f64(),
            }),
        );
        let answer = tokio::select! {
            biased;
            () = stop.stopped() => None,
            r = tokio::time::timeout(self.wait, rx) => r.ok().and_then(Result::ok),
        };
        // 確認の間にエージェントがキーを送っていたら、答えは当てにならない。
        let approved = answer == Some(true) && !guard.agent_typed();
        drop(guard);
        let why = match answer {
            Some(true) if approved => "approved",
            Some(true) => "agent typed during the question",
            Some(false) => "declined",
            None if stop.is_stopped() => "stopped",
            None => "no answer",
        };
        open.finish(approved, why);
        approved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_safety::Takeover;
    use vsa_types::{Command, InterruptFlag, StopFlag};

    fn cmd() -> ParsedCommand {
        ParsedCommand {
            command: Command::Type { text: "x".into() },
            line: "click 10 20".into(),
            source: None,
            index: 0,
        }
    }

    fn confirmer(stop: &StopFlag, wait: Duration) -> (Arc<Pending>, AppConfirmer) {
        let arbiter = Arc::new(InputArbiter::new(
            stop.clone(),
            InterruptFlag::new(),
            Takeover::Ignore,
        ));
        let pending = Arc::new(Pending::default());
        let c = AppConfirmer::new(Arc::new(EventHub::new(4)), arbiter, Arc::clone(&pending))
            .with_wait(wait);
        (pending, c)
    }

    #[tokio::test]
    async fn only_an_explicit_yes_approves() {
        let stop = StopFlag::new();
        for (answer, want) in [(true, true), (false, false)] {
            let (pending, c) = confirmer(&stop, Duration::from_secs(5));
            let p = Arc::clone(&pending);
            let answering = tokio::spawn(async move {
                // 最初の確認の id は 1。
                while !p.answer(1, answer) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            assert_eq!(c.confirm(&cmd(), &Assessment::confirm("x")).await, want);
            answering.await.unwrap();
        }
    }

    #[tokio::test]
    async fn no_answer_is_no() {
        let stop = StopFlag::new();
        let (pending, c) = confirmer(&stop, Duration::from_millis(30));
        assert!(!c.confirm(&cmd(), &Assessment::confirm("x")).await);
        // 時間切れのあとの答えは届かない。
        assert!(!pending.answer(1, true));
    }

    #[tokio::test]
    async fn a_stop_is_no() {
        let stop = StopFlag::new();
        let (_, c) = confirmer(&stop, Duration::from_secs(5));
        let s = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            s.trigger("test");
        });
        assert!(!c.confirm(&cmd(), &Assessment::confirm("x")).await);
    }

    #[tokio::test]
    async fn a_question_dropped_midway_is_closed_and_shown_as_stopped() {
        let stop = StopFlag::new();
        let (pending, c) = confirmer(&stop, Duration::from_secs(5));
        let mut events = c.hub.subscribe().expect("subscriber");
        {
            let (line, assessment) = (cmd(), Assessment::confirm("x"));
            let asking = c.confirm(&line, &assessment);
            // 確認が出るまで進めてから、答えを待つ途中で捨てる(割り込み)。
            let _ = tokio::time::timeout(Duration::from_millis(20), asking).await;
        }
        assert!(pending.current().is_none(), "the question was cleared");
        assert!(!pending.answer(1, true));
        let mut names = Vec::new();
        while let Ok(Some(e)) = tokio::time::timeout(Duration::from_millis(10), events.next()).await
        {
            names.push(e.name);
        }
        assert_eq!(names, ["confirm", "confirmed"]);
    }

    #[tokio::test]
    async fn the_waiting_question_is_shown_in_the_status() {
        let pending = Pending::default();
        let (id, _rx) = pending.open(
            "click 1 2".into(),
            "risk 1.00".into(),
            Duration::from_secs(30),
        );
        let v = pending.current().expect("waiting");
        assert_eq!(v["id"], id);
        assert_eq!(v["line"], "click 1 2");
        assert!(v["seconds"].as_f64().is_some_and(|s| s > 29.0));
        pending.close(id);
        assert!(pending.current().is_none());
    }
}
