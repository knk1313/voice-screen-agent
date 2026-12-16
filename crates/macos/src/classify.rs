//! Quartz のイベント型の番号と、入力 tap とイベント post が使う純粋な分類。FFI は
//! なく、番号は `CGEventType` の値である。

use vsa_types::control::{InputDetail, InputKind, ObservedInput};
use vsa_types::key::MouseButton;

use crate::AGENT_TAG;
use crate::keycodes::{ESCAPE_KEY_CODE, NAMED_CODES};

/// `CGEventType` の生の値。
pub mod event_type {
    pub const LEFT_MOUSE_DOWN: u32 = 1;
    pub const LEFT_MOUSE_UP: u32 = 2;
    pub const RIGHT_MOUSE_DOWN: u32 = 3;
    pub const RIGHT_MOUSE_UP: u32 = 4;
    pub const MOUSE_MOVED: u32 = 5;
    pub const LEFT_MOUSE_DRAGGED: u32 = 6;
    pub const RIGHT_MOUSE_DRAGGED: u32 = 7;
    pub const KEY_DOWN: u32 = 10;
    #[cfg(test)]
    pub const KEY_UP: u32 = 11;
    pub const SCROLL_WHEEL: u32 = 22;
    pub const OTHER_MOUSE_DOWN: u32 = 25;
    pub const OTHER_MOUSE_UP: u32 = 26;
    pub const OTHER_MOUSE_DRAGGED: u32 = 27;
    pub const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    pub const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
}

/// `CGMouseButton` の生の値。
pub mod cg_button {
    pub const LEFT: u32 = 0;
    pub const RIGHT: u32 = 1;
    pub const CENTER: u32 = 2;
}

/// listen-only の tap が要求するイベント型。
const TAPPED: &[u32] = &[
    event_type::KEY_DOWN,
    event_type::LEFT_MOUSE_DOWN,
    event_type::RIGHT_MOUSE_DOWN,
    event_type::OTHER_MOUSE_DOWN,
    event_type::MOUSE_MOVED,
    event_type::LEFT_MOUSE_DRAGGED,
    event_type::RIGHT_MOUSE_DRAGGED,
    event_type::OTHER_MOUSE_DRAGGED,
    event_type::SCROLL_WHEEL,
];

/// tap 用の `CGEventMask`。
pub fn tap_mask() -> u64 {
    TAPPED.iter().fold(0u64, |m, t| m | (1u64 << t))
}

/// システムが tap を無効にするときに送る疑似イベントなら true。
pub fn is_tap_disabled(etype: u32) -> bool {
    etype == event_type::TAP_DISABLED_BY_TIMEOUT || etype == event_type::TAP_DISABLED_BY_USER_INPUT
}

/// イベント型が対応する [`InputKind`]。無視する型は `None`。
pub fn classify(etype: u32) -> Option<InputKind> {
    use event_type as t;
    Some(match etype {
        t::KEY_DOWN => InputKind::KeyDown,
        t::LEFT_MOUSE_DOWN | t::RIGHT_MOUSE_DOWN | t::OTHER_MOUSE_DOWN => InputKind::MouseDown,
        t::MOUSE_MOVED => InputKind::MouseMove,
        t::LEFT_MOUSE_DRAGGED | t::RIGHT_MOUSE_DRAGGED | t::OTHER_MOUSE_DRAGGED => {
            InputKind::MouseDrag
        }
        t::SCROLL_WHEEL => InputKind::Scroll,
        _ => return None,
    })
}

/// tap したイベント1つを [`ObservedInput`] にまとめる。`keycode` はキーダウンのときだけ
/// 読む。`user_data` は `kCGEventSourceUserData` フィールド。
pub fn observe(etype: u32, keycode: i64, user_data: i64, t: f64) -> Option<ObservedInput> {
    let kind = classify(etype)?;
    Some(ObservedInput {
        kind,
        is_escape: kind == InputKind::KeyDown && keycode == i64::from(ESCAPE_KEY_CODE),
        tagged: user_data == AGENT_TAG,
        t,
        detail: InputDetail::default(),
    })
}

/// 割り込みの原因をログに残すための、イベントの出どころ([`InputDetail`])。キーダウンは、
/// 文字でない名前のあるキー(Return、Tab、Esc、矢印、修飾キーなど)だけキーコードを残す。
/// 文字のキーとスペースは残さない(打った文字がわかってしまう)。
pub fn input_detail(
    etype: u32,
    keycode: i64,
    source_pid: i64,
    source_state: i64,
    dx: i64,
    dy: i64,
) -> InputDetail {
    let named_key = (etype == event_type::KEY_DOWN)
        .then(|| u16::try_from(keycode).ok())
        .flatten()
        .filter(|code| {
            NAMED_CODES
                .iter()
                .any(|(name, c)| c == code && *name != "space")
        });
    InputDetail {
        event_type: etype,
        named_key,
        source_pid,
        source_state,
        dx,
        dy,
    }
}

/// (down、up、dragged の)イベント型と、ボタンに対応する `CGMouseButton`。
pub fn mouse_types(button: MouseButton) -> (u32, u32, u32, u32) {
    use event_type as t;
    match button {
        MouseButton::Left => (
            t::LEFT_MOUSE_DOWN,
            t::LEFT_MOUSE_UP,
            t::LEFT_MOUSE_DRAGGED,
            cg_button::LEFT,
        ),
        MouseButton::Right => (
            t::RIGHT_MOUSE_DOWN,
            t::RIGHT_MOUSE_UP,
            t::RIGHT_MOUSE_DRAGGED,
            cg_button::RIGHT,
        ),
        MouseButton::Middle => (
            t::OTHER_MOUSE_DOWN,
            t::OTHER_MOUSE_UP,
            t::OTHER_MOUSE_DRAGGED,
            cg_button::CENTER,
        ),
    }
}

/// ポインタ移動のイベント型。エージェントがボタンを押下中ならそのボタンのドラッグ
/// (その場合、アプリはドラッグのイベントを期待する)、そうでなければ普通の移動。
pub fn move_type(held: Option<MouseButton>) -> (u32, u32) {
    match held {
        Some(b) => {
            let (_, _, drag, cg) = mouse_types(b);
            (drag, cg)
        }
        None => (event_type::MOUSE_MOVED, cg_button::LEFT),
    }
}

/// tap が(こちらが再有効化した後に)無効のままでいてよい連続スライス数。これを超えると
/// 失われたとみなす。
pub const MAX_DISABLED_SLICES: u32 = 3;

/// 1スライスの後に tap のループが見たもの。
pub struct TapHealth {
    pub port_valid: bool,
    /// run loop が即座に「finished」を返した。tap の source はなくなっている。
    pub mode_empty: bool,
    pub enabled: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TapVerdict {
    Fine,
    ReEnable,
    Lost(&'static str),
}

impl TapHealth {
    /// 何をすべきかを決める。`disabled_slices` は、tap が無効になっているのを見つけた
    /// 連続スライスの数。
    pub fn verdict(&self, disabled_slices: &mut u32) -> TapVerdict {
        if !self.port_valid || self.mode_empty {
            return TapVerdict::Lost(
                "the input tap was invalidated (window server restart or Input Monitoring \
                 revoked); Esc twice no longer works",
            );
        }
        if self.enabled {
            *disabled_slices = 0;
            return TapVerdict::Fine;
        }
        *disabled_slices += 1;
        if *disabled_slices > MAX_DISABLED_SLICES {
            return TapVerdict::Lost(
                "the system keeps disabling the input tap; Esc twice no longer works",
            );
        }
        TapVerdict::ReEnable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_tapped_types_and_ignores_others() {
        for t in TAPPED {
            assert!(classify(*t).is_some(), "type {t}");
        }
        assert_eq!(classify(event_type::KEY_UP), None);
        assert_eq!(classify(event_type::LEFT_MOUSE_UP), None);
        assert_eq!(classify(12), None); // flagsChanged
        assert_eq!(classify(event_type::TAP_DISABLED_BY_TIMEOUT), None);
    }

    #[test]
    fn mask_has_exactly_the_tapped_bits() {
        let m = tap_mask();
        assert_eq!(m.count_ones() as usize, TAPPED.len());
        assert_ne!(m & (1 << event_type::KEY_DOWN), 0);
        assert_eq!(m & (1 << event_type::KEY_UP), 0);
    }

    #[test]
    fn observe_sets_escape_and_tag() {
        let esc = observe(event_type::KEY_DOWN, 53, 0, 1.5).unwrap();
        assert_eq!(esc.kind, InputKind::KeyDown);
        assert!(esc.is_escape);
        assert!(!esc.tagged);
        assert_eq!(esc.t, 1.5);

        let ours = observe(event_type::KEY_DOWN, 53, AGENT_TAG, 0.0).unwrap();
        assert!(ours.tagged);

        let a = observe(event_type::KEY_DOWN, 0, 0, 0.0).unwrap();
        assert!(!a.is_escape);

        // キーコードはマウスイベントでは意味を持たない。
        let click = observe(event_type::LEFT_MOUSE_DOWN, 53, 0, 0.0).unwrap();
        assert_eq!(click.kind, InputKind::MouseDown);
        assert!(!click.is_escape);

        assert_eq!(
            observe(event_type::RIGHT_MOUSE_DRAGGED, 0, 0, 0.0).map(|o| o.kind),
            Some(InputKind::MouseDrag)
        );
        assert_eq!(observe(event_type::KEY_UP, 53, 0, 0.0), None);
    }

    #[test]
    fn input_detail_keeps_named_keys_but_never_characters() {
        let enter = input_detail(event_type::KEY_DOWN, 36, 0, 1, 0, 0);
        assert_eq!(enter.named_key, Some(36));
        assert_eq!(
            enter.to_string(),
            "event_type=10 keycode=36 src_pid=0 src_state=1 dx=0 dy=0"
        );
        // 文字のキー(a = 0)とスペースは残さない。
        assert_eq!(
            input_detail(event_type::KEY_DOWN, 0, 0, 1, 0, 0).named_key,
            None
        );
        assert_eq!(
            input_detail(event_type::KEY_DOWN, 49, 0, 1, 0, 0).named_key,
            None
        );
        // マウスのイベントにはキーコードがない。
        let moved = input_detail(event_type::MOUSE_MOVED, 36, 412, 0, 3, -2);
        assert_eq!(moved.named_key, None);
        assert_eq!(
            moved.to_string(),
            "event_type=5 src_pid=412 src_state=0 dx=3 dy=-2"
        );
    }

    #[test]
    fn disabled_tap_types() {
        assert!(is_tap_disabled(0xFFFF_FFFE));
        assert!(is_tap_disabled(0xFFFF_FFFF));
        assert!(!is_tap_disabled(event_type::KEY_DOWN));
    }

    #[test]
    fn mouse_type_table() {
        assert_eq!(mouse_types(MouseButton::Left), (1, 2, 6, 0));
        assert_eq!(mouse_types(MouseButton::Right), (3, 4, 7, 1));
        assert_eq!(mouse_types(MouseButton::Middle), (25, 26, 27, 2));
        assert_eq!(move_type(None), (event_type::MOUSE_MOVED, 0));
        assert_eq!(move_type(Some(MouseButton::Right)), (7, 1));
    }

    fn health(port_valid: bool, mode_empty: bool, enabled: bool) -> TapHealth {
        TapHealth {
            port_valid,
            mode_empty,
            enabled,
        }
    }

    #[test]
    fn dead_tap_is_reported_not_spun_on() {
        let mut n = 0;
        assert!(matches!(
            health(false, false, true).verdict(&mut n),
            TapVerdict::Lost(_)
        ));
        assert!(matches!(
            health(true, true, true).verdict(&mut n),
            TapVerdict::Lost(_)
        ));
        assert_eq!(health(true, false, true).verdict(&mut n), TapVerdict::Fine);
    }

    #[test]
    fn disabled_tap_is_re_enabled_then_given_up() {
        let mut n = 0;
        for _ in 0..MAX_DISABLED_SLICES {
            assert_eq!(
                health(true, false, false).verdict(&mut n),
                TapVerdict::ReEnable
            );
        }
        assert!(matches!(
            health(true, false, false).verdict(&mut n),
            TapVerdict::Lost(_)
        ));
        // 復帰した tap は、カウントをリセットする。
        let mut n = 0;
        assert_eq!(
            health(true, false, false).verdict(&mut n),
            TapVerdict::ReEnable
        );
        assert_eq!(health(true, false, true).verdict(&mut n), TapVerdict::Fine);
        assert_eq!(n, 0);
    }
}
