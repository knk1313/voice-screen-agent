//! `vendor:model` specs and the factories that turn them into backends.

use std::sync::Arc;

use vsa_types::{Decider, ModelError, Provider, Stt};

use crate::anthropic::AnthropicProvider;
use crate::config::ModelConfig;
use crate::fake::{FakeDecider, FakeProvider};
use crate::local::LocalDecider;
use crate::openai_compat::OpenAiCompatProvider;
use crate::structured::StructuredDecider;
use crate::stt::{CommandStt, FakeStt, HttpStt};

/// The planner used when nothing else is chosen.
pub const DEFAULT_PROVIDER: &str = "anthropic:claude-haiku-5-5";
/// The decider used when nothing else is chosen.
pub const DEFAULT_DECIDER: &str = "structured:anthropic:claude-haiku-5-5";

const PROVIDER_VENDORS: &str =
    "anthropic, openai, openrouter, ollama, lmstudio, openai-compatible, fake";
const DECIDER_KINDS: &str = "structured:<provider spec>, local, fake";
const STT_VENDORS: &str = "openai, groq, openai-compatible, command, fake";

/// Split `vendor:rest` at the first colon (model names may contain more, as
/// in `ollama:llama3.2:3b`). The vendor is trimmed and lowercased.
pub fn split_spec(spec: &str) -> (String, &str) {
    match spec.trim().split_once(':') {
        Some((vendor, rest)) => (vendor.trim().to_ascii_lowercase(), rest.trim()),
        None => (spec.trim().to_ascii_lowercase(), ""),
    }
}

fn need_model(spec: &str, vendor: &str, rest: &str) -> Result<(), ModelError> {
    if rest.is_empty() {
        Err(ModelError::Unsupported(format!(
            "spec '{spec}' needs a model, e.g. {vendor}:<model>"
        )))
    } else {
        Ok(())
    }
}

/// Build a planner provider from a spec such as `anthropic:claude-haiku-5-5`.
///
/// Unknown vendors and missing models are [`ModelError::Unsupported`]. No key
/// is read here; a missing key surfaces as [`ModelError::MissingKey`] when
/// the first request is made.
pub fn provider(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Provider>, ModelError> {
    let (vendor, rest) = split_spec(spec);
    match vendor.as_str() {
        "fake" => Ok(Arc::new(FakeProvider::new(rest))),
        "anthropic" => {
            need_model(spec, &vendor, rest)?;
            Ok(Arc::new(AnthropicProvider::new(rest, cfg)?))
        }
        "openai" | "openrouter" | "ollama" | "lmstudio" | "openai-compatible" => {
            need_model(spec, &vendor, rest)?;
            Ok(Arc::new(OpenAiCompatProvider::new(&vendor, rest, cfg)?))
        }
        "structured" | "local" => Err(ModelError::Unsupported(format!(
            "'{vendor}' is a decider, not a planner provider; providers: {PROVIDER_VENDORS}"
        ))),
        other => Err(ModelError::Unsupported(format!(
            "unknown provider vendor '{other}'; known: {PROVIDER_VENDORS}"
        ))),
    }
}

/// Build a decider from a spec: `structured:<provider spec>`, `local` or `fake`.
pub fn decider(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Decider>, ModelError> {
    let (kind, rest) = split_spec(spec);
    match kind.as_str() {
        "local" => Ok(Arc::new(LocalDecider::new())),
        "fake" => Ok(Arc::new(FakeDecider::new())),
        "structured" => {
            if rest.is_empty() {
                return Err(ModelError::Unsupported(
                    "spec 'structured' needs a provider, e.g. structured:anthropic:<model>".into(),
                ));
            }
            Ok(Arc::new(StructuredDecider::new(provider(rest, cfg)?)))
        }
        other => Err(ModelError::Unsupported(format!(
            "unknown decider '{other}'; known: {DECIDER_KINDS}"
        ))),
    }
}

/// Build a speech-to-text backend from a spec such as `openai:gpt-4o-mini-transcribe`,
/// `command:whisper-cli -m model.bin -nt -f` or `fake:open safari`.
pub fn stt(spec: &str, cfg: &ModelConfig) -> Result<Arc<dyn Stt>, ModelError> {
    let (vendor, rest) = split_spec(spec);
    match vendor.as_str() {
        "fake" => Ok(Arc::new(FakeStt::new(rest))),
        "command" => Ok(Arc::new(CommandStt::new(rest, cfg.timeout())?)),
        "openai" | "groq" | "openai-compatible" => {
            need_model(spec, &vendor, rest)?;
            Ok(Arc::new(HttpStt::new(&vendor, rest, cfg)?))
        }
        other => Err(ModelError::Unsupported(format!(
            "unknown speech-to-text vendor '{other}'; known: {STT_VENDORS}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(r: Result<impl Sized, ModelError>) -> String {
        match r {
            Err(ModelError::Unsupported(m)) => m,
            Err(other) => panic!("wrong error {other:?}"),
            Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn split_keeps_colons_in_the_model() {
        assert_eq!(
            split_spec("ollama:llama3.2:3b"),
            ("ollama".to_owned(), "llama3.2:3b")
        );
        assert_eq!(split_spec(" Anthropic : m "), ("anthropic".to_owned(), "m"));
        assert_eq!(split_spec("local"), ("local".to_owned(), ""));
    }

    #[test]
    fn providers_by_spec() {
        let cfg =
            ModelConfig::default().with_base_url("openai-compatible", "http://127.0.0.1:9/v1");
        for (spec, name) in [
            ("anthropic:claude-haiku-5-5", "anthropic:claude-haiku-5-5"),
            ("openai:gpt-x", "openai:gpt-x"),
            ("openrouter:google/gemini-x", "openrouter:google/gemini-x"),
            ("ollama:llama3.2:3b", "ollama:llama3.2:3b"),
            ("lmstudio:m", "lmstudio:m"),
            ("openai-compatible:m", "openai-compatible:m"),
            ("fake:demo", "fake:demo"),
        ] {
            assert_eq!(provider(spec, &cfg).unwrap().name(), name);
        }
        assert_eq!(
            provider("openrouter:google/gemini-x", &cfg)
                .unwrap()
                .coordinate_space(),
            vsa_types::CoordinateSpace::Norm1000
        );
        assert_eq!(
            provider(DEFAULT_PROVIDER, &cfg).unwrap().coordinate_space(),
            vsa_types::CoordinateSpace::Pixels
        );
    }

    #[test]
    fn provider_spec_errors() {
        let cfg = ModelConfig::default();
        assert!(err(provider("mystery:model", &cfg)).contains("unknown provider vendor 'mystery'"));
        assert!(err(provider("anthropic", &cfg)).contains("needs a model"));
        assert!(err(provider("openai:", &cfg)).contains("needs a model"));
        assert!(err(provider("", &cfg)).contains("unknown provider vendor"));
        assert!(err(provider("structured:anthropic:m", &cfg)).contains("decider"));
        assert!(err(provider("openai-compatible:m", &cfg)).contains("base URL"));
    }

    #[test]
    fn deciders_by_spec_including_nested() {
        let cfg = ModelConfig::default();
        assert_eq!(decider("local", &cfg).unwrap().name(), "local");
        assert_eq!(decider("fake", &cfg).unwrap().name(), "fake");
        assert_eq!(
            decider("structured:anthropic:claude-haiku-5-5", &cfg)
                .unwrap()
                .name(),
            "structured:anthropic:claude-haiku-5-5"
        );
        assert_eq!(
            decider(DEFAULT_DECIDER, &cfg).unwrap().name(),
            DEFAULT_DECIDER
        );
        assert_eq!(
            decider("structured:ollama:llama3.2:3b", &cfg)
                .unwrap()
                .name(),
            "structured:ollama:llama3.2:3b"
        );
        assert!(err(decider("structured", &cfg)).contains("needs a provider"));
        assert!(err(decider("structured:nope:x", &cfg)).contains("unknown provider vendor 'nope'"));
        assert!(err(decider("structured:structured:fake:x", &cfg)).contains("decider"));
        assert!(err(decider("oracle", &cfg)).contains("unknown decider"));
    }

    #[test]
    fn stt_specs() {
        let cfg =
            ModelConfig::default().with_base_url("openai-compatible", "http://127.0.0.1:9/v1");
        assert_eq!(
            stt("openai:whisper-1", &cfg).unwrap().name(),
            "openai:whisper-1"
        );
        assert_eq!(
            stt("groq:whisper-large-v3", &cfg).unwrap().name(),
            "groq:whisper-large-v3"
        );
        assert_eq!(
            stt("openai-compatible:w", &cfg).unwrap().name(),
            "openai-compatible:w"
        );
        assert_eq!(
            stt("fake:hello there", &cfg).unwrap().name(),
            "fake:hello there"
        );
        assert_eq!(
            stt("command:whisper -nt -f", &cfg).unwrap().name(),
            "command:whisper -nt -f"
        );
        assert!(err(stt("command:", &cfg)).contains("needs a program"));
        assert!(err(stt("openai", &cfg)).contains("needs a model"));
        assert!(err(stt("deepgram:x", &cfg)).contains("unknown speech-to-text vendor"));
    }
}
