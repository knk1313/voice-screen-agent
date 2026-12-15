//! The planner-model contract.
//!
//! A provider streams plain text. The planner parses complete command lines
//! out of that text while the model is still writing, so adapters must yield
//! deltas as they arrive and never buffer the whole reply.

use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;

use crate::frame::SharedFrame;

/// One request: a system prompt, one user message, and images that belong to
/// the user message. Turns do not accumulate history; the planner rebuilds
/// the context every turn.
#[derive(Clone, Debug)]
pub struct ChatRequest {
    pub system: String,
    pub user: String,
    pub images: Vec<SharedFrame>,
    pub max_tokens: u32,
}

/// How a model writes X and Y.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CoordinateSpace {
    /// Screenshot pixels (the grammar's native space).
    #[default]
    Pixels,
    /// A 0-1000 grid over the screenshot (some model families insist on it).
    Norm1000,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum ModelError {
    /// The key is looked up at call time; the value never appears in errors.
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
    /// The reply hit the token limit. A provider yields it as the last
    /// stream item; the caller must discard the unterminated tail rather
    /// than run it (a cut `click 640 80` reads as `click 640 8`).
    #[error("reply cut off at the token limit")]
    Truncated,
}

pub type TextStream = Pin<Box<dyn Stream<Item = Result<String, ModelError>> + Send>>;

#[async_trait]
pub trait Provider: Send + Sync {
    /// The spec this provider was built from, e.g. "anthropic:claude-haiku-5-5".
    fn name(&self) -> &str;
    fn coordinate_space(&self) -> CoordinateSpace {
        CoordinateSpace::Pixels
    }
    /// Start a streamed reply. Errors before the first byte come back here;
    /// later ones arrive as stream items. Dropping the stream cancels the
    /// request.
    async fn stream(&self, request: ChatRequest) -> Result<TextStream, ModelError>;
}
