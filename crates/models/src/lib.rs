//! Everything that talks to a model: planner providers, decision backends and
//! speech-to-text, built from `vendor:model` spec strings.
//!
//! Swapping models is a one-string change, and nothing outside this crate
//! knows a vendor name. Start with [`provider`], [`decider`] and [`stt`].
//!
//! The public surface is the three factories, [`ModelConfig`], the helpers
//! [`required_key_env`], [`key_envs`] and [`default_decider_for`] (all vendor
//! knowledge stays here), the defaults, [`LocalDecider`] and the fakes.
//!
//! Coordinate space: each provider reports its model family's default through
//! `Provider::coordinate_space`. That is only a default: the caller may
//! override it (the brain has `BrainConfig.coordinate_space`).
//!
//! Safety properties:
//! - API keys are read from the environment at call time, never stored in a
//!   struct, never printed, and scrubbed (with every `sk-...` shaped token)
//!   from error messages.
//! - Streams yield text as it arrives; nothing buffers a whole reply. A reply
//!   that stopped at the token limit ends with `ModelError::Truncated`.
//! - One HTTP client per [`ModelConfig`] (clones share it), with redirects
//!   disabled so a key never follows a redirect to another host.
//! - Every buffer that grows with remote input is bounded: SSE lines, reply
//!   size, error bodies, command output.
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

pub use config::ModelConfig;
pub use fake::{FakeDecider, FakeProvider, FakeReply};
pub use local::LocalDecider;
pub use spec::{
    DEFAULT_DECIDER, DEFAULT_PROVIDER, decider, default_decider_for, key_envs, provider,
    required_key_env, stt,
};
pub use stt::FakeStt;
