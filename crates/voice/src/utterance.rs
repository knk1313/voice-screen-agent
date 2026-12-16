//! VAD とその利用側が共有する発話バッファ。

use std::sync::{Arc, PoisonError, RwLock};

/// 1つの発話の音声の、読み取り専用のビュー。ビューを取った時点の状態を指す。
///
/// VAD は発話ごとに、1つの伸びていくバッファにすべてのチャンクを追記する。ビューは
/// そのバッファと、イベントの時点での長さの組である。そのため、`Speech` イベントを
/// 作るコストは、ここまでの発話全体のコピーではなく、`Arc` の clone で済む。
/// ビューが指すサンプルは変化しない(バッファは追記専用で、新しい発話は新しい
/// バッファを使う)。したがって、ビューは有効なままで、clone やタスク間の送信も
/// 軽い。サンプルをコピーして取り出すのは、[`Utterance::to_vec`] で、利用側が本当に
/// サンプルを必要とするとき(speech-to-text の呼び出しなど)だけにする。
#[derive(Clone, Debug, Default)]
pub struct Utterance {
    buf: Arc<RwLock<Vec<i16>>>,
    len: usize,
}

impl Utterance {
    pub(crate) fn from_shared(buf: Arc<RwLock<Vec<i16>>>, len: usize) -> Self {
        Self { buf, len }
    }

    /// サンプルから、独立した発話を作る(主にテストとツール用)。
    pub fn from_samples(samples: Vec<i16>) -> Self {
        let len = samples.len();
        Self {
            buf: Arc::new(RwLock::new(samples)),
            len,
        }
    }

    /// このビューのサンプル数。
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// このビューのサンプルをコピーして取り出す。
    pub fn to_vec(&self) -> Vec<i16> {
        let guard = self.buf.read().unwrap_or_else(PoisonError::into_inner);
        guard
            .get(..self.len)
            .map(<[i16]>::to_vec)
            .unwrap_or_default()
    }

    /// サンプルをコピーせずに、`f` を実行する。`f` の実行中はバッファを read ロック
    /// するので、短く保つこと。
    pub fn with_samples<R>(&self, f: impl FnOnce(&[i16]) -> R) -> R {
        let guard = self.buf.read().unwrap_or_else(PoisonError::into_inner);
        f(guard.get(..self.len).unwrap_or(&[]))
    }

    /// 2つのビューが同じバッファを読んでいるとき true。
    pub fn shares_buffer_with(&self, other: &Utterance) -> bool {
        Arc::ptr_eq(&self.buf, &other.buf)
    }
}
