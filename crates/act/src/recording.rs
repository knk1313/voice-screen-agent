//! 何も送出せず、受け取ったものをすべて覚える入力バックエンド。

use std::sync::{Arc, Mutex, MutexGuard};

use vsa_types::{InputBackend, InputError, OsEvent, PostTarget};

#[derive(Default)]
struct State {
    posted: Vec<(OsEvent, PostTarget)>,
    /// `(失敗させる投稿数, メッセージ)`。一度だけ発火する。
    fail: Option<(usize, String)>,
    /// [`InputBackend::settle`] が呼ばれた回数。
    settles: usize,
}

/// 投稿を頼まれたイベントを記録する。clone は同じログを共有するので、
/// テストは clone を executor に渡し、手元の clone で中身を確かめられる。
#[derive(Clone, Default)]
pub struct RecordingBackend {
    state: Arc<Mutex<State>>,
}

impl RecordingBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// `n` 番目（0 始まり、記録済みイベント数で数える）になるはずの投稿を、
    /// 一度だけ `InputError::Failed(message)` で失敗させる。以降の投稿は再び
    /// 成功するので、テストは失敗後の executor の振る舞いを確かめられる。
    pub fn fail_at(self, n: usize, message: &str) -> Self {
        self.lock().fail = Some((n, message.to_owned()));
        self
    }

    /// これまでに投稿したすべてのイベント。投稿順。
    pub fn posted(&self) -> Vec<OsEvent> {
        self.lock().posted.iter().map(|(e, _)| e.clone()).collect()
    }

    /// 投稿先のターゲットを付けた、すべてのイベント。
    pub fn posted_with_targets(&self) -> Vec<(OsEvent, PostTarget)> {
        self.lock().posted.clone()
    }

    /// バックエンドが settle された回数（コマンドの終わりごとに 1 回）。
    pub fn settles(&self) -> usize {
        self.lock().settles
    }

    /// 記録した内容を消す。
    pub fn clear(&self) {
        self.lock().posted.clear();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl InputBackend for RecordingBackend {
    fn name(&self) -> &str {
        "recording"
    }

    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
        let mut state = self.lock();
        let due = state
            .fail
            .as_ref()
            .is_some_and(|(n, _)| *n == state.posted.len());
        if due && let Some((_, message)) = state.fail.take() {
            return Err(InputError::Failed(message));
        }
        state.posted.push((event.clone(), target));
        Ok(())
    }

    fn settle(&mut self) {
        self.lock().settles += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_the_log() {
        let mut a = RecordingBackend::new();
        let b = a.clone();
        assert!(a.post(&OsEvent::Sleep { ms: 1 }, PostTarget::Hid).is_ok());
        assert_eq!(b.posted(), vec![OsEvent::Sleep { ms: 1 }]);
        assert_eq!(
            b.posted_with_targets(),
            vec![(OsEvent::Sleep { ms: 1 }, PostTarget::Hid)]
        );
        b.clear();
        assert!(a.posted().is_empty());
    }

    #[test]
    fn injected_failure_fires_once() {
        let mut a = RecordingBackend::new().fail_at(1, "boom");
        let ev = OsEvent::Sleep { ms: 1 };
        assert!(a.post(&ev, PostTarget::Hid).is_ok());
        assert!(matches!(
            a.post(&ev, PostTarget::Hid),
            Err(InputError::Failed(m)) if m == "boom"
        ));
        assert!(a.post(&ev, PostTarget::Hid).is_ok());
        assert_eq!(a.posted().len(), 2);
    }
}
