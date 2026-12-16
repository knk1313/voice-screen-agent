//! ストリーミング。モデルのテキストの断片から、完結した行を取り出す。

use vsa_types::{CoordinateSpace, Parsed};

use crate::GrammarError;
use crate::parse::{ParserConfig, VERBS, parse_line};

/// ストリームのテキストを受け取り、改行が届いたらすぐに各コマンドを返す。
///
/// コマンドでない行は [`prose`](Self::prose) に残す。コードフェンスは
/// 読み飛ばす（開きフェンスの言語タグは無視する）。1 行のコマンドを
/// 囲んでいるフェンスからも、コマンドは取り出す。
#[derive(Debug)]
pub struct LineParser {
    cfg: ParserConfig,
    buffer: String,
    count: usize,
    prose: Vec<String>,
}

impl LineParser {
    /// 設定が `Norm1000` を求めているのにフレームサイズがないと失敗する。
    pub fn new(cfg: ParserConfig) -> Result<Self, GrammarError> {
        if cfg.space == CoordinateSpace::Norm1000 && cfg.frame_size().is_none() {
            return Err(GrammarError::Norm1000NeedsSize);
        }
        Ok(Self::unchecked(cfg))
    }

    /// サイズの検査をしない場合。不正な設定は、サイズが必要な行を却下する。
    fn unchecked(cfg: ParserConfig) -> Self {
        Self {
            cfg,
            buffer: String::new(),
            count: 0,
            prose: Vec::new(),
        }
    }

    /// テキストを追加する。その中の改行で完結したコマンドを返す。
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

    /// 終わっていない末尾を 1 行としてパースする（ストリームが終わった）。
    pub fn flush(&mut self) -> Vec<Parsed> {
        let tail = std::mem::take(&mut self.buffer);
        let mut out = Vec::new();
        if !tail.trim().is_empty() {
            self.line(&tail, &mut out);
        }
        out
    }

    /// 最後の改行より後のテキスト。まだ行になっていない。
    pub fn pending(&self) -> &str {
        &self.buffer
    }

    /// ここまでに見たコマンドでない行。前後の空白は除き、順番どおり。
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

/// `text`、`bash`、`rust-ignore`。フェンスの言語であって、コマンドではない。
fn is_language_tag(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !VERBS.contains(&s.to_ascii_lowercase().as_str())
}

/// 返信全体を一度にパースする（テストは返信全体を渡す）。
#[cfg(test)]
pub(crate) fn parse_all(text: &str, cfg: &ParserConfig) -> Vec<Parsed> {
    let mut parser = LineParser::unchecked(cfg.clone());
    let mut out = parser.feed(text);
    out.extend(parser.flush());
    out
}
