//! 入力したテキストが、アクティブな入力メソッドを迂回すべきとき。
//!
//! テキストは、Unicode 文字列を持つキーイベントとして post する。入力メソッドが
//! 変換中の状態(日本語、中国語、韓国語など)でアクティブだと、アプリはそのイベントを
//! 入力メソッドに渡し、入力メソッドは "hello" を仮名に変えたり、未確定の変換のまま
//! 残したりすることがある。そのため入力する前に、CGEvent バックエンドは、現在の
//! ASCII 入力可能な入力ソースを選び、入力後にユーザーの入力ソースを戻す。このモジュールは
//! プラットフォーム非依存の判断を持つ。

use std::sync::atomic::{AtomicBool, Ordering};

/// ユーザーの入力ソースを選び直すことに失敗したときに立てる。
static RESTORE_FAILED: AtomicBool = AtomicBool::new(false);

/// ユーザーの入力ソースを返すのに失敗したことを記録する(バックエンドは出力できない
/// ので、CLI が [`take_restore_failure`] でこれを読む)。
pub(crate) fn note_restore_failure() {
    RESTORE_FAILED.store(true, Ordering::SeqCst);
}

/// 前回の呼び出し以降に、入力したテキストの後でユーザーの入力ソースを返すのに失敗
/// したか(キーボードが ASCII レイアウトのままかもしれない)。
pub fn take_restore_failure() -> bool {
    RESTORE_FAILED.swap(false, Ordering::SeqCst)
}

/// `kTISTypeKeyboardLayout`: 普通のキーボードレイアウト(入力メソッドではない)。
pub const KEYBOARD_LAYOUT_TYPE: &str = "TISTypeKeyboardLayout";

/// 判断に必要な、テキスト入力ソースの部分。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceInfo {
    /// `kTISPropertyInputSourceID`。
    pub id: String,
    /// `kTISPropertyInputSourceType`。
    pub kind: String,
    /// `kTISPropertyInputSourceIsASCIICapable`。
    pub ascii_capable: bool,
}

/// `current` が入力したテキストを変換しうる状態で、`ascii` が切り替え先の別の
/// ソースであれば true。入力メソッドや入力モードはすべて対象になる(全角やローマ字
/// モードのような ASCII 入力可能なものでも)。普通のキーボードレイアウトは、その文字が
/// 何であれ(ロシア語、ギリシャ語、ヘブライ語など)、テキストをそのまま通す。post する
/// イベントは自前の Unicode 文字列を持ち、レイアウトにはそれを受け取る入力メソッドが
/// ないため。
pub fn needs_ascii_switch(current: &SourceInfo, ascii: &SourceInfo) -> bool {
    let plain = current.kind == KEYBOARD_LAYOUT_TYPE;
    !plain && current.id != ascii.id
}

/// テキストが ASCII の入力ソースを通っている間の、ユーザーの入力ソースと、それを返す
/// タイミング。保存するソースについてジェネリックなので、TIS なしでルールをテストできる。
///
/// 切り替えは、コマンドより長く続いてはならない。バックエンドは、次のテキスト以外の
/// イベントの前、コマンドの終了時(`settle`)、drop されるとき、そして呼び出し側が
/// 要らないバックストップとして、短いアイドル時間の間何も入力されなかったときに、
/// ソースを返す。
#[derive(Debug)]
pub struct SwitchSlot<S> {
    saved: Option<S>,
    /// テキストイベントのたびに加算する。アイドル時の復元は、その復元が予約されて
    /// から変化していない場合にだけ実行する。
    generation: u64,
}

impl<S> Default for SwitchSlot<S> {
    fn default() -> Self {
        Self {
            saved: None,
            generation: 0,
        }
    }
}

impl<S> SwitchSlot<S> {
    /// こちらの都合で ASCII のソースが選ばれている間は true。
    pub fn is_switched(&self) -> bool {
        self.saved.is_some()
    }

    /// 選び直すソースを覚えておく(切り替えが起きた後)。
    pub fn switched(&mut self, saved: S) {
        self.saved = Some(saved);
    }

    /// テキストイベントを post した。アイドル時の復元が実行されるために、まだ見える
    /// 必要がある世代を返す。
    pub fn typed(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// ソースを今すぐ(1回だけ)返す。
    pub fn take(&mut self) -> Option<S> {
        self.saved.take()
    }

    /// `generation` を渡した後に何も入力されていない場合にだけ、ソースを返す。
    pub fn take_if_idle(&mut self, generation: u64) -> Option<S> {
        if self.generation == generation {
            self.saved.take()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_restore_is_reported_once() {
        assert!(!take_restore_failure());
        note_restore_failure();
        assert!(take_restore_failure());
        assert!(!take_restore_failure());
    }

    #[test]
    fn idle_restore_waits_for_typing_to_stop() {
        let mut slot = SwitchSlot::<&str>::default();
        assert!(!slot.is_switched());
        slot.switched("kotoeri");
        let first = slot.typed();
        let second = slot.typed();
        // 最初のイベントの後に予約された復元は、さらに入力が続いているのを見つける。
        assert_eq!(slot.take_if_idle(first), None);
        assert!(slot.is_switched());
        assert_eq!(slot.take_if_idle(second), Some("kotoeri"));
        assert!(!slot.is_switched());
    }

    #[test]
    fn the_source_is_given_back_exactly_once() {
        let mut slot = SwitchSlot::<&str>::default();
        slot.switched("kotoeri");
        let g = slot.typed();
        assert_eq!(slot.take(), Some("kotoeri"));
        assert_eq!(slot.take(), None);
        assert_eq!(slot.take_if_idle(g), None);
    }

    fn src(id: &str, kind: &str, ascii: bool) -> SourceInfo {
        SourceInfo {
            id: id.to_owned(),
            kind: kind.to_owned(),
            ascii_capable: ascii,
        }
    }

    #[test]
    fn composing_input_methods_switch_to_ascii_and_plain_layouts_do_not() {
        let abc = src("com.apple.keylayout.ABC", KEYBOARD_LAYOUT_TYPE, true);
        let hiragana = src(
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese",
            "TISTypeKeyboardInputMode",
            false,
        );
        let romaji = src(
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Roman",
            "TISTypeKeyboardInputMode",
            true,
        );
        let russian = src("com.apple.keylayout.Russian", KEYBOARD_LAYOUT_TYPE, false);
        assert!(needs_ascii_switch(&hiragana, &abc));
        assert!(needs_ascii_switch(&romaji, &abc));
        // ASCII 入力可能でない普通のレイアウトは、何も変換しない。
        assert!(!needs_ascii_switch(&russian, &abc));
        // すでに普通のものであるか、切り替える先が他にない。
        assert!(!needs_ascii_switch(&abc, &abc));
        assert!(!needs_ascii_switch(
            &src("com.apple.keylayout.French", KEYBOARD_LAYOUT_TYPE, true),
            &abc
        ));
        assert!(!needs_ascii_switch(&romaji, &romaji));
    }
}
