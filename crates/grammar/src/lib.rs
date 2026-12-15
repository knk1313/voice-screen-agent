//! The line-command grammar: parsing what the planner writes, naming keys,
//! printing canonical lines, and matching instant (no-model) commands.
//!
//! One command per line. [`parse_line`] turns a line into a validated
//! [`vsa_types::Command`] (or a rejection with a reason the model can act on)
//! and [`LineParser`] does the same for a streamed reply. The canonical line
//! that parses back to the same command is `Command`'s `Display` (in
//! `vsa-types`), so every crate prints the same line.

mod clean;
mod parse;
mod stream;

pub mod instant;
pub mod keys;

pub use parse::{
    MAX_ELEMENT_ID, MAX_LABEL_CHARS, MAX_OPEN_CHARS, MAX_TYPE_CHARS, MAX_WAIT_MS, ParserConfig,
    parse_line,
};
pub use stream::LineParser;
#[cfg(test)]
pub(crate) use stream::parse_all;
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
