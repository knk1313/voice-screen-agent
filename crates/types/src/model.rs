//! プランナーモデルの契約。
//!
//! プロバイダは、プレーンなテキストをストリームで返す。プランナーは、モデルが
//! まだ書いている途中で、そのテキストから完結したコマンド行を取り出す。
//! そのためアダプタは、デルタを届いたそばから渡し、返信全体を
//! バッファしてはならない。

use std::pin::Pin;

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
}
