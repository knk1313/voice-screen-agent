//! エージェントの音声入力: エネルギーベースの音声区間検出器(VAD)、音声チャンクを
//! 文字起こしのイベントに変えるパイプライン、WAV ファイルのソース。
//!
//! - [`EnergyVad`] は、PCM チャンクのストリームを発話に区切る。
//! - [`VoicePipeline`] は、発話の最中から文字起こしを行い、エージェントに向けた
//!   ものかどうかを [`vsa_types::Decider`] に尋ね、[`VoiceEvent`] を発行する。
//! - [`WavFileSource`] は、録音済みのファイルを、マイクと同じ経路に流し込む。

mod mute;
mod pipeline;
mod utterance;
mod vad;
mod wav;

pub use mute::MuteGate;
pub use pipeline::{VoiceConfig, VoicePipeline};
pub use utterance::Utterance;
pub use vad::{EnergyVad, VadConfig, VadEvent};
/// brain が振り分けられるように `vsa-types` で定義し、ここで再エクスポートする。
pub use vsa_types::VoiceEvent;
pub use wav::WavFileSource;
