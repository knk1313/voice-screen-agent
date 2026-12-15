//! OS input events: what a command turns into before anything is posted.
//!
//! Planning (command -> events) is pure and lives in `vsa-act`, so dry-run
//! and tests see exactly what a live run would post. Posting is the
//! platform's job behind [`InputBackend`].

use std::fmt;

use crate::geometry::GlobalPoint;
use crate::key::{Key, Modifiers, MouseButton};

#[derive(Clone, Debug, PartialEq)]
pub enum OsEvent {
    MouseMove {
        at: GlobalPoint,
        flags: Modifiers,
    },
    /// `at: None` presses at the current pointer position.
    MouseDown {
        at: Option<GlobalPoint>,
        button: MouseButton,
        /// 1 for a single click, 2 for the second press of a double click...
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
    /// Line units; negative `dy` scrolls down (the OS convention).
    Scroll {
        at: GlobalPoint,
        dx: i32,
        dy: i32,
        flags: Modifiers,
    },
    /// Insert text as-is, independent of the keyboard layout. At most 20
    /// UTF-16 units per event.
    Unicode {
        text: String,
        flags: Modifiers,
    },
    /// A pause between events. Executors sleep; backends never see it.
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

/// Keys and the mouse button the agent is holding down right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeldState {
    /// In press order.
    pub keys: Vec<Key>,
    pub button: Option<MouseButton>,
}

impl HeldState {
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.button.is_none()
    }

    /// Flags of the held modifier keys.
    pub fn flags(&self) -> Modifiers {
        self.keys
            .iter()
            .filter_map(Key::modifier)
            .fold(Modifiers::empty(), |a, m| a | m)
    }

    /// Keep the state in step with one event that was posted (or, in a dry
    /// run, planned): a key down adds the key once, a key up removes it, a
    /// button down holds that button, and a button up releases it only when
    /// it is the button held. Other events change nothing.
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

    /// "cmd, shift, mouse:left" or "none".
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

/// Where posted events go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PostTarget {
    /// The system event stream: the real pointer and keyboard (Drive mode).
    Hid,
    /// One process only; the real pointer does not move (Background mode).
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

/// Posts OS events. Implementations must tag what they post so a listen-only
/// input monitor can tell agent input from the user's (see
/// [`crate::control::ObservedInput::tagged`]). Never receives `Sleep`.
pub trait InputBackend: Send {
    fn name(&self) -> &str;
    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError>;

    /// Called after each command so a backend can restore state it changed,
    /// e.g. the keyboard input source. Also called after releases on the
    /// error and stop paths. Default: nothing to restore.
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
        // Releasing another button does not forget the held one.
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
