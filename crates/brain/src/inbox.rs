//! 実行の進行中に届く、final の書き起こし。

use tokio::sync::mpsc;

/// brain が読むのを待てる書き起こしの数。
pub(crate) const INBOX_CAP: usize = 32;

/// final の書き起こし（ユーザーが言ったこと）を、実行中の brain に入れる。
/// 次のターンのコンテキストに現れる。実行が途中までの書き起こしから
/// 始まっていたときは、異なる最初の final が、タスクを置き換える。
#[derive(Clone, Debug)]
pub struct Inbox {
    tx: mpsc::Sender<String>,
}

impl Inbox {
    pub(crate) fn new(tx: mpsc::Sender<String>) -> Self {
        Self { tx }
    }

    /// brain がすでにいない、または 32 件の書き起こしがすでに待っているときは false
    /// （書き起こしは捨てる。inbox は上限つき）。
    pub fn push(&self, text: impl Into<String>) -> bool {
        self.tx.try_send(text.into()).is_ok()
    }
}
