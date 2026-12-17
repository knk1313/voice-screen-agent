//! 画面キャプチャのパイプライン。縮小、変化ゲート、フレームリング、キャプチャスレッド、
//! リプレイ用 grabber をまとめる。
//!
//! データは `ScreenGrabber -> downscale -> ChangeGate -> JPEG -> FrameRing` の順に流れる。
//! プラットフォーム側の `ScreenGrabber` とプランナー側の `FrameFeed` は
//! `vsa-types` の契約で、このクレートはその間をすべて担当する。セッション中ずっと動くため、
//! キャプチャスレッドは grab 用バッファ、縮小用バッファ、JPEG エンコーダ向けの RGB 作業
//! バッファを1つずつ持ち、毎回の grab で使い回す。残すフレームは JPEG のバイト列を
//! 新たに確保するが、画面が変化したときだけである。変化のないハートビートのフレームは
//! 直前の JPEG を共有する。実行と実行の間は、スレッドを低いレートでアイドルにできる
//! ([`Capturer::set_active`])。

mod capturer;
mod gate;
mod replay;
mod ring;
mod scale;

pub use capturer::{
    CaptureConfig, CaptureStats, Capturer, DEFAULT_JPEG_QUALITY, DEFAULT_MAX_EDGE, FocusAreaFn,
};
pub use gate::{ChangeGate, FocusArea, GateDecision};
pub use replay::ReplayGrabber;
pub use ring::FrameRing;
pub use scale::{downscale, encode_jpeg, visual_tokens};
