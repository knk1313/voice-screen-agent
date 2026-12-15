//! Streaming: complete lines out of chunks of model text.

use vsa_types::{CoordinateSpace, Parsed};

use crate::GrammarError;
use crate::parse::{ParserConfig, VERBS, parse_line};

/// Feed streamed text, get each command as soon as its newline arrives.
///
/// Lines that are not commands are kept in [`prose`](Self::prose). Code
/// fences are skipped (a language tag after the opening fence is ignored),
/// and a fence that wraps a command on one line still yields the command.
#[derive(Debug)]
pub struct LineParser {
    cfg: ParserConfig,
    buffer: String,
    count: usize,
    prose: Vec<String>,
}

impl LineParser {
    /// Fails when the config asks for `Norm1000` without a frame size.
    pub fn new(cfg: ParserConfig) -> Result<Self, GrammarError> {
        if cfg.space == CoordinateSpace::Norm1000 && cfg.frame_size().is_none() {
            return Err(GrammarError::Norm1000NeedsSize);
        }
        Ok(Self::unchecked(cfg))
    }

    /// Without the size check: a bad config rejects the lines that need it.
    fn unchecked(cfg: ParserConfig) -> Self {
        Self {
            cfg,
            buffer: String::new(),
            count: 0,
            prose: Vec::new(),
        }
    }

    /// Add text; returns the commands completed by newlines in it.
    pub fn feed(&mut self, chunk: &str) -> Vec<Parsed> {
        self.buffer.push_str(chunk);
        let text = std::mem::take(&mut self.buffer);
        let mut out = Vec::new();
        let mut parts = text.split('\n').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                self.line(part, &mut out);
            } else {
                self.buffer = part.to_owned();
            }
        }
        out
    }

    /// Parse the unterminated tail as a line (the stream ended).
    pub fn flush(&mut self) -> Vec<Parsed> {
        let tail = std::mem::take(&mut self.buffer);
        let mut out = Vec::new();
        if !tail.trim().is_empty() {
            self.line(&tail, &mut out);
        }
        out
    }

    /// Text after the last newline: not a line yet.
    pub fn pending(&self) -> &str {
        &self.buffer
    }

    /// Non-command lines seen so far, trimmed, in order.
    pub fn prose(&self) -> &[String] {
        &self.prose
    }

    fn line(&mut self, line: &str, out: &mut Vec<Parsed>) {
        let trimmed = line.trim();
        let line = match trimmed.strip_prefix("```") {
            Some(after) => {
                let rest = after.trim_start_matches('`').trim();
                if rest.is_empty() || is_language_tag(rest) {
                    return;
                }
                rest
            }
            None => line,
        };
        match parse_line(line, self.count, &self.cfg) {
            Some(parsed) => {
                self.count += 1;
                out.push(parsed);
            }
            None if !trimmed.is_empty() => self.prose.push(trimmed.to_owned()),
            None => {}
        }
    }
}

/// `text`, `bash`, `rust-ignore`: a fence's language, not a command.
fn is_language_tag(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !VERBS.contains(&s.to_ascii_lowercase().as_str())
}

/// Parse a whole reply at once (tests feed whole replies).
#[cfg(test)]
pub(crate) fn parse_all(text: &str, cfg: &ParserConfig) -> Vec<Parsed> {
    let mut parser = LineParser::unchecked(cfg.clone());
    let mut out = parser.feed(text);
    out.extend(parser.flush());
    out
}
