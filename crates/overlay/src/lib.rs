//! vsa-overlay: クリックを透過する小さな画面上オーバーレイ。エージェントがこれから操作する
//! 場所(ラベル付きのマーカー)、短い状態行、直近の `say` のテキスト、Guide モード用の
//! インク(円、矢印、ハイライト)を表示する。
//!
//! [`overlay`] は組を返す。[`OverlayHandle`] は [`vsa_types::Presenter`] で、どのスレッド
//! からでも呼べる(メッセージをキューに積み、メインスレッドを起こす)。もう一方の
//! [`OverlayApp`] は `run` をメインスレッドで呼ぶ必要があり、AppKit を所有する。
//!
//! 描画モデル(`scene`)、画面のジオメトリ(`screens`)、レイアウト(`layout`)、ループの
//! タイミング(`schedule`)はプラットフォーム非依存の非公開モジュールで、macOS 側は
//! 描画だけを行う。

mod handle;
// 大半は macOS のレンダラだけが使う。それ以外のプラットフォームでも、
// ビルドとユニットテストは行う。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod layout;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod scene;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod schedule;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod screens;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

pub use handle::OverlayHandle;
#[cfg(target_os = "macos")]
pub use imp::{OverlayApp, overlay};
#[cfg(not(target_os = "macos"))]
pub use stub::{OverlayApp, overlay};

/// オーバーレイを起動または実行できない理由。
#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("the on-screen overlay is only available on macOS")]
    Unsupported,
    #[error("OverlayApp::run must be called on the main thread")]
    NotMainThread,
}
