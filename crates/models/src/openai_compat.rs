//! OpenAI-style Chat Completions provider (streamed SSE).
//!
//! One implementation serves OpenAI, OpenRouter, Ollama, LM Studio and any
//! compatible server. They differ only in base URL, key variable and whether
//! a key is required.

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use vsa_types::{ChatRequest, CoordinateSpace, ModelError, Provider, TextStream};

use crate::config::{KeySource, ModelConfig};
use crate::http::{
    EventHandler, Step, check_status, finished_cleanly, map_error, sse_events, text_stream,
};
use crate::redact::{scrub, truncate_chars};
use crate::sse::SseEvent;

/// How a vendor differs from plain Chat Completions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavor {
    /// api.openai.com: newer models want `max_completion_tokens` and only
    /// accept the default temperature.
    OpenAi,
    /// openrouter.ai: reasoning off for latency, usage accounting on.
    OpenRouter,
    /// Local or self-hosted servers.
    Plain,
}

/// Talks to `POST {base}/chat/completions` with `stream: true`.
#[derive(Debug)]
pub(crate) struct OpenAiCompatProvider {
    name: String,
    vendor: String,
    model: String,
    url: String,
    key_env: Option<String>,
    key_required: bool,
    flavor: Flavor,
    keys: KeySource,
    client: reqwest::Client,
    timeout: Duration,
}

impl OpenAiCompatProvider {
    /// A provider for `vendor` (`openai`, `openrouter`, `ollama`, `lmstudio`
    /// or `openai-compatible`) serving `model`.
    pub(crate) fn new(vendor: &str, model: &str, cfg: &ModelConfig) -> Result<Self, ModelError> {
        let (flavor, key_required) = match vendor {
            "openai" => (Flavor::OpenAi, true),
            "openrouter" => (Flavor::OpenRouter, true),
            "ollama" | "lmstudio" | "openai-compatible" => (Flavor::Plain, false),
            other => {
                return Err(ModelError::Unsupported(format!(
                    "unknown chat vendor '{other}'"
                )));
            }
        };
        let base = cfg.base_url(vendor).ok_or_else(|| {
            ModelError::Unsupported(format!(
                "{vendor} needs a base URL: use ModelConfig::with_base_url(\"{vendor}\", \"http://host:port/v1\")"
            ))
        })?;
        Ok(Self {
            name: format!("{vendor}:{model}"),
            vendor: vendor.to_owned(),
            model: model.to_owned(),
            url: format!("{}/chat/completions", base.trim_end_matches('/')),
            key_env: cfg.key_env(vendor),
            key_required,
            flavor,
            keys: cfg.key_source(),
            client: cfg.client()?,
            timeout: cfg.timeout(),
        })
    }

    /// The JSON request body.
    pub(crate) fn body(&self, req: &ChatRequest) -> Value {
        let user: Value = if req.images.is_empty() {
            Value::String(req.user.clone())
        } else {
            let mut parts: Vec<Value> = req
                .images
                .iter()
                .map(|frame| {
                    json!({
                        "type": "image_url",
                        "image_url": {"url": format!("data:image/jpeg;base64,{}", STANDARD.encode(&frame.jpeg))},
                    })
                })
                .collect();
            parts.push(json!({"type": "text", "text": req.user}));
            Value::Array(parts)
        };
        let mut messages = Vec::new();
        if !req.system.is_empty() {
            messages.push(json!({"role": "system", "content": req.system}));
        }
        messages.push(json!({"role": "user", "content": user}));
        let mut body = json!({"model": self.model, "messages": messages, "stream": true});
        match self.flavor {
            Flavor::OpenAi => body["max_completion_tokens"] = json!(req.max_tokens),
            Flavor::OpenRouter => {
                body["max_tokens"] = json!(req.max_tokens);
                body["temperature"] = json!(0.2);
                body["reasoning"] = json!({"enabled": false});
            }
            Flavor::Plain => {
                body["max_tokens"] = json!(req.max_tokens);
                body["temperature"] = json!(0.2);
            }
        }
        body
    }
}

#[async_trait]
impl Provider for OpenAiCompatProvider {
    fn name(&self) -> &str {
        &self.name
    }

    /// The model family's default. The caller may override it (the brain's
    /// `BrainConfig.coordinate_space`), for example for a gateway whose
    /// model name does not say which family it serves.
    fn coordinate_space(&self) -> CoordinateSpace {
        // One endpoint serves many vendors' models; Gemini models point on a
        // 0-1000 grid, the rest in pixels.
        if self.model.to_ascii_lowercase().contains("gemini") {
            CoordinateSpace::Norm1000
        } else {
            CoordinateSpace::Pixels
        }
    }

    async fn stream(&self, request: ChatRequest) -> Result<TextStream, ModelError> {
        let key = self.key_env.as_deref().and_then(|env| self.keys.get(env));
        if key.is_none() && self.key_required {
            return Err(ModelError::MissingKey {
                vendor: self.vendor.clone(),
                env: self.key_env.clone().unwrap_or_default(),
            });
        }
        let secrets: Vec<&str> = key.as_deref().into_iter().collect();
        let mut req = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .body(self.body(&request).to_string());
        if let Some(key) = &key {
            req = req.bearer_auth(key);
        }
        if self.flavor == Flavor::OpenRouter {
            req = req.header("x-title", "voice-screen-agent");
        }
        let resp = tokio::time::timeout(self.timeout, req.send())
            .await
            .map_err(|_| {
                ModelError::Timeout(u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX))
            })?
            .map_err(|e| map_error(&e, self.timeout, &secrets))?;
        let resp = check_status(&self.vendor, resp, self.timeout, &secrets).await?;
        let handler = ChatEvents {
            vendor: self.vendor.clone(),
            key: key.unwrap_or_default(),
            finished: false,
            truncated: false,
        };
        Ok(text_stream(sse_events(resp, self.timeout), handler))
    }
}

/// Interprets Chat Completions stream chunks.
struct ChatEvents {
    vendor: String,
    /// Kept only to scrub error payloads; never printed.
    key: String,
    /// A `finish_reason` was seen: the model completed even if the server
    /// never sends `[DONE]`.
    finished: bool,
    /// `finish_reason` was `length`: the reply stopped at the token limit.
    truncated: bool,
}

impl EventHandler for ChatEvents {
    fn handle(&mut self, event: &SseEvent) -> Step {
        let data = event.data.trim();
        if data == "[DONE]" {
            return if self.truncated {
                Step::Truncated
            } else {
                Step::Done
            };
        }
        let value: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(_) => {
                return Step::Fail(ModelError::Protocol(format!(
                    "{} sent a malformed stream chunk",
                    self.vendor
                )));
            }
        };
        if let Some(err) = value.get("error") {
            let message = err
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| err.as_str())
                .unwrap_or("unknown error");
            let message = scrub(message, &[self.key.as_str()]);
            return Step::Fail(ModelError::Protocol(format!(
                "{} stream error: {}",
                self.vendor,
                truncate_chars(&message, 300)
            )));
        }
        let choice = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first());
        let Some(choice) = choice else {
            return Step::Skip;
        };
        if let Some(reason) = choice.get("finish_reason").filter(|r| !r.is_null()) {
            self.finished = true;
            // A reason that is not a string is not a clean stop either.
            if !reason.as_str().is_some_and(|r| finished_cleanly(Some(r))) {
                self.truncated = true;
            }
        }
        match choice
            .get("delta")
            .and_then(|d| d.get("content"))
            .and_then(Value::as_str)
        {
            Some(text) if !text.is_empty() => Step::Text(text.to_owned()),
            _ => Step::Skip,
        }
    }

    fn end_of_stream(&mut self) -> Option<ModelError> {
        if self.truncated {
            Some(ModelError::Truncated)
        } else if self.finished {
            None
        } else {
            Some(ModelError::Protocol(format!(
                "{} stream ended before [DONE]",
                self.vendor
            )))
        }
    }
}
