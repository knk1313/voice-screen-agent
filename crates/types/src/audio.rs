//! 音声入力と音声認識（speech-to-text）の契約。

use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;

use crate::model::ModelError;

/// 音声パイプラインが、1 つの発話について報告する内容。brain がこれを
/// 振り分ける（タスクを始める、inbox に足す、無視する）。
#[derive(Clone, Debug, PartialEq)]
pub enum VoiceEvent {
    /// ここまでの発話の書き起こし。
    Partial { text: String },
    /// 話し手が話し終える前に、依頼が明確で、エージェント宛てだと分かった。
    /// 1 つの発話につき、送るのは最大 1 回。
    Intent { text: String, probability: f64 },
    /// エージェント宛てだった発話の、完全な書き起こし。
    /// 同じ発話の `Intent` のあとに、必ず届く。
    Final { text: String },
    /// 何も実行しなかった発話（エージェント宛てでない、判定に失敗した、
    /// 書き起こしに失敗した）。
    Ignored { text: String, reason: String },
}

/// モノラルの PCM16 サンプル。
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

/// マイク、またはファイル。ソースが終わるとストリームも終わる。
/// drop すると録音が止まる。
pub trait AudioSource: Send {
    fn name(&self) -> &str;
    fn start(self: Box<Self>) -> Result<AudioStream, AudioError>;
}

#[async_trait]
pub trait Stt: Send + Sync {
    fn name(&self) -> &str;
    /// 1 つの発話を書き起こす。何も話されていなければ空文字列。
    async fn transcribe(&self, pcm: &[i16], rate: u32) -> Result<String, ModelError>;
}
