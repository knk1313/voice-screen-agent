//! Everything that talks to a model: planner providers, decision backends and
//! speech-to-text, built from `vendor:model` spec strings.
//!
//! Swapping models is a one-string change, and nothing outside this crate
//! knows a vendor name. Start with [`provider`], [`decider`] and [`stt`].
//!
//! Safety properties:
//! - API keys are read from the environment at call time, never stored in a
//!   struct, never printed, and scrubbed (with every `sk-...` shaped token)
//!   from error messages.
//! - Streams yield text as it arrives; nothing buffers a whole reply.
//! - [`FakeProvider`], [`FakeDecider`] and [`FakeStt`] make every other crate
//!   testable offline.

mod anthropic;
mod config;
mod fake;
mod http;
mod local;
mod openai_compat;
mod redact;
mod spec;
mod sse;
mod structured;
mod stt;
mod wav;

#[cfg(test)]
mod http_tests;
#[cfg(test)]
mod testutil;

pub use anthropic::AnthropicProvider;
pub use config::{KeySource, ModelConfig};
pub use fake::{
    DEFAULT_SCRIPT, DEMO_SCRIPT, FakeDecider, FakeProvider, FakeReply, RecordedDecision,
};
pub use local::{LocalDecider, risk_level};
pub use openai_compat::OpenAiCompatProvider;
pub use redact::{MARK as REDACTED, scrub};
pub use spec::{DEFAULT_DECIDER, DEFAULT_PROVIDER, decider, provider, split_spec, stt};
pub use sse::{SseDecoder, SseEvent};
pub use structured::StructuredDecider;
pub use stt::{CommandStt, FakeStt, HttpStt};
pub use wav::encode_wav;
