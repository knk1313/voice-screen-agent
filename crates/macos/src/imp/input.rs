//! `CGEvent` による入力の post。HID ストリーム(実際のポインタとキーボード)か、
//! 1つのプロセス(実際のポインタは動かない)に対して行う。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton, CGPreflightPostEventAccess, CGRequestPostEventAccess,
    CGScrollEventUnit,
};
use vsa_types::event::{InputBackend, InputError, OsEvent, PostTarget};
use vsa_types::geometry::GlobalPoint;
use vsa_types::key::{Key, Modifiers, MouseButton};

use super::layout::{TypingSource, stroke_for};
use crate::AGENT_TAG;
use crate::classify::{mouse_types, move_type};
use crate::keycodes::{Stroke, cg_flags, named_key_code, text_flags};
use crate::windows;

/// `kCGMouseEventWindowUnderMousePointer` と
/// `kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent`。
const FIELD_WINDOW_UNDER_POINTER: CGEventField = CGEventField(91);
const FIELD_WINDOW_THAT_CAN_HANDLE: CGEventField = CGEventField(92);

/// テキストイベントのたびに置く待ち時間。続けて post したテキストイベントを、
/// 落としたり並べ替えたりするアプリがあるため(リファレンスのバックエンドはチャンクごとに
/// 4 ms sleep する)。
const TEXT_PACE: Duration = Duration::from_millis(4);

/// イベントソース。CF オブジェクトはどのスレッドからでも retain と release ができる。
/// ソースを使うのは、それを所有するバックエンドだけで、一度に1つの呼び出しに限る
/// (`post` は `&mut self` を取る)。
struct Source(CFRetained<CGEventSource>);

// SAFETY: 型のドキュメントコメントを参照。`&mut` による排他的な使用であり、
// CGEventSource は参照カウントがスレッドセーフな CF オブジェクトである。
unsafe impl Send for Source {}

/// Quartz イベントによる [`InputBackend`]。post するものはすべて、
/// `kCGEventSourceUserData` に [`AGENT_TAG`] を持つ。
///
/// 入力したテキスト(`Unicode` イベント)は cmd、control、option を決して持たず、
/// イベントごとに数ミリ秒の間隔を置き、変換中の入力メソッドを迂回する。システム全体
/// (`PostTarget::Hid`)の場合: 最初のテキストイベントの前に、現在の ASCII 入力可能な
/// 入力ソースを選び、次のテキスト以外のイベントの前、[`CgEventBackend::settle`] の
/// 時点(コマンドが終わったら呼ぶ)、バックエンドが drop されるとき、そしてそれ以外は
/// 最後のテキストイベントの400 ms 後に自動で、ユーザーの入力ソースを選び直す。
/// 1つのプロセス(`PostTarget::Process`、Background モード)の場合は、ユーザーの
/// キーボードを決して切り替えない。アクティブな入力メソッドが変換してしまうテキストは、
/// 代わりに `InputError::Failed` で失敗する。切り替えはメインスレッドで実行されるので、
/// メインスレッドが [`crate::run_main_queue`] を回している間にバックエンドを drop する
/// こと。
pub struct CgEventBackend {
    source: Source,
    /// 押下中の各キーが押されたときのキー入力。レイアウトが途中で変わっても、同じ
    /// コードで離せるようにする。
    down: HashMap<String, Stroke>,
    /// 対象ごとに最後に送った点。位置を持たないボタンイベント用。
    last_point: HashMap<PostTarget, GlobalPoint>,
    buttons: HashSet<MouseButton>,
    /// 入力したテキストの前後での、入力ソースの切り替え。
    typing: TypingSource,
}

impl std::fmt::Debug for CgEventBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CgEventBackend")
            .field("held_keys", &self.down.len())
            .field("buttons", &self.buttons)
            .finish()
    }
}

impl CgEventBackend {
    /// Accessibility がないと [`InputError::Permission`] で失敗する。最初の拒否では、
    /// システムに、このアプリをシステム設定に一覧表示するよう依頼もする。
    ///
    /// 文字キーの入力には、メインスレッドで作ったキーボードレイアウトのテーブルが
    /// 必要になる。そこで [`crate::run_main_queue`](またはオーバーレイ)を回すこと。
    pub fn new() -> Result<Self, InputError> {
        if !CGPreflightPostEventAccess() {
            // アプリをシステム設定に登録し、プロンプトを表示する。
            let _ = CGRequestPostEventAccess();
            return Err(InputError::Permission(
                "grant Accessibility to this app (System Settings > Privacy & Security > \
                 Accessibility), then restart it"
                    .to_owned(),
            ));
        }
        // プライベート状態のソース。こちらのフラグは、ユーザーが押しているキーと
        // 決して混ざらず、user-data のタグもソースに設定する。
        let source = CGEventSource::new(CGEventSourceStateID::Private)
            .ok_or_else(|| InputError::Failed("cannot create an event source".to_owned()))?;
        CGEventSource::set_user_data(Some(&source), AGENT_TAG);
        // 実際のユーザー入力の直後でも、こちらのイベントを通す。
        CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
        Ok(Self {
            source: Source(source),
            down: HashMap::new(),
            last_point: HashMap::new(),
            buttons: HashSet::new(),
            typing: TypingSource::default(),
        })
    }

    fn point(&self, at: Option<GlobalPoint>, target: PostTarget) -> GlobalPoint {
        at.or_else(|| self.last_point.get(&target).copied())
            .or_else(super::cursor_position)
            .unwrap_or(GlobalPoint::new(0.0, 0.0))
    }

    fn deliver(&self, ev: &CGEvent, flags: u64, target: PostTarget) {
        CGEvent::set_flags(Some(ev), CGEventFlags(flags));
        CGEvent::set_integer_value_field(Some(ev), CGEventField::EventSourceUserData, AGENT_TAG);
        match target {
            PostTarget::Hid => CGEvent::post(CGEventTapLocation::HIDEventTap, Some(ev)),
            PostTarget::Process(pid) => CGEvent::post_to_pid(pid, Some(ev)),
        }
    }

    fn mouse(
        &mut self,
        etype: u32,
        button: u32,
        p: GlobalPoint,
        click_state: Option<u8>,
        flags: Modifiers,
        target: PostTarget,
    ) -> Result<(), InputError> {
        let ev = CGEvent::new_mouse_event(
            Some(&self.source.0),
            CGEventType(etype),
            CGPoint::new(p.x, p.y),
            CGMouseButton(button),
        )
        .ok_or_else(|| InputError::Failed("cannot create a mouse event".to_owned()))?;
        if let Some(n) = click_state {
            CGEvent::set_integer_value_field(
                Some(&ev),
                CGEventField::MouseEventClickState,
                i64::from(n.max(1)),
            );
        }
        if let PostTarget::Process(pid) = target {
            // プロセス宛てに post したイベントは、ウィンドウサーバーのヒットテストを
            // 通らない。ウィンドウ番号がないと、AppKit はイベントをルーティングできない。
            if let Some(wid) = windows::window_for(&super::on_screen_windows(), pid, p) {
                CGEvent::set_integer_value_field(
                    Some(&ev),
                    FIELD_WINDOW_UNDER_POINTER,
                    i64::from(wid),
                );
                CGEvent::set_integer_value_field(
                    Some(&ev),
                    FIELD_WINDOW_THAT_CAN_HANDLE,
                    i64::from(wid),
                );
            }
        }
        self.deliver(&ev, cg_flags(flags), target);
        self.last_point.insert(target, p);
        Ok(())
    }

    fn resolve(key: &Key) -> Result<Stroke, InputError> {
        if let Some(code) = named_key_code(key.name()) {
            return Ok(Stroke { code, flags: 0 });
        }
        let ch = key
            .character()
            .ok_or_else(|| InputError::UnavailableKey(key.name().to_owned()))?;
        stroke_for(ch)
            .map_err(InputError::Failed)?
            .ok_or_else(|| InputError::UnavailableKey(key.name().to_owned()))
    }

    fn key(
        &mut self,
        key: &Key,
        down: bool,
        flags: Modifiers,
        target: PostTarget,
    ) -> Result<(), InputError> {
        let stroke = match self.down.get(key.name()) {
            Some(s) => *s,
            None => Self::resolve(key)?,
        };
        let ev = CGEvent::new_keyboard_event(Some(&self.source.0), stroke.code, down)
            .ok_or_else(|| InputError::Failed("cannot create a key event".to_owned()))?;
        self.deliver(&ev, cg_flags(flags) | stroke.flags, target);
        if down {
            self.down.insert(key.name().to_owned(), stroke);
        } else {
            self.down.remove(key.name());
        }
        Ok(())
    }

    fn unicode(
        &mut self,
        text: &str,
        flags: Modifiers,
        target: PostTarget,
    ) -> Result<(), InputError> {
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.is_empty() {
            return Ok(());
        }
        // 変換中の入力メソッドは、テキストを仮名にしたり、未確定のまま残したりする。
        // 代わりに ASCII のソースを通して入力する。1つのプロセスに post する場合は、
        // ユーザーのキーボードを変えるより、拒否する。
        self.typing
            .before_text(target == PostTarget::Hid)
            .map_err(InputError::Failed)?;
        for down in [true, false] {
            let ev = CGEvent::new_keyboard_event(Some(&self.source.0), 0, down)
                .ok_or_else(|| InputError::Failed("cannot create a text event".to_owned()))?;
            // SAFETY: `units` は、ちょうど `units.len()` 個の UTF-16 単位を持つ生きた
            // バッファで、呼び出しはそれをイベントにコピーする。
            unsafe {
                CGEvent::keyboard_set_unicode_string(Some(&ev), units.len() as _, units.as_ptr());
            }
            self.deliver(&ev, text_flags(flags), target);
        }
        self.typing.after_text();
        std::thread::sleep(TEXT_PACE);
        Ok(())
    }

    /// コマンドの終わり。入力によって切り替わっていたら、ユーザーに入力ソースを返す
    /// (まだ向かっているテキストイベントがあるので、少し待ってから)。何も切り替わって
    /// いなければ軽い。切り替えは、モデルが考えている間や、確認を待っている間
    /// 続いてはならない。
    pub fn settle(&mut self) {
        // 失敗は `take_restore_failure` 向けに記録する。trait の `settle` には、
        // それを報告する手段がない。
        let _ = self.typing.restore();
    }

    fn scroll(
        &mut self,
        at: GlobalPoint,
        dx: i32,
        dy: i32,
        flags: Modifiers,
        target: PostTarget,
    ) -> Result<(), InputError> {
        let ev = CGEvent::new_scroll_wheel_event2(
            Some(&self.source.0),
            CGScrollEventUnit::Line,
            2,
            dy,
            dx,
            0,
        )
        .ok_or_else(|| InputError::Failed("cannot create a scroll event".to_owned()))?;
        CGEvent::set_location(Some(&ev), CGPoint::new(at.x, at.y));
        self.deliver(&ev, cg_flags(flags), target);
        self.last_point.insert(target, at);
        Ok(())
    }

    fn held_button(&self) -> Option<MouseButton> {
        [MouseButton::Left, MouseButton::Right, MouseButton::Middle]
            .into_iter()
            .find(|b| self.buttons.contains(b))
    }
}

impl InputBackend for CgEventBackend {
    fn name(&self) -> &str {
        "cgevent"
    }

    /// 入力したテキストの後で、入力ソースを元に戻す(固有メソッドの
    /// [`CgEventBackend::settle`])。
    fn settle(&mut self) {
        CgEventBackend::settle(self);
    }

    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
        if !matches!(event, OsEvent::Unicode { .. }) {
            let _ = self.typing.restore();
        }
        match event {
            OsEvent::Sleep { .. } => Err(InputError::Failed(
                "a pause is not an OS event; the executor sleeps".to_owned(),
            )),
            OsEvent::MouseMove { at, flags } => {
                let (etype, button) = move_type(self.held_button());
                self.mouse(etype, button, *at, None, *flags, target)
            }
            OsEvent::MouseDown {
                at,
                button,
                click_state,
                flags,
            } => {
                let (down, _, _, cg) = mouse_types(*button);
                let p = self.point(*at, target);
                self.mouse(down, cg, p, Some(*click_state), *flags, target)?;
                self.buttons.insert(*button);
                Ok(())
            }
            OsEvent::MouseUp {
                at,
                button,
                click_state,
                flags,
            } => {
                let (_, up, _, cg) = mouse_types(*button);
                let p = self.point(*at, target);
                self.buttons.remove(button);
                self.mouse(up, cg, p, Some(*click_state), *flags, target)
            }
            OsEvent::MouseDrag { at, button, flags } => {
                let (_, _, drag, cg) = mouse_types(*button);
                self.mouse(drag, cg, *at, None, *flags, target)
            }
            OsEvent::KeyDown { key, flags } => self.key(key, true, *flags, target),
            OsEvent::KeyUp { key, flags } => self.key(key, false, *flags, target),
            OsEvent::Scroll { at, dx, dy, flags } => self.scroll(*at, *dx, *dy, *flags, target),
            OsEvent::Unicode { text, flags } => self.unicode(text, *flags, target),
        }
    }
}

impl Drop for CgEventBackend {
    fn drop(&mut self) {
        let _ = self.typing.restore();
    }
}
