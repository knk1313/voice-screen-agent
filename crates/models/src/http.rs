//! HTTP plumbing shared by the providers and STT backends: one client per
//! provider, status mapping with scrubbed messages, and the SSE-to-text
//! stream adapter.

use std::collections::VecDeque;
use std::error::Error as _;
use std::pin::Pin;
use std::time::Duration;

use futures_core::Stream;
use futures_util::StreamExt;
use futures_util::stream;
use vsa_types::{ModelError, TextStream};

use crate::redact::{error_text, scrub};
use crate::sse::{SseDecoder, SseEvent};

/// Whether a reply's stop reason means the model finished on its own:
/// `end_turn`, `stop_sequence` (Anthropic), `stop` (Chat Completions) or no
/// reason at all. Every other reason (`max_tokens`, `length`,
/// `content_filter`, `refusal`, `pause_turn`, a context-window limit, ...)
/// cut the reply short, so its unterminated tail must not run.
pub(crate) fn finished_cleanly(reason: Option<&str>) -> bool {
    matches!(reason, None | Some("end_turn" | "stop_sequence" | "stop"))
}

/// Longest error description that goes into a [`ModelError`].
const ERROR_LIMIT: usize = 300;

/// Most bytes read from the body of an error response.
pub(crate) const MAX_ERROR_BODY: usize = 64 * 1024;

/// Most bytes read from a transcription response.
pub(crate) const MAX_JSON_BODY: usize = 1024 * 1024;

/// Most text one streamed reply may add up to. Planner replies are a few
/// hundred tokens; a server that never stops must not fill memory.
pub(crate) const MAX_REPLY_BYTES: usize = 512 * 1024;

/// Build the client that a [`ModelConfig`](crate::ModelConfig) shares. Reuses
/// connections; the request timeout is applied per phase by the callers, not
/// as a total, because a streamed reply may legitimately run long.
///
/// Redirects are never followed: reqwest would forward the custom
/// `x-api-key` header to the new host.
pub(crate) fn build_client(timeout: Duration) -> Result<reqwest::Client, ModelError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout.min(Duration::from_secs(15)))
        .user_agent(concat!("vsa-models/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| ModelError::Transport(describe(&e, &[])))
}

/// A one-line description of a transport error, without the URL, scrubbed.
pub(crate) fn describe(err: &reqwest::Error, secrets: &[&str]) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    // `to_string` of a reqwest error carries the URL in parentheses.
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

/// Map a reqwest error to a [`ModelError`].
pub(crate) fn map_error(err: &reqwest::Error, timeout: Duration, secrets: &[&str]) -> ModelError {
    if err.is_timeout() {
        return ModelError::Timeout(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX));
    }
    ModelError::Transport(describe(err, secrets))
}

/// Pass a successful response through; turn an error status into
/// [`ModelError::Http`] with a short message that has the key scrubbed.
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

/// Read a response body, keeping at most `cap` bytes (the rest is dropped
/// unread; an error body is only a hint). `Err(())` when the read timed out
/// or failed before the end; for an error body that just means "no text".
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

/// Decode a response body into SSE events as the bytes arrive. A pause longer
/// than `idle` between chunks is a [`ModelError::Timeout`].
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

/// What a vendor handler decides for one event.
pub(crate) enum Step {
    /// Nothing to yield.
    Skip,
    /// A text delta.
    Text(String),
    /// The reply is complete.
    Done,
    /// The reply stopped at the token limit: end with
    /// [`ModelError::Truncated`].
    Truncated,
    /// The reply failed.
    Fail(ModelError),
}

/// Vendor-specific interpretation of SSE events.
pub(crate) trait EventHandler: Send + 'static {
    fn handle(&mut self, event: &SseEvent) -> Step;
    /// Called when the connection ends without a [`Step::Done`]; `Some` makes
    /// that an error ([`ModelError::Truncated`] when the reply was cut off).
    fn end_of_stream(&mut self) -> Option<ModelError>;
}

struct TextState<H> {
    events: EventStream,
    handler: H,
    done: bool,
    total: usize,
}

/// Turn SSE events into the text stream the planner reads.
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
                    Step::Done => return None,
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
