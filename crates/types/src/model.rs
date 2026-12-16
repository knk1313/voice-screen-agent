//! プランナーモデルの契約。
//!
//! プロバイダは、プレーンなテキストをストリームで返す。プランナーは、モデルが
//! まだ書いている途中で、そのテキストから完結したコマンド行を取り出す。
//! そのためアダプタは、デルタを届いたそばから渡し、返信全体を
//! バッファしてはならない。

use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_core::Stream;

use crate::frame::SharedFrame;

/// 1 回のリクエスト。システムプロンプト、ユーザーメッセージ 1 つ、そして
/// そのユーザーメッセージに属する画像。ターンをまたいで履歴は積まない。
/// プランナーが、ターンごとにコンテキストを組み直す。
#[derive(Clone, Debug)]
pub struct ChatRequest {
    pub system: String,
    pub user: String,
    pub images: Vec<SharedFrame>,
    pub max_tokens: u32,
    /// 考える量（Anthropic の `output_config.effort`）。`None` ならモデルの既定。
    /// 対応しないモデルやプロバイダは無視する。
    pub effort: Option<Effort>,
    /// 返信の前に考えさせない。短い分類で使う。思考を切れるモデルにだけ効き、ほかでは無視する。
    pub no_thinking: bool,
    /// 返信の使用量の書き込み先。`None` なら記録しない。
    pub usage: Option<UsageSlot>,
}

/// モデルが返信の前に考える量。低いほど速く、安い。思考は出力トークンに数えられ、
/// 最初のコマンド行が届くまでの時間をそのまま延ばす。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
}

impl Effort {
    /// API に送る値。
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }
}

impl std::str::FromStr for Effort {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Effort::Low),
            "medium" => Ok(Effort::Medium),
            "high" => Ok(Effort::High),
            other => Err(format!(
                "unknown effort {other:?} (use low, medium or high)"
            )),
        }
    }
}

/// 1 回のモデル呼び出しの使用量と停止理由。値は応答が報告したものだけで、
/// 報告のない項目は `None` のままにする（0 と推測しない）。画面の文字は入らない。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    pub stop_reason: Option<String>,
    /// リクエストを送ってから、応答のヘッダが届くまでのミリ秒。接続を新しく
    /// 開いたときは、その接続と TLS の時間を含む。
    pub headers_ms: Option<f64>,
}

impl ModelUsage {
    /// 実行ログに書く JSON。報告のない項目は `null`。
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "cache_read_input_tokens": self.cache_read_input_tokens,
            "cache_creation_input_tokens": self.cache_creation_input_tokens,
            "stop_reason": self.stop_reason,
            "headers_ms": self.headers_ms.map(|v| (v * 10.0).round() / 10.0),
        })
    }
}

/// プロバイダがストリームの途中で [`ModelUsage`] を書き込み、呼び出し側が読む。
/// clone は同じ場所を共有する。
#[derive(Clone, Debug, Default)]
pub struct UsageSlot(Arc<Mutex<ModelUsage>>);

impl UsageSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// 現在の値を `f` で更新する。
    pub fn update(&self, f: impl FnOnce(&mut ModelUsage)) {
        if let Ok(mut usage) = self.0.lock() {
            f(&mut usage);
        }
    }

    /// 現在の値のコピー。
    pub fn get(&self) -> ModelUsage {
        self.0.lock().map(|u| u.clone()).unwrap_or_default()
    }
}

/// モデルが X と Y をどう書くか。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CoordinateSpace {
    /// スクリーンショットのピクセル（grammar 本来の座標系）。
    #[default]
    Pixels,
    /// スクリーンショット上の 0-1000 のグリッド（これを必須とするモデルファミリーがある）。
    Norm1000,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum ModelError {
    /// キーは呼び出し時に参照する。値がエラーに現れることはない。
    #[error("no API key for {vendor}: set {env}")]
    MissingKey { vendor: String, env: String },
    #[error("{vendor} returned HTTP {status}: {message}")]
    Http {
        vendor: String,
        status: u16,
        message: String,
    },
    #[error("network error: {0}")]
    Transport(String),
    #[error("unexpected reply: {0}")]
    Protocol(String),
    #[error("timed out after {0} ms")]
    Timeout(u64),
    #[error("not supported: {0}")]
    Unsupported(String),
    /// 返信がトークン上限に達した。プロバイダはこれをストリームの最後の
    /// 要素として返す。呼び出し側は、終わっていない末尾を実行せずに捨てなければならない
    /// （途中で切れた `click 640 80` が `click 640 8` と読めてしまう）。
    #[error("reply cut off at the token limit")]
    Truncated,
}

pub type TextStream = Pin<Box<dyn Stream<Item = Result<String, ModelError>> + Send>>;

#[async_trait]
pub trait Provider: Send + Sync {
    /// このプロバイダを作ったときの spec。例: "anthropic:claude-haiku-5-5"。
    fn name(&self) -> &str;
    fn coordinate_space(&self) -> CoordinateSpace {
        CoordinateSpace::Pixels
    }
    /// ストリーム形式の返信を始める。最初のバイトより前のエラーはここで返し、
    /// それ以降のエラーはストリームの要素として届く。ストリームを drop すると、
    /// リクエストがキャンセルされる。
    async fn stream(&self, request: ChatRequest) -> Result<TextStream, ModelError>;
    /// 接続を先に開いておく（トークンを使わない軽いリクエスト）。直近に使った接続が
    /// あるなら何もしない。実際にリクエストを送ったときだけ、かかったミリ秒を返す。
    /// 失敗は無視してよい（本番のリクエストが改めて接続する）。
    async fn warm_up(&self) -> Option<f64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_parses_the_three_levels_and_rejects_others() {
        for (s, e) in [
            ("low", Effort::Low),
            (" Medium ", Effort::Medium),
            ("HIGH", Effort::High),
        ] {
            assert_eq!(s.parse::<Effort>(), Ok(e));
            assert_eq!(e.as_str().parse::<Effort>(), Ok(e));
        }
        assert!("max".parse::<Effort>().is_err());
        assert!("".parse::<Effort>().is_err());
    }

    #[test]
    fn usage_json_keeps_unreported_fields_null_instead_of_zero() {
        let json = ModelUsage::default().to_json();
        for key in [
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "stop_reason",
            "headers_ms",
        ] {
            assert!(
                json.get(key).is_some_and(serde_json::Value::is_null),
                "{key}"
            );
        }
    }

    #[test]
    fn a_cloned_slot_shares_what_the_provider_writes() {
        let slot = UsageSlot::new();
        let writer = slot.clone();
        writer.update(|u| u.input_tokens = Some(7));
        assert_eq!(slot.get().input_tokens, Some(7));
    }
}
