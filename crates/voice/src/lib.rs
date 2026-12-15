//! Voice input for the agent: an energy voice-activity detector, the pipeline
//! that turns audio chunks into transcript events, and a WAV file source.
//!
//! - [`EnergyVad`] cuts a stream of PCM chunks into utterances.
//! - [`VoicePipeline`] transcribes utterances while they are still being
//!   spoken, asks a [`vsa_types::Decider`] whether they are meant for the
//!   agent, and publishes [`VoiceEvent`]s.
//! - [`WavFileSource`] feeds a recorded file through the same path as a
//!   microphone would.

mod mute;
mod pipeline;
mod utterance;
mod vad;
mod wav;

pub use mute::MuteGate;
pub use pipeline::{VoiceConfig, VoicePipeline, word_count};
pub use utterance::Utterance;
pub use vad::{EnergyVad, VadConfig, VadEvent, rms_dbfs};
/// Defined in `vsa-types` so the brain can route it; re-exported here.
pub use vsa_types::VoiceEvent;
pub use wav::WavFileSource;
