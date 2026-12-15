//! The line-command grammar: parsing what the planner writes, naming keys,
//! printing canonical lines, and matching instant (no-model) commands.
//!
//! One command per line. [`parse_line`] turns a line into a validated
//! [`vsa_types::Command`] (or a rejection with a reason the model can act on),
//! [`LineParser`] does the same for a streamed reply, and [`format_command`]
//! prints the canonical line that parses back to the same command.

mod clean;
mod format;
mod parse;
mod stream;

pub mod instant;
pub mod keys;

pub use format::format_command;
pub use parse::{
    MAX_ELEMENT_ID, MAX_LABEL_CHARS, MAX_OPEN_CHARS, MAX_TYPE_CHARS, MAX_WAIT_MS, ParserConfig,
    parse_line,
};
pub use stream::{LineParser, parse_all};
pub use vsa_types::quote;

/// A parser could not be built from its configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GrammarError {
    /// `Norm1000` converts the model's grid to pixels, so the frame size is
    /// required; without it grid numbers would reach the screen as pixels.
    #[error("the norm1000 coordinate space needs the frame width and height")]
    Norm1000NeedsSize,
}

#[cfg(test)]
mod tests;
