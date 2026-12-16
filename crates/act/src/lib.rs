//! コマンドを OS の入力イベントに変換し、そのイベントを実行する。
//!
//! * [`plan_events`] は純粋関数。[`vsa_types::Command`] を [`vsa_types::OsEvent`]
//!   の列に変える。そのため dry-run は、実際の実行が送出するものと同じイベントを見せる。
//! * [`RecordingBackend`] は、投稿を頼まれたものを覚えるだけの入力バックエンド。
//! * [`EventExecutor`] は dry-run と Drive モードのコマンドシンク。

mod executor;
mod plan;
mod recording;

pub use executor::EventExecutor;
pub use plan::{PlanError, SCROLL_PX_PER_LINE, plan_events, release_all_events};
pub use recording::RecordingBackend;
