//! Posting input with `CGEvent`: to the HID stream (the real pointer and
//! keyboard) or to one process (the real pointer does not move).

use std::collections::{HashMap, HashSet};

use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton, CGPreflightPostEventAccess, CGScrollEventUnit,
};
use vsa_types::event::{InputBackend, InputError, OsEvent, PostTarget};
use vsa_types::geometry::GlobalPoint;
use vsa_types::key::{Key, Modifiers, MouseButton};

use super::layout::stroke_for;
use crate::AGENT_TAG;
use crate::classify::{mouse_types, move_type};
use crate::keycodes::{Stroke, cg_flags, named_key_code};
use crate::windows;

/// `kCGMouseEventWindowUnderMousePointer` and
/// `kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent`.
const FIELD_WINDOW_UNDER_POINTER: CGEventField = CGEventField(91);
const FIELD_WINDOW_THAT_CAN_HANDLE: CGEventField = CGEventField(92);

/// Map key for a [`PostTarget`] (`None` = the HID stream).
fn target_key(t: PostTarget) -> Option<i32> {
    match t {
        PostTarget::Hid => None,
        PostTarget::Process(pid) => Some(pid),
    }
}

/// The event source. CF objects may be retained and released from any
/// thread; the source is only used by the backend that owns it, one call at
/// a time (`post` takes `&mut self`).
struct Source(CFRetained<CGEventSource>);

// SAFETY: see the type's doc comment: exclusive use through `&mut`, and
// CGEventSource is a CF object whose refcounting is thread-safe.
unsafe impl Send for Source {}

/// [`InputBackend`] over Quartz events. Everything it posts carries
/// [`AGENT_TAG`] in `kCGEventSourceUserData`.
pub struct CgEventBackend {
    source: Source,
    /// Stroke each held key went down with, so it goes up with the same code
    /// even if the layout changed meanwhile.
    down: HashMap<String, Stroke>,
    /// Last point sent per target, for button events without a position.
    last_point: HashMap<Option<i32>, GlobalPoint>,
    buttons: HashSet<MouseButton>,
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
    pub fn new() -> Result<Self, InputError> {
        if !CGPreflightPostEventAccess() {
            return Err(InputError::Permission(
                "grant Accessibility to this app (System Settings > Privacy & Security > \
                 Accessibility), then restart it"
                    .to_owned(),
            ));
        }
        // A private-state source: our flags never merge with the keys the
        // user is holding, and the user-data tag is set on the source too.
        let source = CGEventSource::new(CGEventSourceStateID::Private)
            .ok_or_else(|| InputError::Failed("cannot create an event source".to_owned()))?;
        CGEventSource::set_user_data(Some(&source), AGENT_TAG);
        // Let our events through even right after real user input.
        CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
        Ok(Self {
            source: Source(source),
            down: HashMap::new(),
            last_point: HashMap::new(),
            buttons: HashSet::new(),
        })
    }

    fn point(&self, at: Option<GlobalPoint>, target: PostTarget) -> GlobalPoint {
        at.or_else(|| self.last_point.get(&target_key(target)).copied())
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
            // Events posted to a process skip the window server's hit test;
            // without a window number AppKit cannot route the event.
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
        self.last_point.insert(target_key(target), p);
        Ok(())
    }

    fn resolve(key: &Key) -> Result<Stroke, InputError> {
        if let Some(code) = named_key_code(key.name()) {
            return Ok(Stroke { code, flags: 0 });
        }
        key.character()
            .and_then(stroke_for)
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
        for down in [true, false] {
            let ev = CGEvent::new_keyboard_event(Some(&self.source.0), 0, down)
                .ok_or_else(|| InputError::Failed("cannot create a text event".to_owned()))?;
            // SAFETY: `units` is a live buffer of exactly `units.len()` UTF-16
            // units; the call copies them into the event.
            unsafe {
                CGEvent::keyboard_set_unicode_string(Some(&ev), units.len() as _, units.as_ptr());
            }
            self.deliver(&ev, cg_flags(flags), target);
        }
        Ok(())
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
        self.last_point.insert(target_key(target), at);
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

    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
        match event {
            OsEvent::Sleep { .. } => Ok(()),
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
