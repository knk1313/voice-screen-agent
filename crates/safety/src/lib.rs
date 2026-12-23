//! 音声・画面エージェントの安全機構: ルールとリスクのゲート、Esc 2回の kill switch、
//! 入力の arbiter(ユーザーによる引き継ぎ)、そして confirmer が使う純粋な
//! ヘルパー(プロンプト行、回答のルール)。
//!
//! この crate のキーワードは、要素の名前の下限([`words`])だけである。オフラインの
//! ヒューリスティック decider は `vsa-models` にあり、ゲートの `fallback` として
//! 注入される。端末の confirmer は、端末を持つ CLI にある。

mod arbiter;
mod confirm;
mod esc;
mod fast;
mod focus;
mod gate;
mod harmless;
mod keys;
mod rules;
mod shell;
mod words;

pub use arbiter::{InputArbiter, PromptGuard, Takeover};
pub use confirm::{confirmation_prompt, parse_yes};
pub use gate::{GateConfig, RuleGate};
pub use rules::is_terminal_app;
