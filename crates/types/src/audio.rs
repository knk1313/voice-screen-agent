//! Audio in and speech-to-text contracts.

use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;

use crate::model::ModelError;

/// What the voice pipeline reports about one utterance. The brain routes
/// these (start a task, add to the inbox, ignore).
#[derive(Clone, Debug, PartialEq)]
pub enum VoiceEvent {
    /// A transcript of the utterance so far.
    Partial { text: String },
    /// The request is clear and addressed to the agent before the speaker has
    /// finished. Sent at most once per utterance.
    Intent { text: String, probability: f64 },
    /// The full transcript of an utterance that was addressed to the agent.
    /// Always follows an `Intent` for the same utterance.
    Final { text: String },
    /// Speech that was not acted on (not addressed, a failed check or a
    /// failed transcription).
    Ignored { text: String, reason: String },
}

/// Mono PCM16 samples.
#[derive(Clone, Debug)]
pub struct AudioChunk {
    pub pcm: Vec<i16>,
    pub rate: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("microphone access is not permitted: {0}")]
    Permission(String),
    #[error("no audio input: {0}")]
    NoDevice(String),
    #[error("audio failed: {0}")]
    Failed(String),
}

pub type AudioStream = Pin<Box<dyn Stream<Item = AudioChunk> + Send>>;

/// A microphone or a file. The stream ends when the source does; dropping it
/// stops capture.
pub trait AudioSource: Send {
    fn name(&self) -> &str;
    fn start(self: Box<Self>) -> Result<AudioStream, AudioError>;
}

#[async_trait]
pub trait Stt: Send + Sync {
    fn name(&self) -> &str;
    /// Transcribe one utterance. Empty string when nothing was said.
    async fn transcribe(&self, pcm: &[i16], rate: u32) -> Result<String, ModelError>;
}
