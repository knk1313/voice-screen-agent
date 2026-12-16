//! vsa-brain: プランナーのループ。
//!
//! ターンごとに、brain は最新の画面フレームを取り、自分の状態から
//! システムプロンプト 1 つとユーザーメッセージ 1 つを組み直し（チャット履歴はない）、
//! プランナーモデルをストリームし、モデルがまだ書いている間に、完結した
//! 行をすべてコマンドにする。各コマンドは、すぐに（ストリームと並行して）
//! 安全評価を受け、そのあと 1 つのディスパッチャを通って、厳密に順番どおり
//! 実行される。操作したターンのあと、brain は画面が反応するのを待ち、
//! もう一度計画する。実行が終わる前に、`done` は判定モデルが確かめる。
//!
//! プランナーの外にあるもの（モデル、キャプチャ、実行、安全、表示、ログ）は、
//! すべて [`BrainDeps`] のトレイトオブジェクトとして届く。
//! `docs/design/turn-loop.md` を参照。
//!
//! フロントエンドが呼ぶのは、[`Brain::run`]（プランナーへのタスク）、
//! [`Brain::run_instant`] / [`Brain::run_request`]（"scroll down" のような
//! 即時コマンドで、モデルは呼ばない）、[`run_voice`]（音声パイプラインの
//! イベントを [`VoiceRouter`] で振り分ける）。ログのイベントは
//! [`log::kinds`] で名づける。[`RunSummary`] は、それらから実行を読み戻す。
//! [`status_text`] は、コマンドの結果を表す唯一の言い回し。

mod brain;
mod chain;
mod config;
mod decide;
mod dispatch;
mod inbox;
mod inspect;
pub mod log;
mod progress;
pub mod prompt;
mod repeat;
mod result;
mod retype;
mod run;
mod summary;
pub mod tasks;
mod timing;
mod turn;
mod util;
mod voice;

pub use brain::Brain;
pub use config::{
    BrainConfig, BrainDeps, CanActFn, CursorFn, FocusFn, FrontmostAppFn, LoopCheck, ReceiverFn,
};
pub use dispatch::status_text;
pub use inbox::Inbox;
pub use log::{JsonlLog, RunSummary, read_log};
pub use prompt::{Earlier, EarlierEnd};
pub use result::{RunResult, RunStatus};
pub use summary::RunStats;
pub use tasks::{Task, TaskStatus, TaskStore};
pub use timing::{ActionTiming, fit_columns, timing_table};
pub use voice::{MAX_QUEUED, VoiceNotice, VoiceRouter, VoiceStep, run_voice};
pub use vsa_grammar::instant::LastScroll;

#[cfg(test)]
mod tests;
