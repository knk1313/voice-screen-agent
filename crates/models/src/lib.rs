//! モデルと通信するものすべて: planner の provider、判定用のバックエンド、
//! speech-to-text。いずれも `vendor:model` という spec 文字列から作る。
//!
//! モデルの切り替えは文字列1つの変更で済み、この crate の外にはベンダー名を
//! 知っているものがない。入口は [`provider`]、[`decider`]、[`stt`]。
//!
//! 公開するのは、3つのファクトリ、[`ModelConfig`]、ヘルパーの [`required_key_env`]、
//! [`key_envs`]、[`default_decider_for`]、[`is_fake_spec`](ベンダーに関する知識は
//! すべてここに置く)、デフォルトの planner、[`LocalDecider`]、そして fake 群である。
//!
//! 座標空間: 各 provider は、モデルファミリーのデフォルトを
//! `Provider::coordinate_space` で報告する。これはあくまでデフォルトで、呼び出し側は
//! 上書きできる(brain には `BrainConfig.coordinate_space` がある)。
//!
//! 安全上の性質:
//! - API キーは呼び出しの時点で環境から読み、構造体には保存せず、出力もせず、
//!   エラーメッセージからは(`sk-...` 形式のトークンすべてとともに)スクラブする。
//! - ストリームはテキストが届いたそばから返す。返信全体をバッファすることはない。
//! - [`ModelConfig`] ごとに HTTP クライアントを1つ持ち(clone は共有する)、
//!   リダイレクトは無効にする。これにより、キーがリダイレクトで別のホストへ
//!   渡ることはない。
//! - リモートの入力に応じて大きくなるバッファはすべて上限を設ける: SSE の行、
//!   返信のサイズ、エラーのボディ、コマンドの出力。
//! - 正常な終了以外の理由(トークン上限、コンテンツフィルタ、拒否など)で止まった
//!   返信は、`ModelError::Truncated` で終わる。
//! - [`FakeProvider`]、[`FakeDecider`]、[`FakeStt`] により、ほかのすべての crate を
//!   オフラインでテストできる。

mod anthropic;
mod config;
mod fake;
mod http;
mod local;
mod openai_compat;
mod redact;
mod spec;
mod sse;
mod structured;
mod stt;
mod wav;

#[cfg(test)]
mod http_tests;
#[cfg(test)]
mod testutil;

pub use config::ModelConfig;
pub use fake::{FakeDecider, FakeProvider, FakeReply};
pub use local::LocalDecider;
pub use spec::{
    DEFAULT_PROVIDER, decider, default_decider_for, is_fake_spec, key_envs, provider,
    required_key_env, stt,
};
pub use stt::FakeStt;
