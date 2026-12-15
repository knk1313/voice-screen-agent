//! Anthropic Messages API provider (streamed SSE).

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use vsa_types::{ChatRequest, ModelError, Provider, TextStream};

use crate::config::{KeySource, ModelConfig};
use crate::http::{
    EventHandler, Step, check_status, finished_cleanly, map_error, sse_events, text_stream,
};
use crate::redact::{scrub, truncate_chars};
use crate::sse::SseEvent;

const VENDOR: &str = "anthropic";
const API_VERSION: &str = "2023-06-01";

/// Talks to `POST {base}/v1/messages` with `stream: true`.
///
/// Holds the *name* of the key variable, never its value.
#[derive(Debug)]
pub(crate) struct AnthropicProvider {
    name: String,
    model: String,
    url: String,
    key_env: String,
    keys: KeySource,
    client: reqwest::Client,
    timeout: Duration,
}

impl AnthropicProvider {
    /// A provider for `model`, using the endpoint and key variable in `cfg`.
    pub(crate) fn new(model: &str, cfg: &ModelConfig) -> Result<Self, ModelError> {
        let base = cfg
            .base_url(VENDOR)
            .ok_or_else(|| ModelError::Unsupported("no base URL for anthropic".into()))?;
        let base = base.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        Ok(Self {
            name: format!("{VENDOR}:{model}"),
            model: model.to_owned(),
            url: format!("{base}/v1/messages"),
            key_env: cfg
                .key_env(VENDOR)
                .unwrap_or_else(|| "ANTHROPIC_API_KEY".into()),
            keys: cfg.key_source(),
            client: cfg.client()?,
            timeout: cfg.timeout(),
        })
    }

    /// The JSON request body: system prompt on top, images before the text.
    pub(crate) fn body(&self, req: &ChatRequest) -> Value {
        let mut content: Vec<Value> = req
            .images
            .iter()
            .map(|frame| {
                json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/jpeg",
                        "data": STANDARD.encode(&frame.jpeg),
                    }
                })
            })
            .collect();
        content.push(json!({"type": "text", "text": req.user}));
        let mut body = json!({
            "model": self.model,
            "max_tokens": req.max_tokens,
            "stream": true,
            "messages": [{"role": "user", "content": content}],
        });
        if !req.system.is_empty() {
            body["system"] = Value::String(req.system.clone());
        }
        body
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn stream(&self, request: ChatRequest) -> Result<TextStream, ModelError> {
        let key = self
            .keys
            .get(&self.key_env)
            .ok_or_else(|| ModelError::MissingKey {
                vendor: VENDOR.into(),
                env: self.key_env.clone(),
            })?;
        let secrets = [key.as_str()];
        let send = self
            .client
            .post(&self.url)
            .header("x-api-key", &key)
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .body(self.body(&request).to_string())
            .send();
        let resp = tokio::time::timeout(self.timeout, send)
            .await
            .map_err(|_| {
                ModelError::Timeout(u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX))
            })?
            .map_err(|e| map_error(&e, self.timeout, &secrets))?;
        let resp = check_status(VENDOR, resp, self.timeout, &secrets).await?;
        Ok(text_stream(
            sse_events(resp, self.timeout),
            AnthropicEvents {
                key,
                truncated: false,
            },
        ))
    }
}

/// Interprets Anthropic stream events.
struct AnthropicEvents {
    /// Kept only to scrub error events; never printed.
    key: String,
    /// `message_delta` reported a stop reason that cut the reply short
    /// (see [`finished_cleanly`]).
    truncated: bool,
}

impl EventHandler for AnthropicEvents {
    fn handle(&mut self, event: &SseEvent) -> Step {
        let value: Value = match serde_json::from_str(&event.data) {
            Ok(v) => v,
            Err(_) => {
                return Step::Fail(ModelError::Protocol(
                    "anthropic sent a malformed stream event".into(),
                ));
            }
        };
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or_default();
        match kind {
            "content_block_delta" => {
                let delta = value.get("delta");
                let is_text =
                    delta.and_then(|d| d.get("type")).and_then(Value::as_str) == Some("text_delta");
                match delta.and_then(|d| d.get("text")).and_then(Value::as_str) {
                    Some(text) if is_text && !text.is_empty() => Step::Text(text.to_owned()),
                    _ => Step::Skip,
                }
            }
            "message_delta" => {
                let reason = value
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str);
                if !finished_cleanly(reason) {
                    self.truncated = true;
                }
                Step::Skip
            }
            "message_stop" if self.truncated => Step::Truncated,
            "message_stop" => Step::Done,
            "error" => {
                let err = value.get("error");
                let field = |k: &str| {
                    err.and_then(|e| e.get(k))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                };
                let message = scrub(field("message"), &[self.key.as_str()]);
                let kind = field("type");
                let kind = if kind.is_empty() { "unknown" } else { kind };
                Step::Fail(ModelError::Protocol(format!(
                    "anthropic stream error ({kind}): {}",
                    truncate_chars(&message, 300)
                )))
            }
            _ => Step::Skip,
        }
    }

    fn end_of_stream(&mut self) -> Option<ModelError> {
        if self.truncated {
            return Some(ModelError::Truncated);
        }
        Some(ModelError::Protocol(
            "anthropic stream ended before message_stop".into(),
        ))
    }
}
