//! 複数のクレートで共有する上限。生産側と消費側がずれないようにする。

/// ラベルの最大長（`point X Y "label"`、オーバーレイのラベル、ラベル内の
/// 要素名）。文字数。
pub const MAX_LABEL_CHARS: usize = 40;

/// 要素テーブルが持つ要素の最大数と、プランナーのコンテキストに
/// 載せる要素行の最大数。
pub const MAX_TABLE_ELEMENTS: usize = 150;

/// 要素テーブルが既定で持つ要素の数。毎ターン送る文脈を小さく保つため、
/// [`MAX_TABLE_ELEMENTS`] よりずっと小さい（`VSA_MAX_ELEMENTS` で変える）。
pub const DEFAULT_TABLE_ELEMENTS: usize = 40;

/// スクロール 1 行単位あたりのスクリーンショットのピクセル数。コマンドの
/// スクロール量はピクセルで、OS は行でスクロールする。
pub const SCROLL_PX_PER_LINE: i32 = 40;

/// `type` コマンド 1 つが運べるテキストの最大長（文字数）。
pub const MAX_TYPE_CHARS: usize = 2000;
