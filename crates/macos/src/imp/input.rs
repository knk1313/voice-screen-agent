//! Posting input with `CGEvent`: to the HID stream (the real pointer and
//! keyboard) or to one process (the real pointer does not move).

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

/// `kCGMouseEventWindowUnderMousePointer` and
/// `kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent`.
const FIELD_WINDOW_UNDER_POINTER: CGEventField = CGEventField(91);
const FIELD_WINDOW_THAT_CAN_HANDLE: CGEventField = CGEventField(92);

/// Pause after each text event: some apps drop or reorder text events
/// posted back to back (the reference backend sleeps 4 ms per chunk).
const TEXT_PACE: Duration = Duration::from_millis(4);

/// The event source. CF objects may be retained and released from any
/// thread; the source is only used by the backend that owns it, one call at
/// a time (`post` takes `&mut self`).
struct Source(CFRetained<CGEventSource>);

// SAFETY: see the type's doc comment: exclusive use through `&mut`, and
// CGEventSource is a CF object whose refcounting is thread-safe.
unsafe impl Send for Source {}

/// [`InputBackend`] over Quartz events. Everything it posts carries
/// [`AGENT_TAG`] in `kCGEventSourceUserData`.
///
/// Typed text (`Unicode` events) never carries cmd, control or option, is
/// paced a few milliseconds per event, and bypasses a composing input
/// method. System-wide (`PostTarget::Hid`): before the first text event the
/// current ASCII-capable input source is selected, and the user's source
/// is selected again before the next non-text event, at
/// [`CgEventBackend::settle`] (call it when a command ends), when the
/// backend is dropped, and otherwise automatically 400 ms after the last
/// text event. To one process (`PostTarget::Process`, Background mode) the
/// user's keyboard is never switched: text that the active input method
/// would compose fails with `InputError::Failed` instead. The switches run
/// on the main thread, so drop the backend while the main thread still
/// runs [`crate::run_main_queue`].
pub struct CgEventBackend {
    source: Source,
    /// Stroke each held key went down with, so it goes up with the same code
    /// even if the layout changed meanwhile.
    down: HashMap<String, Stroke>,
    /// Last point sent per target, for button events without a position.
    last_point: HashMap<PostTarget, GlobalPoint>,
    buttons: HashSet<MouseButton>,
    /// The input-source switch around typed text.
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
    /// Fails with [`InputError::Permission`] without Accessibility; the first
    /// refusal also asks the system to list this app in System Settings.
    ///
    /// Typing a character key needs the keyboard-layout table, built on the
    /// main thread: run [`crate::run_main_queue`] (or the overlay) there.
    pub fn new() -> Result<Self, InputError> {
        if !CGPreflightPostEventAccess() {
            // Registers the app in System Settings and shows the prompt.
            let _ = CGRequestPostEventAccess();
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
        // A composing input method would turn the text into kana or leave
        // it uncommitted: type through an ASCII source instead, or, posting
        // to one process, refuse rather than change the user's keyboard.
        self.typing
            .before_text(target == PostTarget::Hid)
            .map_err(InputError::Failed)?;
        for down in [true, false] {
            let ev = CGEvent::new_keyboard_event(Some(&self.source.0), 0, down)
                .ok_or_else(|| InputError::Failed("cannot create a text event".to_owned()))?;
            // SAFETY: `units` is a live buffer of exactly `units.len()` UTF-16
            // units; the call copies them into the event.
            unsafe {
                CGEvent::keyboard_set_unicode_string(Some(&ev), units.len() as _, units.as_ptr());
            }
            self.deliver(&ev, text_flags(flags), target);
        }
        self.typing.after_text();
        std::thread::sleep(TEXT_PACE);
        Ok(())
    }

    /// End of a command: give the user their input source back if typing
    /// switched it (after a short wait for text events still on their way).
    /// Cheap when nothing was switched. The switch
    /// must not last while the model thinks or a confirmation waits.
    pub fn settle(&mut self) {
        // A failure is recorded for `take_restore_failure`; the trait's
        // `settle` has no way to report it.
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

    /// Puts the input source back after typed text (the inherent
    /// [`CgEventBackend::settle`]).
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
