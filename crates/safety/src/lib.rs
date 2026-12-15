//! Safety for the voice and screen agent: rules and risk gate, the Esc-twice
//! kill switch, the input arbiter (user takeover) and the pure helpers a
//! confirmer uses (prompt line, answer rule).
//!
//! This crate has no keyword heuristic of its own. The offline heuristic
//! decider lives in `vsa-models` and is injected as the gate's `fallback`.
//! The terminal confirmer lives in the CLI, which owns the terminal.

mod arbiter;
mod confirm;
mod esc;
mod gate;
mod rules;

pub use arbiter::{InputArbiter, PromptGuard, Takeover};
pub use confirm::{confirmation_prompt, parse_yes};
pub use esc::EscDetector;
pub use gate::{GateConfig, RuleGate};
pub use rules::{needs_risk_check, rule_check};
