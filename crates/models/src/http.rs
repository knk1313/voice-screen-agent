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

/// Longest error description that goes into a [`ModelError`].
const ERROR_LIMIT: usize = 300;

/// Build the shared client for one provider. Reuses connections; the request
/// timeout is applied per phase by the callers, not as a total, because a
/// streamed reply may legitimately run long.
pub(crate) fn build_client(timeout: Duration) -> Result<reqwest::Client, ModelError> {
    reqwest::Client::builder()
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
    let body = match tokio::time::timeout(timeout, resp.bytes()).await {
        Ok(Ok(bytes)) => bytes,
        _ => bytes::Bytes::new(),
    };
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
                Ok(Some(Ok(chunk))) => st.queue.extend(st.decoder.push(&chunk)),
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
    /// The reply failed.
    Fail(ModelError),
}

/// Vendor-specific interpretation of SSE events.
pub(crate) trait EventHandler: Send + 'static {
    fn handle(&mut self, event: &SseEvent) -> Step;
    /// Called when the connection ends without a [`Step::Done`]; `Some` makes
    /// that an error.
    fn end_of_stream(&mut self) -> Option<ModelError>;
}

struct TextState<H> {
    events: EventStream,
    handler: H,
    done: bool,
}

/// Turn SSE events into the text stream the planner reads.
pub(crate) fn text_stream<H: EventHandler>(events: EventStream, handler: H) -> TextStream {
    let state = TextState {
        events,
        handler,
        done: false,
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
                    Step::Text(t) => return Some((Ok(t), st)),
                    Step::Done => return None,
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
