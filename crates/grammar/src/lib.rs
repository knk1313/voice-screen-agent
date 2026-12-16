//! 行コマンドの文法。プランナーが書いたものをパースし、キーに名前を付け、
//! 正規の行を出力し、即時（モデルなし）のコマンドに一致させる。
//!
//! 1 行に 1 コマンド。[`parse_line`] は、1 行を検証済みの
//! [`vsa_types::Command`]（またはモデルが対処できる理由付きの却下）にする。
//! ストリームで届く返信には [`LineParser`] が同じことを行う。パースすると
//! 同じコマンドに戻る正規の行は `Command` の `Display`（`vsa-types` にある）で、
//! どのクレートも同じ行を出力する。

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

/// 設定からパーサーを作れなかった。
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GrammarError {
    /// `Norm1000` は、モデルのグリッドをピクセルに変換するので、フレームサイズが
    /// 必須になる。それがないと、グリッドの数値がピクセルとして画面に届いてしまう。
    #[error("the norm1000 coordinate space needs the frame width and height")]
    Norm1000NeedsSize,
}

#[cfg(test)]
mod tests;
