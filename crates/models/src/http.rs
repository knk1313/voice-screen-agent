//! provider と STT バックエンドが共有する HTTP まわりの部品: provider ごとに1つの
//! クライアント、スクラブしたメッセージによるステータスの変換、SSE からテキスト
//! ストリームへのアダプタ。

use std::collections::VecDeque;
use std::error::Error as _;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_core::Stream;
use futures_util::StreamExt;
use futures_util::stream;
use vsa_types::{ModelError, TextStream, UsageSlot};

use crate::redact::{error_text, scrub};
use crate::sse::{SseDecoder, SseEvent};

/// 返信の停止理由が、モデルが自分で終えたことを意味するかどうか。
/// `end_turn`、`stop_sequence`(Anthropic)、`stop`(Chat Completions)、または理由
/// なしがそれに当たる。それ以外の理由(`max_tokens`、`length`、`content_filter`、
/// `refusal`、`pause_turn`、コンテキストウィンドウの上限など)は返信を途中で打ち切った
/// ことを表すので、終端のない末尾を実行してはならない。
pub(crate) fn finished_cleanly(reason: Option<&str>) -> bool {
    matches!(reason, None | Some("end_turn" | "stop_sequence" | "stop"))
}

/// [`ModelError`] に入れるエラー説明の最大長。
const ERROR_LIMIT: usize = 300;

/// エラーレスポンスのボディから読む最大バイト数。
pub(crate) const MAX_ERROR_BODY: usize = 64 * 1024;

/// 文字起こしのレスポンスから読む最大バイト数。
pub(crate) const MAX_JSON_BODY: usize = 1024 * 1024;

/// ストリームされる1つの返信が足し合わせてよい最大のテキスト量。planner の返信は
/// 数百トークンで、終わらないサーバーがメモリを埋め尽くしてはならない。
pub(crate) const MAX_REPLY_BYTES: usize = 512 * 1024;

/// [`ModelConfig`](crate::ModelConfig) が共有するクライアントを作る。接続を再利用する。
/// リクエストのタイムアウトは、全体の制限ではなく、呼び出し側がフェーズごとに適用する。
/// ストリームされる返信は、正当に長く続くことがあるためである。
///
/// リダイレクトは決して辿らない。辿ると reqwest が、独自の `x-api-key` ヘッダを
/// 新しいホストに転送してしまう。
pub(crate) fn build_client(timeout: Duration) -> Result<reqwest::Client, ModelError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout.min(Duration::from_secs(15)))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(4)
        .user_agent(concat!("vsa-models/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| ModelError::Transport(describe(&e, &[])))
}

/// 直近に接続を使った時刻。ウォームアップを省いてよいかの判断に使う。
#[derive(Debug)]
pub(crate) struct WarmState {
    window: Duration,
    last: Mutex<Option<Instant>>,
    in_flight: Arc<AtomicBool>,
}

/// 最初のリクエストが、進行中のウォームアップを待つ上限。
pub(crate) const WARM_WAIT: Duration = Duration::from_millis(300);

/// ウォームアップの実行中を示す。落とすと(取り消されても)実行中でなくなる。
pub(crate) struct WarmGuard(Arc<AtomicBool>);

impl Drop for WarmGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// この時間内に使った接続は、まだ開いているとみなして、ウォームアップしない。
pub(crate) const WARM_WINDOW: Duration = Duration::from_secs(60);

/// ウォームアップのリクエストを待つ上限。本番のリクエストは待たせない。
const WARM_LIMIT: Duration = Duration::from_secs(5);

impl WarmState {
    pub(crate) fn new(window: Duration) -> Self {
        Self {
            window,
            last: Mutex::new(None),
            in_flight: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn begin(&self) -> WarmGuard {
        self.in_flight.store(true, Ordering::SeqCst);
        WarmGuard(Arc::clone(&self.in_flight))
    }

    /// 進行中のウォームアップが終わるまで、最大 [`WARM_WAIT`] 待つ。なければ待たない。
    pub(crate) async fn settle(&self) {
        let deadline = Instant::now() + WARM_WAIT;
        while self.in_flight.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// 接続を使った、または開いた。
    pub(crate) fn touch(&self) {
        if let Ok(mut last) = self.last.lock() {
            *last = Some(Instant::now());
        }
    }

    pub(crate) fn is_recent(&self) -> bool {
        self.last
            .lock()
            .ok()
            .and_then(|last| *last)
            .is_some_and(|t| t.elapsed() < self.window)
    }
}

impl Default for WarmState {
    fn default() -> Self {
        Self::new(WARM_WINDOW)
    }
}

/// `url` に、キーも本文もない `HEAD` を送って、接続(DNS、TCP、TLS)を先に開く。
/// トークンは使わない。応答のステータスは見ない(接続が開けばよい)。直近に使った
/// 接続があるとき、または失敗したときは `None`。送ったときは、かかったミリ秒。
pub(crate) async fn warm_up(
    client: &reqwest::Client,
    url: &str,
    state: &WarmState,
    timeout: Duration,
) -> Option<f64> {
    if state.is_recent() {
        return None;
    }
    let _guard = state.begin();
    let started = Instant::now();
    let sent = tokio::time::timeout(timeout.min(WARM_LIMIT), client.head(url).send()).await;
    let resp = sent.ok()?.ok()?;
    drop(resp);
    state.touch();
    Some(started.elapsed().as_secs_f64() * 1000.0)
}

/// 使用量の数値。数でない値(文字列、負数、null)は報告なしとして扱う。
pub(crate) fn count(value: Option<&serde_json::Value>) -> Option<u64> {
    value.and_then(serde_json::Value::as_u64)
}

/// リクエストを送ってから応答のヘッダが届くまでの時間を、使用量に書く。
pub(crate) fn record_headers_ms(usage: Option<&UsageSlot>, sent: Instant) {
    if let Some(slot) = usage {
        let ms = sent.elapsed().as_secs_f64() * 1000.0;
        slot.update(|u| u.headers_ms = Some(ms));
    }
}

/// トランスポートエラーを1行で説明する。URL は含めず、スクラブ済み。
pub(crate) fn describe(err: &reqwest::Error, secrets: &[&str]) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    // reqwest のエラーの `to_string` は、括弧の中に URL を含む。
    scrub(&strip_url(&text), secrets)
}

fn strip_url(text: &str) -> String {
    match (text.find(" for url ("), text.find(')')) {
        (Some(start), Some(end)) if end > start => {
            let mut out = text.get(..start).unwrap_or_default().to_owned();
            out.push_str(text.get(end + 1..).unwrap_or_default());
            out
        }
        _ => text.to_owned(),
    }
}

/// reqwest のエラーを [`ModelError`] に変換する。
pub(crate) fn map_error(err: &reqwest::Error, timeout: Duration, secrets: &[&str]) -> ModelError {
    if err.is_timeout() {
        return ModelError::Timeout(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX));
    }
    ModelError::Transport(describe(err, secrets))
}

/// 成功したレスポンスはそのまま通す。エラーのステータスは、キーをスクラブした
/// 短いメッセージを付けて [`ModelError::Http`] にする。
pub(crate) async fn check_status(
    vendor: &str,
    resp: reqwest::Response,
    timeout: Duration,
    secrets: &[&str],
) -> Result<reqwest::Response, ModelError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    if status.is_redirection() {
        return Err(ModelError::Http {
            vendor: vendor.to_owned(),
            status: status.as_u16(),
            message: "the server answered with a redirect, which is not followed so that the \
                      API key stays with the configured host; check the base URL"
                .to_owned(),
        });
    }
    let body = read_capped(resp, MAX_ERROR_BODY, timeout)
        .await
        .unwrap_or_default();
    let mut message = error_text(&body, secrets, ERROR_LIMIT);
    if message.is_empty() {
        message = status.canonical_reason().unwrap_or("error").to_owned();
    }
    Err(ModelError::Http {
        vendor: vendor.to_owned(),
        status: status.as_u16(),
        message,
    })
}

/// レスポンスのボディを、最大 `cap` バイトだけ読む(残りは読まずに捨てる。エラーの
/// ボディはヒントにすぎない)。終端の前に読み取りがタイムアウトまたは失敗したときは
/// `Err(())`。エラーのボディでは、「テキストなし」の意味にしかならない。
pub(crate) async fn read_capped(
    mut resp: reqwest::Response,
    cap: usize,
    timeout: Duration,
) -> Result<Vec<u8>, ()> {
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(timeout, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let room = cap.saturating_sub(out.len());
                out.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
                if out.len() >= cap {
                    return Ok(out);
                }
            }
            Ok(Ok(None)) => return Ok(out),
            _ => return Err(()),
        }
    }
}

type EventStream = Pin<Box<dyn Stream<Item = Result<SseEvent, ModelError>> + Send>>;

struct EventState {
    bytes: Pin<Box<dyn Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>>,
    decoder: SseDecoder,
    queue: VecDeque<SseEvent>,
    finished: bool,
    idle: Duration,
}

/// レスポンスのボディを、バイトが届くたびに SSE イベントにデコードする。チャンクの
/// 間隔が `idle` より長く空いたら [`ModelError::Timeout`] になる。
pub(crate) fn sse_events(resp: reqwest::Response, idle: Duration) -> EventStream {
    let state = EventState {
        bytes: Box::pin(resp.bytes_stream()),
        decoder: SseDecoder::new(),
        queue: VecDeque::new(),
        finished: false,
        idle,
    };
    Box::pin(stream::unfold(state, |mut st| async move {
        loop {
            if let Some(ev) = st.queue.pop_front() {
                return Some((Ok(ev), st));
            }
            if st.finished {
                return None;
            }
            match tokio::time::timeout(st.idle, st.bytes.next()).await {
                Err(_) => {
                    st.finished = true;
                    let ms = u64::try_from(st.idle.as_millis()).unwrap_or(u64::MAX);
                    return Some((Err(ModelError::Timeout(ms)), st));
                }
                Ok(None) => {
                    st.finished = true;
                    st.queue.extend(st.decoder.finish());
                }
                Ok(Some(Ok(chunk))) => match st.decoder.push(&chunk) {
                    Ok(events) => st.queue.extend(events),
                    Err(e) => {
                        st.finished = true;
                        return Some((Err(e), st));
                    }
                },
                Ok(Some(Err(e))) => {
                    st.finished = true;
                    let err = map_error(&e, st.idle, &[]);
                    return Some((Err(err), st));
                }
            }
        }
    }))
}

/// ベンダー固有のハンドラが、1つのイベントについて下す判断。
pub(crate) enum Step {
    /// 返すものはない。
    Skip,
    /// テキストの差分。
    Text(String),
    /// 返信が完了した。
    Done,
    /// 返信がトークンの上限で止まった。[`ModelError::Truncated`] で終える。
    Truncated,
    /// 返信が失敗した。
    Fail(ModelError),
}

/// ベンダー固有の SSE イベントの解釈。
pub(crate) trait EventHandler: Send + 'static {
    fn handle(&mut self, event: &SseEvent) -> Step;
    /// [`Step::Done`] がないまま接続が終わったときに呼ばれる。`Some` を返すとエラーに
    /// なる(返信が打ち切られた場合は [`ModelError::Truncated`])。
    fn end_of_stream(&mut self) -> Option<ModelError>;
}

/// 返信が完結したあとの、本文の残り(終端のチャンクなど)を、裏で最後まで読む。
/// 読み切らずに drop すると、HTTP/1.1 の接続が閉じられ、次のターンが接続と TLS を
/// 張り直すことになる。待たせないために、読むのは別のタスクで、時間も短く区切る。
fn release_connection(rest: EventStream) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        let mut rest = rest;
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while rest.next().await.is_some() {}
        })
        .await;
    });
}

struct TextState<H> {
    events: EventStream,
    handler: H,
    done: bool,
    total: usize,
}

/// SSE イベントを、planner が読むテキストストリームに変換する。
pub(crate) fn text_stream<H: EventHandler>(events: EventStream, handler: H) -> TextStream {
    let state = TextState {
        events,
        handler,
        done: false,
        total: 0,
    };
    Box::pin(stream::unfold(state, |mut st| async move {
        loop {
            if st.done {
                return None;
            }
            match st.events.next().await {
                None => {
                    st.done = true;
                    let end = st.handler.end_of_stream();
                    return end.map(|e| (Err(e), st));
                }
                Some(Err(e)) => {
                    st.done = true;
                    return Some((Err(e), st));
                }
                Some(Ok(ev)) => match st.handler.handle(&ev) {
                    Step::Skip => {}
                    Step::Text(t) => {
                        st.total = st.total.saturating_add(t.len());
                        if st.total > MAX_REPLY_BYTES {
                            st.done = true;
                            let err = ModelError::Protocol(format!(
                                "reply longer than {} KiB",
                                MAX_REPLY_BYTES / 1024
                            ));
                            return Some((Err(err), st));
                        }
                        return Some((Ok(t), st));
                    }
                    Step::Done => {
                        release_connection(std::mem::replace(
                            &mut st.events,
                            Box::pin(stream::empty()),
                        ));
                        return None;
                    }
                    Step::Truncated => {
                        st.done = true;
                        return Some((Err(ModelError::Truncated), st));
                    }
                    Step::Fail(e) => {
                        st.done = true;
                        return Some((Err(e), st));
                    }
                },
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_is_removed_from_transport_text() {
        let t = strip_url("error sending request for url (http://h/x?key=abc): connection refused");
        assert_eq!(t, "error sending request: connection refused");
    }
}
