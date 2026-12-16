//! OpenAI 形式の Chat Completions provider(SSE でストリーミングする)。
//!
//! 1つの実装で、OpenAI、OpenRouter、Ollama、LM Studio、および互換サーバーのすべてを
//! 扱う。違いは base URL、キーの変数、キーが必要かどうかだけである。

use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use vsa_types::{ChatRequest, CoordinateSpace, ModelError, Provider, TextStream, UsageSlot};

use crate::config::{KeySource, ModelConfig};
use crate::http::{
    EventHandler, Step, WarmState, check_status, count, finished_cleanly, map_error,
    record_headers_ms, sse_events, text_stream, warm_up,
};
use crate::redact::{scrub, truncate_chars};
use crate::sse::SseEvent;

/// ベンダーが素の Chat Completions とどう違うか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavor {
    /// api.openai.com: 新しいモデルは `max_completion_tokens` を求め、temperature は
    /// デフォルトしか受け付けない。
    OpenAi,
    /// openrouter.ai: レイテンシのため reasoning はオフ、usage の集計はオン。
    OpenRouter,
    /// ローカルまたは自前でホストするサーバー。
    Plain,
}

/// `stream: true` で `POST {base}/chat/completions` を呼ぶ。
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
    pub(crate) warm: WarmState,
}

impl OpenAiCompatProvider {
    /// `model` を提供する `vendor`(`openai`、`openrouter`、`ollama`、`lmstudio`、
    /// `openai-compatible`)用の provider。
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
            warm: WarmState::default(),
        })
    }

    /// JSON のリクエストボディ。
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
            Flavor::OpenAi => {
                body["max_completion_tokens"] = json!(req.max_tokens);
                body["stream_options"] = json!({"include_usage": true});
            }
            Flavor::OpenRouter => {
                body["stream_options"] = json!({"include_usage": true});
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

    /// モデルファミリーのデフォルト。呼び出し側は上書きできる(brain の
    /// `BrainConfig.coordinate_space`)。たとえば、モデル名からどのファミリーか
    /// 分からないゲートウェイの場合などである。
    fn coordinate_space(&self) -> CoordinateSpace {
        // 1つのエンドポイントが多くのベンダーのモデルを提供する。Gemini のモデルは
        // 0-1000 のグリッドで位置を指し、それ以外はピクセルで指す。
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
        self.warm.settle().await;
        let sent = Instant::now();
        let resp = tokio::time::timeout(self.timeout, req.send())
            .await
            .map_err(|_| {
                ModelError::Timeout(u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX))
            })?
            .map_err(|e| map_error(&e, self.timeout, &secrets))?;
        record_headers_ms(request.usage.as_ref(), sent);
        self.warm.touch();
        let resp = check_status(&self.vendor, resp, self.timeout, &secrets).await?;
        let handler = ChatEvents {
            vendor: self.vendor.clone(),
            key: key.unwrap_or_default(),
            finished: false,
            truncated: false,
            usage: request.usage,
        };
        Ok(text_stream(sse_events(resp, self.timeout), handler))
    }

    async fn warm_up(&self) -> Option<f64> {
        warm_up(&self.client, &self.url, &self.warm, self.timeout).await
    }
}

/// Chat Completions のストリームのチャンクを解釈する。
struct ChatEvents {
    vendor: String,
    /// エラーのペイロードをスクラブするためだけに保持する。出力はしない。
    key: String,
    /// `finish_reason` を見た: サーバーが `[DONE]` を送らなくても、モデルは完了している。
    finished: bool,
    /// `finish_reason` が `length` だった: 返信がトークンの上限で止まった。
    truncated: bool,
    usage: Option<UsageSlot>,
}

impl ChatEvents {
    fn record(&self, value: &Value, reason: Option<&str>) {
        let Some(slot) = &self.usage else {
            return;
        };
        let usage = value.get("usage").filter(|u| u.is_object());
        slot.update(|u| {
            if let Some(reason) = reason {
                u.stop_reason = Some(reason.to_owned());
            }
            if let Some(usage) = usage {
                u.input_tokens = count(usage.get("prompt_tokens")).or(u.input_tokens);
                u.output_tokens = count(usage.get("completion_tokens")).or(u.output_tokens);
                u.cache_read_input_tokens = count(
                    usage
                        .get("prompt_tokens_details")
                        .and_then(|d| d.get("cached_tokens")),
                )
                .or(u.cache_read_input_tokens);
            }
        });
    }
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
        let reason = choice
            .and_then(|c| c.get("finish_reason"))
            .and_then(Value::as_str);
        self.record(&value, reason);
        let Some(choice) = choice else {
            return Step::Skip;
        };
        if let Some(reason) = choice.get("finish_reason").filter(|r| !r.is_null()) {
            self.finished = true;
            // 文字列でない理由も、正常な停止ではない。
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
