//! Safety for the voice and screen agent: rules and risk gate, the Esc-twice
//! kill switch, the input arbiter (user takeover) and a terminal confirmer.
//!
//! This crate has no keyword heuristic of its own. The offline heuristic
//! decider lives in `vsa-models` and is injected as the gate's `fallback`.

mod arbiter;
mod confirm;
mod esc;
mod gate;
mod rules;

pub use arbiter::{InputArbiter, Takeover};
pub use confirm::TerminalConfirmer;
pub use esc::EscDetector;
pub use gate::{GateConfig, RuleGate};
pub use rules::{needs_risk_check, rule_check};
