//! アクセシビリティの要素テーブル。
//!
//! エージェントが 1 つの対象アプリの中で作業するとき、プラットフォームは
//! そのアプリのアクセシビリティツリーを読み、番号付きのテーブルにする。
//! プランナーはこれをスクリーンショットと一緒に受け取り、ピクセルを推測する
//! 代わりに、id（`press #12`）で要素を操作できる。テーブルのテキストは
//! アプリから来るので、信頼しない。

use std::sync::Arc;

use async_trait::async_trait;

use crate::frame::Frame;
use crate::geometry::Rect;

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    /// 1 始まりの id。テーブルの中で一意。
    pub id: u32,
    /// プラットフォームの role。例: "AXButton"。
    pub role: String,
    /// 人が読んで分かる最良の名前（title、label、placeholder）。なければ `None`。
    pub name: Option<String>,
    pub value: Option<String>,
    pub enabled: bool,
    /// このテーブルが属するフレームのピクセルで表す。
    pub rect: Rect,
    /// 最前面(フォーカス中)のウィンドウの中にある。表には、同じアプリのほかのウィンドウの要素も
    /// 載る。
    pub front: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ElementTable {
    /// この読み取りを、ログ上で識別する。
    pub table_id: u64,
    /// このテーブルを読んだ対象のフレーム。
    pub frame_seq: u64,
    pub width: u32,
    pub height: u32,
    /// 操作できて有効な要素を先頭に置く。
    pub elements: Vec<Element>,
    /// アプリの要素が、テーブルに載せた数より多いとき true。
    pub truncated: bool,
    /// キーボードの焦点を持つ要素の id。テーブルに載っていなければ `None`。
    pub focused: Option<u32>,
}

impl ElementTable {
    pub fn get(&self, id: u32) -> Option<&Element> {
        self.elements.iter().find(|e| e.id == id)
    }

    pub fn fits(&self, frame: &Frame) -> bool {
        self.width == frame.width && self.height == frame.height
    }
}

/// 要素テーブルを読む。セキュア（パスワード）フィールドと、その下にあるものは
/// 読まず、一覧にも載せない。
#[async_trait]
pub trait ElementSource: Send + Sync {
    /// このフレームのテーブル。対象アプリがない、読み取りに失敗した、
    /// フレームのサイズと合わないときは `None`。
    async fn table_for(&self, frame: &Frame) -> Option<Arc<ElementTable>>;
    /// すでに読んだ最新のテーブル。ツリーはたどらない。要素コマンドが
    /// 照合するテーブルを、置き換えずに見たいときに使う。
    fn latest(&self) -> Option<Arc<ElementTable>> {
        None
    }
}
