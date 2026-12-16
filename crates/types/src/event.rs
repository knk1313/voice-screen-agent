//! OS の入力イベント。投稿より前に、コマンドがこの形に変わる。
//!
//! 計画（コマンド -> イベント）は純粋な処理で、`vsa-act` にある。そのため
//! dry-run とテストは、live の実行が投稿するのとまったく同じものを見る。
//! 投稿はプラットフォームの仕事で、[`InputBackend`] の向こう側にある。

use std::fmt;

use crate::geometry::GlobalPoint;
use crate::key::{Key, Modifiers, MouseButton};

#[derive(Clone, Debug, PartialEq)]
pub enum OsEvent {
    MouseMove {
        at: GlobalPoint,
        flags: Modifiers,
    },
    /// `at: None` は、現在のポインタ位置で press する。
    MouseDown {
        at: Option<GlobalPoint>,
        button: MouseButton,
        /// シングルクリックなら 1、ダブルクリックの 2 回目の press なら 2、など。
        click_state: u8,
        flags: Modifiers,
    },
    MouseUp {
        at: Option<GlobalPoint>,
        button: MouseButton,
        click_state: u8,
        flags: Modifiers,
    },
    MouseDrag {
        at: GlobalPoint,
        button: MouseButton,
        flags: Modifiers,
    },
    KeyDown {
        key: Key,
        flags: Modifiers,
    },
    KeyUp {
        key: Key,
        flags: Modifiers,
    },
    /// 行単位。`dy` が負なら下へスクロールする（OS の慣例）。
    Scroll {
        at: GlobalPoint,
        dx: i32,
        dy: i32,
        flags: Modifiers,
    },
    /// キーボードレイアウトによらず、テキストをそのまま挿入する。
    /// 1 イベントにつき、UTF-16 ユニットは最大 20 個。
    Unicode {
        text: String,
        flags: Modifiers,
    },
    /// イベントの間の待ち。executor が sleep する。バックエンドには届かない。
    Sleep {
        ms: u32,
    },
}

impl OsEvent {
    pub fn is_sleep(&self) -> bool {
        matches!(self, Self::Sleep { .. })
    }
}

fn flags_suffix(f: Modifiers) -> String {
    if f.is_empty() {
        String::new()
    } else {
        format!(" flags={f:?}")
    }
}

fn at_or_cursor(at: &Option<GlobalPoint>) -> String {
    match at {
        Some(p) => format!("{:.1},{:.1}", p.x, p.y),
        None => "cursor".to_owned(),
    }
}

impl fmt::Display for OsEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MouseMove { at, flags } => {
                write!(
                    f,
                    "mouse_move({:.1},{:.1}){}",
                    at.x,
                    at.y,
                    flags_suffix(*flags)
                )
            }
            Self::MouseDown {
                at,
                button,
                click_state,
                flags,
            } => write!(
                f,
                "mouse_down({}) {button}{}{}",
                at_or_cursor(at),
                if *click_state > 1 {
                    format!(" n={click_state}")
                } else {
                    String::new()
                },
                flags_suffix(*flags)
            ),
            Self::MouseUp {
                at,
                button,
                click_state,
                flags,
            } => write!(
                f,
                "mouse_up({}) {button}{}{}",
                at_or_cursor(at),
                if *click_state > 1 {
                    format!(" n={click_state}")
                } else {
                    String::new()
                },
                flags_suffix(*flags)
            ),
            Self::MouseDrag { at, button, flags } => write!(
                f,
                "mouse_drag({:.1},{:.1}) {button}{}",
                at.x,
                at.y,
                flags_suffix(*flags)
            ),
            Self::KeyDown { key, flags } => write!(f, "key_down({key}){}", flags_suffix(*flags)),
            Self::KeyUp { key, flags } => write!(f, "key_up({key}){}", flags_suffix(*flags)),
            Self::Scroll { at, dx, dy, .. } => {
                write!(f, "scroll({:.1},{:.1} dx={dx} dy={dy})", at.x, at.y)
            }
            Self::Unicode { text, .. } => {
                let shown: String = text.chars().take(40).collect();
                let more = if text.chars().count() > 40 { "..." } else { "" };
                write!(f, "unicode({shown:?}{more})")
            }
            Self::Sleep { ms } => write!(f, "sleep({ms}ms)"),
        }
    }
}

/// エージェントがいま押しているキーとマウスボタン。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeldState {
    /// 押した順。
    pub keys: Vec<Key>,
    pub button: Option<MouseButton>,
}

impl HeldState {
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.button.is_none()
    }

    /// 押されている修飾キーのフラグ。
    pub fn flags(&self) -> Modifiers {
        self.keys
            .iter()
            .filter_map(Key::modifier)
            .fold(Modifiers::empty(), |a, m| a | m)
    }

    /// 投稿した（dry-run では計画した）イベントに合わせて、状態を更新する。
    /// key down ならそのキーを 1 回だけ加え、key up なら取り除く。ボタンの
    /// down はそのボタンを押下中にし、ボタンの up は、押されているボタンと
    /// 同じときだけ離す。ほかのイベントは何も変えない。
    pub fn apply(&mut self, event: &OsEvent) {
        match event {
            OsEvent::KeyDown { key, .. } => {
                if !self.keys.contains(key) {
                    self.keys.push(key.clone());
                }
            }
            OsEvent::KeyUp { key, .. } => self.keys.retain(|k| k != key),
            OsEvent::MouseDown { button, .. } => self.button = Some(*button),
            OsEvent::MouseUp { button, .. } if self.button == Some(*button) => {
                self.button = None;
            }
            _ => {}
        }
    }

    /// "cmd, shift, mouse:left"、または "none"。
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = self.keys.iter().map(|k| k.name().to_owned()).collect();
        if let Some(b) = self.button {
            parts.push(format!("mouse:{b}"));
        }
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

/// 投稿したイベントの届け先。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PostTarget {
    /// システムのイベントストリーム。実際のポインタとキーボード（Drive モード）。
    Hid,
    /// 1 つのプロセスだけ。実際のポインタは動かない（Background モード）。
    Process(i32),
}

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("posting input is not permitted: {0}")]
    Permission(String),
    #[error("key {0:?} cannot be typed on the active keyboard layout")]
    UnavailableKey(String),
    #[error("input failed: {0}")]
    Failed(String),
}

/// OS のイベントを投稿する。実装は、投稿するものにタグを付けなければならない。
/// 受信専用の入力モニターが、エージェントの入力とユーザーの入力を区別する
/// ためである（[`crate::control::ObservedInput::tagged`] を参照）。`Sleep` は届かない。
pub trait InputBackend: Send {
    fn name(&self) -> &str;
    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError>;

    /// コマンドのたびに呼ばれ、バックエンドが変更した状態（たとえば
    /// キーボードの入力ソース）を元に戻せるようにする。エラー時と stop 時の
    /// release のあとにも呼ばれる。既定では、元に戻すものはない。
    fn settle(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        Key::canonical(name).unwrap_or_else(|| panic!("{name}"))
    }

    #[test]
    fn apply_follows_posted_events() {
        let mut h = HeldState::default();
        let flags = Modifiers::empty();
        h.apply(&OsEvent::KeyDown {
            key: key("cmd"),
            flags,
        });
        h.apply(&OsEvent::KeyDown {
            key: key("cmd"),
            flags,
        });
        h.apply(&OsEvent::KeyDown {
            key: key("shift"),
            flags,
        });
        assert_eq!(h.describe(), "cmd, shift");
        h.apply(&OsEvent::KeyUp {
            key: key("cmd"),
            flags,
        });
        assert_eq!(h.keys, vec![key("shift")]);
        let down = |button| OsEvent::MouseDown {
            at: None,
            button,
            click_state: 1,
            flags,
        };
        let up = |button| OsEvent::MouseUp {
            at: None,
            button,
            click_state: 1,
            flags,
        };
        h.apply(&down(MouseButton::Left));
        // 別のボタンを離しても、押されているボタンは忘れない。
        h.apply(&up(MouseButton::Right));
        assert_eq!(h.button, Some(MouseButton::Left));
        h.apply(&OsEvent::Sleep { ms: 5 });
        h.apply(&up(MouseButton::Left));
        h.apply(&OsEvent::KeyUp {
            key: key("shift"),
            flags,
        });
        assert!(h.is_empty());
    }
}
