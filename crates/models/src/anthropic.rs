//! Anthropic Messages API の provider(SSE でストリーミングする)。

use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use vsa_types::{ChatRequest, ModelError, Provider, TextStream, UsageSlot};

use crate::config::{KeySource, ModelConfig};
use crate::http::{
    EventHandler, Step, WarmState, check_status, count, finished_cleanly, map_error,
    record_headers_ms, sse_events, text_stream, warm_up,
};
use crate::redact::{scrub, truncate_chars};
use crate::sse::SseEvent;

const VENDOR: &str = "anthropic";
const API_VERSION: &str = "2023-06-01";

/// `output_config.effort` を受け付けるモデルの名前の一部。ほかのモデル（Haiku 4.5 など）に
/// 送ると 400 になるため、送らずにモデルの既定で動かす。
const EFFORT_MODELS: &[&str] = &[
    "claude-fable-5",
    "claude-mythos-5",
    "claude-opus-5",
    "claude-sonnet-5",
    "claude-haiku-5",
    "claude-opus-4-8",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-sonnet-4-6",
    "claude-opus-4-5",
];

/// `thinking: {"type": "disabled"}` を受け付けるモデルの名前の一部。Opus 5.5 などは
/// 思考を切れず、送ると 400 になる。Haiku 5.5 は effort が high 以下なら切れる
/// (https://platform.claude.com/docs/en/build-with-claude/effort)。
const NO_THINKING_MODELS: &[&str] = &["claude-haiku-5"];

/// `model` が思考を切る指定を受け付けるか。
pub(crate) fn can_disable_thinking(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    NO_THINKING_MODELS.iter().any(|p| m.contains(p))
}

/// `model` が `output_config.effort` を受け付けるか。
pub(crate) fn supports_effort(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    EFFORT_MODELS.iter().any(|p| m.contains(p))
}

/// `stream: true` で `POST {base}/v1/messages` を呼ぶ。
///
/// キーの値ではなく、キーを入れた変数の*名前*を保持する。
#[derive(Debug)]
pub(crate) struct AnthropicProvider {
    name: String,
    model: String,
    url: String,
    key_env: String,
    keys: KeySource,
    client: reqwest::Client,
    timeout: Duration,
    pub(crate) warm: WarmState,
}

impl AnthropicProvider {
    /// `cfg` のエンドポイントとキー変数を使う、`model` 用の provider。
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
            warm: WarmState::default(),
        })
    }

    /// JSON のリクエストボディ。ターンをまたいで変わらない system プロンプトを、
    /// キャッシュの区切り(`cache_control`)つきの先頭のブロックにし、ターンごとに
    /// 変わる画像とテキストはその後ろに置く。画像はテキストの前に並べる。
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
        if let Some(effort) = req.effort.filter(|_| supports_effort(&self.model)) {
            body["output_config"] = json!({"effort": effort.as_str()});
        }
        // 思考を切れるのは effort が high 以下のときだけ。指定がなければモデルの既定
        // (Haiku 5.5 は medium)で、どれも high 以下である
        if req.no_thinking && can_disable_thinking(&self.model) {
            body["thinking"] = json!({"type": "disabled"});
        }
        if !req.system.is_empty() {
            body["system"] = json!([{
                "type": "text",
                "text": req.system,
                "cache_control": {"type": "ephemeral"},
            }]);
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
        self.warm.settle().await;
        let sent = Instant::now();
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
        record_headers_ms(request.usage.as_ref(), sent);
        self.warm.touch();
        let resp = check_status(VENDOR, resp, self.timeout, &secrets).await?;
        Ok(text_stream(
            sse_events(resp, self.timeout),
            AnthropicEvents {
                key,
                truncated: false,
                usage: request.usage,
            },
        ))
    }

    async fn warm_up(&self) -> Option<f64> {
        warm_up(&self.client, &self.url, &self.warm, self.timeout).await
    }
}

/// Anthropic のストリームイベントを解釈する。
struct AnthropicEvents {
    /// エラーイベントをスクラブするためだけに保持する。出力はしない。
    key: String,
    /// `message_delta` が、返信を途中で打ち切る停止理由を報告した
    /// ([`finished_cleanly`] を参照)。
    truncated: bool,
    usage: Option<UsageSlot>,
}

impl AnthropicEvents {
    /// `usage` オブジェクトにある、報告された項目だけを書き込む。
    fn record_usage(&self, usage: Option<&Value>) {
        let (Some(slot), Some(usage)) = (&self.usage, usage) else {
            return;
        };
        let field = |name: &str| count(usage.get(name));
        slot.update(|u| {
            u.input_tokens = field("input_tokens").or(u.input_tokens);
            u.output_tokens = field("output_tokens").or(u.output_tokens);
            u.cache_read_input_tokens =
                field("cache_read_input_tokens").or(u.cache_read_input_tokens);
            u.cache_creation_input_tokens =
                field("cache_creation_input_tokens").or(u.cache_creation_input_tokens);
        });
    }

    fn record_stop_reason(&self, reason: Option<&str>) {
        if let (Some(slot), Some(reason)) = (&self.usage, reason) {
            slot.update(|u| u.stop_reason = Some(reason.to_owned()));
        }
    }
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
            "message_start" => {
                self.record_usage(value.get("message").and_then(|m| m.get("usage")));
                Step::Skip
            }
            "message_delta" => {
                self.record_usage(value.get("usage"));
                let reason = value
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str);
                self.record_stop_reason(reason);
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
