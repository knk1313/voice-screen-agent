//! キャプチャした画面フレームと、2 つのキャプチャの契約。
//!
//! [`ScreenGrabber`] はプラットフォーム側（いま画像を 1 枚取る）。[`FrameFeed`] は
//! プランナーが読むもので、保持したフレームの短い履歴を、待機つきで提供する。
//! `vsa-capture` はこの 2 つの間に入る（変化の gate、JPEG エンコード、リングバッファ）。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;

use crate::geometry::Rect;

/// キャプチャした領域が、グローバルな画面座標のどこにあるか（ポイント、Y は下向き）。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayGeometry {
    pub display_id: u32,
    pub origin_x: f64,
    pub origin_y: f64,
    pub width_pt: f64,
    pub height_pt: f64,
    /// 1 ポイントあたりのバッキングピクセル数（Retina は 2）。
    pub scale: f64,
}

/// 圧縮していない 1 回の取得結果。RGBA8 を隙間なく詰め、行優先で、パディングなし。
#[derive(Clone, Debug)]
pub struct RawImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// 保持した、縮小済みで JPEG エンコードしたフレーム 1 枚。
#[derive(Clone, Debug)]
pub struct Frame {
    pub jpeg: Bytes,
    /// モデルが見るスクリーンショットのピクセル空間。
    pub width: u32,
    pub height: u32,
    /// キャプチャ時点のセッション時計の秒数。
    pub t: f64,
    /// フィードごとに、厳密に増加する。
    pub seq: u64,
    pub display: Option<DisplayGeometry>,
    /// フレームが変化の gate を通ったとき true（false は heartbeat だけ）。
    pub changed: bool,
    /// 直前に保持したフレームに対する変化のスコア（0..255）。
    pub diff: f32,
    /// 変化した部分の外接矩形。gate が分かる場合。
    pub changed_rect: Option<Rect>,
    /// 操作中のアプリのウィンドウの中が変わったとき true。その上に浮いているほかのアプリの
    /// 小さなウィンドウと、ウィンドウの外の動きは数えない。範囲がわからなければ `changed` と
    /// 同じ。操作のあとの待ち、落ち着いたか、焦点が移ったかの判断だけに使う。
    pub changed_in_focus: bool,
    /// 自由形式のメモ。例: "inspect 10,20 200x100"。
    pub label: String,
}

pub type SharedFrame = Arc<Frame>;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("screen capture is not permitted: {0}")]
    Permission(String),
    #[error("no display to capture: {0}")]
    NoDisplay(String),
    #[error("capture failed: {0}")]
    Failed(String),
}

impl RawImage {
    /// 空の画像。[`ScreenGrabber::grab_into`] に渡す、再利用可能なバッファとして使う。
    pub fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            rgba: Vec::new(),
        }
    }
}

/// プラットフォームの画面キャプチャ。1 回の呼び出しで画像を 1 枚返し、
/// 長辺が `max_edge` 以下になるよう縮小済み（拡大はしない。
/// [`crate::geometry::fit_size`] を参照）。専用のスレッドから呼ぶので、
/// ブロックしてよい。
pub trait ScreenGrabber: Send {
    fn name(&self) -> &str;
    fn display(&self) -> DisplayGeometry;
    /// `out` に取得し、そのサイズとピクセルを置き換える。呼び出し側は、セッション全体で
    /// バッファを 1 つだけ持つので、実装は新しい `Vec` を作らず、`out.rgba` の
    /// 確保済み領域を再利用する（`clear` してから埋める）。エラー時の `out` は
    /// 未規定で、使ってはならない。
    fn grab_into(&mut self, max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError>;
}

/// プランナーから見た画面。
#[async_trait]
pub trait FrameFeed: Send + Sync {
    /// 保持している最新のフレーム。
    fn newest(&self) -> Option<SharedFrame>;
    /// 最新の保持フレームを最大 `n` 枚、古い順に返す。
    fn latest(&self, n: usize) -> Vec<SharedFrame>;
    /// 最新のフレームと画面がまだ一致していると最後に確認したセッション時刻
    /// （gate が捨てた取得分）。不明なら `None`。
    fn verified_t(&self) -> Option<f64>;
    /// 最初のフレーム。`timeout` まで待つ。
    async fn wait_first(&self, timeout: Duration) -> Option<SharedFrame>;
    /// `changed` が付き、キャプチャ時刻が `t` より後の、最初に保持したフレーム。
    async fn wait_change_after(&self, t: f64, timeout: Duration) -> Option<SharedFrame>;
    /// キャプチャが失敗している間の、直近のキャプチャエラー。取得が再び
    /// 成功したら `None`（フィードが判別できない場合も `None`）。これにより、
    /// プランナーは古い画面に基づく操作を拒める。
    fn last_error(&self) -> Option<String> {
        None
    }
}
