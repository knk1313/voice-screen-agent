//! `GET /v1/events` の進み具合。エージェントの呼び出しを Server-Sent Events に変え、上限つきの
//! broadcast で配る [`Presenter`]。遅い購読者はイベントを失い(遅れる)、エージェントを待たせない。
//! 画面、アプリ、モデルから来た文字はすべて [`escape_hidden`] を通す。

use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use hyper::body::Frame;
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};
use vsa_types::text::escape_hidden;
use vsa_types::{AgentState, Assessment, ExecOutcome, ParsedCommand, Presenter};

/// 購読者ごとに、失い始めるまでためておけるイベントの数。
const CHANNEL_CAPACITY: usize = 256;
/// `detail` の1行の文字数。
const MAX_DETAIL_CHARS: usize = 200;

/// 1件のイベント。名前と JSON のデータ(1行)。
#[derive(Clone, Debug, PartialEq)]
pub struct SseEvent {
    pub name: &'static str,
    pub data: Value,
}

impl SseEvent {
    /// 送る形 `event: <name>\ndata: <json>\n\n`。JSON に生の改行はないので、`data:` は1行で足りる。
    pub fn frame(&self) -> String {
        format!("event: {}\ndata: {}\n\n", self.name, self.data)
    }
}

/// ハートビートのコメント。
pub const PING: &str = ": ping\n\n";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 送る状態の名前。
fn state_name(s: AgentState) -> Option<&'static str> {
    match s {
        AgentState::Thinking => Some("thinking"),
        AgentState::Working => Some("working"),
        AgentState::Paused => Some("paused"),
        AgentState::Done => Some("done"),
        AgentState::Error => Some("error"),
        AgentState::Idle | AgentState::Listening => None,
    }
}

fn cut(text: &str, max: usize) -> String {
    let shown = escape_hidden(text);
    if shown.chars().count() <= max {
        return shown;
    }
    let mut out: String = shown.chars().take(max).collect();
    out.push('…');
    out
}

/// エージェントのプレゼンターで、すべての購読者のイベントの出どころ。
pub struct EventHub {
    tx: broadcast::Sender<Arc<SseEvent>>,
    task: Mutex<Option<String>>,
    detail: Mutex<String>,
    subscribers: Arc<AtomicUsize>,
    max_subscribers: usize,
}

impl EventHub {
    pub fn new(max_subscribers: usize) -> Self {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self {
            tx,
            task: Mutex::new(None),
            detail: Mutex::new(String::new()),
            subscribers: Arc::new(AtomicUsize::new(0)),
            max_subscribers,
        }
    }

    /// 次の呼び出しが属する指示(指示と指示の間は `None`)。
    pub fn set_task(&self, id: Option<&str>) {
        *lock(&self.task) = id.map(str::to_owned);
        lock(&self.detail).clear();
    }

    /// エージェントがいま取り組んでいる指示。
    pub fn task(&self) -> Option<String> {
        lock(&self.task).clone()
    }

    /// エージェントがしていることを表す最新の1行。
    pub fn detail(&self) -> String {
        lock(&self.detail).clone()
    }

    fn set_detail(&self, d: String) {
        *lock(&self.detail) = d;
    }

    /// すべての購読者にイベントを送る(いなければ捨てる)。
    pub fn publish(&self, name: &'static str, data: Value) {
        let _ = self.tx.send(Arc::new(SseEvent { name, data }));
    }

    /// 新しい購読者。[`Self::max_subscribers`] がつながっていれば `None`。
    pub fn subscribe(&self) -> Option<Subscription> {
        let mut n = self.subscribers.load(Ordering::SeqCst);
        loop {
            if n >= self.max_subscribers {
                return None;
            }
            match self
                .subscribers
                .compare_exchange(n, n + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => break,
                Err(now) => n = now,
            }
        }
        Some(Subscription {
            rx: self.tx.subscribe(),
            count: Arc::clone(&self.subscribers),
        })
    }

    pub fn max_subscribers(&self) -> usize {
        self.max_subscribers
    }

    fn task_value(&self) -> Value {
        self.task().map_or(Value::Null, Value::String)
    }
}

/// 1人の購読者の受け口。捨てると席が空く。
pub struct Subscription {
    rx: broadcast::Receiver<Arc<SseEvent>>,
    count: Arc<AtomicUsize>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Subscription {
    /// 次のイベント。遅れて抜けたイベントは飛ばす。ハブがなくなれば `None`。
    pub async fn next(&mut self) -> Option<Arc<SseEvent>> {
        loop {
            match self.rx.recv().await {
                Ok(ev) => return Some(ev),
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

/// `GET /v1/events` の本文。すぐに ping を送り、以後 `heartbeat` ごとにも送る。イベントは来るたびに
/// 送る。`shutdown` が true になるか、ハブがなくなるまで続く。
pub fn sse_stream(
    sub: Subscription,
    heartbeat: Duration,
    shutdown: watch::Receiver<bool>,
) -> impl Stream<Item = Result<Frame<Bytes>, Infallible>> + Send + 'static {
    let mut tick = tokio::time::interval(heartbeat.max(Duration::from_millis(10)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    futures_util::stream::unfold(
        (sub, tick, shutdown),
        |(mut sub, mut tick, mut shutdown)| async move {
            if *shutdown.borrow() {
                return None;
            }
            let text = tokio::select! {
                biased;
                () = crate::until_down(&mut shutdown) => return None,
                ev = sub.next() => ev?.frame(),
                _ = tick.tick() => PING.to_owned(),
            };
            Some((Ok(Frame::data(Bytes::from(text))), (sub, tick, shutdown)))
        },
    )
}

impl Presenter for EventHub {
    fn state(&self, state: AgentState, detail: &str) {
        let Some(name) = state_name(state) else {
            return;
        };
        let detail = cut(detail, MAX_DETAIL_CHARS);
        self.set_detail(if detail.is_empty() {
            name.to_owned()
        } else {
            detail.clone()
        });
        self.publish(
            "state",
            json!({ "task": self.task_value(), "state": name, "detail": detail }),
        );
    }

    fn say(&self, text: &str) {
        self.publish(
            "say",
            json!({ "task": self.task_value(), "text": escape_hidden(text) }),
        );
    }

    fn command(&self, cmd: &ParsedCommand, verdict: &Assessment, outcome: &ExecOutcome) {
        let line = escape_hidden(&cmd.line);
        self.set_detail(cut(&cmd.line, MAX_DETAIL_CHARS));
        self.publish(
            "command",
            json!({
                "task": self.task_value(),
                "line": line,
                "verdict": verdict.verdict.name(),
                "error": outcome.error.as_ref().map(|e| escape_hidden(&e.to_string())),
            }),
        );
    }

    fn acting(&self, cmd: &ParsedCommand) {
        self.set_detail(cut(&cmd.line, MAX_DETAIL_CHARS));
        self.publish(
            "acting",
            json!({ "task": self.task_value(), "line": escape_hidden(&cmd.line) }),
        );
    }

    fn refused(&self, line: &str, reason: &str) {
        self.publish(
            "refused",
            json!({
                "task": self.task_value(),
                "line": escape_hidden(line),
                "reason": escape_hidden(reason),
            }),
        );
    }

    fn pausing(&self, cmd: &ParsedCommand, _reason: &str, seconds: f64) {
        self.publish(
            "pausing",
            json!({
                "task": self.task_value(),
                "line": escape_hidden(&cmd.line),
                "seconds": seconds,
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;
    use vsa_types::{Command, Verdict};

    use super::*;

    fn data(frame: Frame<Bytes>) -> String {
        String::from_utf8(frame.into_data().map(|b| b.to_vec()).unwrap_or_default()).expect("utf8")
    }

    fn parsed(line: &str) -> ParsedCommand {
        ParsedCommand {
            command: Command::Done {
                summary: String::new(),
            },
            line: line.to_owned(),
            source: None,
            index: 0,
        }
    }

    #[tokio::test]
    async fn events_carry_the_task_and_escape_untrusted_text() {
        let hub = EventHub::new(8);
        let mut sub = hub.subscribe().expect("room");
        hub.set_task(Some("t_4"));
        hub.state(AgentState::Thinking, "look\u{1b}ing");
        hub.say("hi\u{202e}");
        hub.refused("x\u{0}", "why\u{7}");
        hub.state(AgentState::Idle, "ignored");
        let ev = sub.next().await.expect("state");
        assert_eq!(ev.name, "state");
        assert_eq!(
            ev.data,
            json!({ "task": "t_4", "state": "thinking", "detail": "look\\u{1b}ing" })
        );
        assert_eq!(hub.detail(), "look\\u{1b}ing");
        let ev = sub.next().await.expect("say");
        assert_eq!(ev.data, json!({ "task": "t_4", "text": "hi\\u{202e}" }));
        let ev = sub.next().await.expect("refused");
        assert_eq!(ev.data["line"], "x\\u{0}");
        assert_eq!(ev.data["reason"], "why\\u{7}");
        assert!(
            tokio::time::timeout(Duration::from_millis(20), sub.next())
                .await
                .is_err(),
            "idle is not sent"
        );
    }

    #[tokio::test]
    async fn commands_and_pauses_have_the_documented_fields() {
        let hub = EventHub::new(8);
        let mut sub = hub.subscribe().expect("room");
        let cmd = parsed("click #12");
        let verdict = Assessment {
            verdict: Verdict::Allow,
            ..Assessment::allow()
        };
        hub.acting(&parsed("type \"a\u{1b}\""));
        hub.command(&cmd, &verdict, &ExecOutcome::noop(None));
        hub.pausing(&parsed("press cmd+delete"), "rule", 3.0);
        let ev = sub.next().await.expect("acting");
        assert_eq!(ev.name, "acting");
        assert_eq!(
            ev.data,
            json!({ "task": null, "line": "type \"a\\u{1b}\"" })
        );
        let ev = sub.next().await.expect("command");
        assert_eq!(
            ev.data,
            json!({ "task": null, "line": "click #12", "verdict": "allow", "error": null })
        );
        assert_eq!(hub.detail(), "click #12");
        let ev = sub.next().await.expect("pausing");
        assert_eq!(
            ev.data,
            json!({ "task": null, "line": "press cmd+delete", "seconds": 3.0 })
        );
    }

    #[test]
    fn frames_are_one_event_one_data_line() {
        let ev = SseEvent {
            name: "say",
            data: json!({ "text": "two\nlines" }),
        };
        assert_eq!(
            ev.frame(),
            "event: say\ndata: {\"text\":\"two\\nlines\"}\n\n"
        );
    }

    #[test]
    fn subscribers_are_capped_and_free_their_place() {
        let hub = EventHub::new(2);
        let a = hub.subscribe().expect("1");
        let _b = hub.subscribe().expect("2");
        assert!(hub.subscribe().is_none());
        drop(a);
        assert!(hub.subscribe().is_some());
    }

    #[tokio::test]
    async fn a_slow_subscriber_loses_old_events_and_never_blocks() {
        let hub = EventHub::new(8);
        let mut sub = hub.subscribe().expect("room");
        for i in 0..(CHANNEL_CAPACITY + 50) {
            hub.publish("say", json!({ "n": i }));
        }
        let first = sub.next().await.expect("event");
        assert!(
            first.data["n"].as_u64().unwrap_or(0) >= 50,
            "{:?}",
            first.data
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_stream_pings_at_once_and_every_interval_and_ends_on_shutdown() {
        let hub = EventHub::new(8);
        let (down_tx, down_rx) = watch::channel(false);
        let sub = hub.subscribe().expect("room");
        let mut s = Box::pin(sse_stream(sub, Duration::from_secs(15), down_rx));
        let first = s.next().await.expect("ping").expect("frame");
        assert_eq!(data(first), PING);
        hub.publish("say", json!({ "text": "x" }));
        let ev = s.next().await.expect("event").expect("frame");
        assert!(data(ev).starts_with("event: say\n"));
        let start = tokio::time::Instant::now();
        let ping = s.next().await.expect("ping").expect("frame");
        assert_eq!(data(ping), PING);
        assert_eq!(start.elapsed(), Duration::from_secs(15));
        let _ = down_tx.send(true);
        assert!(s.next().await.is_none());
    }
}
