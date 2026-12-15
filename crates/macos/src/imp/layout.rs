//! Character -> key stroke table for the active keyboard layout, and the
//! input-source switch around typed text.
//!
//! The Text Input Sources API (TIS) asserts that it runs on the main thread
//! on recent macOS, while input is posted from worker threads. So the table
//! is built on the main thread (directly when we are on it, else through
//! the main dispatch queue) and cached; workers only read the cache. The
//! main thread must service its queue ([`super::run_main_queue`] or the
//! overlay loop): without it, a worker that finds no table fails with a
//! clear error after a short wait instead of guessing.
//!
//! The table is rebuilt when the system announces a layout switch
//! (`kTISNotifySelectedKeyboardInputSourceChanged`, delivered through the
//! main run loop) and, as a backstop, when it is older than [`MAX_AGE`].

use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use dispatch2::{DispatchQueue, DispatchTime};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNotificationCenter, CFNotificationName,
    CFNotificationSuspensionBehavior, CFRetained, CFString, CFType,
};

use crate::ime::{SourceInfo, SwitchSlot, needs_ascii_switch};
use crate::keycodes::{Stroke, build_layout_table, unless_dead_key};

/// How long a built table is trusted before it is rebuilt, in case a
/// layout-switch notification was missed.
const MAX_AGE: Duration = Duration::from_secs(2);
/// How long a worker waits for the main thread to build the first table.
const FIRST_WAIT: Duration = Duration::from_millis(250);
/// How long a worker waits for a requested rebuild of a stale table before
/// it answers from the old one.
const STALE_WAIT: Duration = Duration::from_millis(100);
/// How long a worker waits for the main thread to switch input sources.
const SWITCH_WAIT: Duration = Duration::from_millis(500);

const NO_MAIN_LOOP: &str = "the keyboard layout is not available: the main thread is not \
     servicing its queue (run vsa_macos::run_main_queue or the overlay on the main thread)";

#[derive(Default)]
struct Cache {
    table: Option<HashMap<char, Stroke>>,
    built: Option<Instant>,
    /// A rebuild was queued on the main thread and has not run yet.
    pending: bool,
}

struct Shared {
    cache: Mutex<Cache>,
    ready: Condvar,
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| Shared {
        cache: Mutex::new(Cache::default()),
        ready: Condvar::new(),
    })
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *mut c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: *const c_void) -> *mut c_void;
    fn TISSelectInputSource(source: *mut c_void) -> i32;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    static kTISPropertyInputSourceID: *const c_void;
    static kTISPropertyInputSourceType: *const c_void;
    static kTISPropertyInputSourceIsASCIICapable: *const c_void;
    static kTISNotifySelectedKeyboardInputSourceChanged: *const c_void;
    fn LMGetKbdType() -> u8;
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn UCKeyTranslate(
        key_layout_ptr: *const c_void,
        virtual_key_code: u16,
        key_action: u16,
        modifier_key_state: u32,
        keyboard_type: u32,
        key_translate_options: u32,
        dead_key_state: *mut u32,
        max_string_length: usize,
        actual_string_length: *mut usize,
        unicode_string: *mut u16,
    ) -> i32;
}

const K_UC_KEY_ACTION_DOWN: u16 = 0;
const K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK: u32 = 1;

/// Take ownership of a +1 CF object returned by a TIS "Copy" function.
fn owned(ptr: *mut c_void) -> Option<CFRetained<CFType>> {
    let nn = NonNull::new(ptr.cast::<CFType>())?;
    // SAFETY: the TIS Copy functions return a +1 reference (or null, handled
    // above), so wrapping it without an extra retain balances the count.
    Some(unsafe { CFRetained::from_raw(nn) })
}

fn as_source(source: &CFType) -> *mut c_void {
    (source as *const CFType).cast_mut().cast()
}

/// A property of an input source, borrowed from it (Get rule).
fn property(source: &CFType, key: *const c_void) -> Option<&CFType> {
    // SAFETY: `source` is a live TISInputSourceRef and `key` one of the TIS
    // property-name constants. The result is not retained and stays valid
    // while `source` lives, which the returned lifetime enforces.
    let value = unsafe { TISGetInputSourceProperty(as_source(source), key) };
    // SAFETY: a non-null property value is a live CF object.
    NonNull::new(value.cast::<CFType>()).map(|p| unsafe { p.as_ref() })
}

/// The `uchr` layout bytes of an input source (copied out).
fn layout_bytes(source: &CFType) -> Option<Vec<u8>> {
    // SAFETY: a constant CFString exported by Carbon.
    let key = unsafe { kTISPropertyUnicodeKeyLayoutData };
    let data = property(source, key)?.downcast_ref::<CFData>()?;
    let v = data.to_vec();
    (!v.is_empty()).then_some(v)
}

/// One `UCKeyTranslate` call: the typed text and the dead-key state after it.
fn uc_translate(
    uchr: &[u32],
    code: u16,
    uc_mod: u32,
    kbd_type: u32,
    options: u32,
) -> (Option<String>, u32) {
    let mut dead: u32 = 0;
    let mut chars = [0u16; 4];
    let mut len: usize = 0;
    // SAFETY: `uchr` holds a complete `uchr` resource (u32-aligned); the
    // out-pointers are valid and `chars` has room for `chars.len()` units.
    let err = unsafe {
        UCKeyTranslate(
            uchr.as_ptr().cast(),
            code,
            K_UC_KEY_ACTION_DOWN,
            uc_mod,
            kbd_type,
            options,
            &mut dead,
            chars.len(),
            &mut len,
            chars.as_mut_ptr(),
        )
    };
    if err != 0 || len == 0 || len > chars.len() {
        return (None, dead);
    }
    let text = chars.get(..len).and_then(|u| String::from_utf16(u).ok());
    (text, dead)
}

/// What `code` types with `uc_mod` on the layout in `uchr`; `None` for a
/// dead key (it would start an accent sequence instead of typing).
fn translate(uchr: &[u32], code: u16, uc_mod: u32, kbd_type: u32) -> Option<String> {
    let (text, _) = uc_translate(
        uchr,
        code,
        uc_mod,
        kbd_type,
        K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK,
    );
    text.as_ref()?;
    let (_, dead) = uc_translate(uchr, code, uc_mod, kbd_type, 0);
    unless_dead_key(text, dead)
}

/// Bytes -> u32 words so the `uchr` structure is suitably aligned.
fn aligned(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks(4)
        .map(|c| {
            let mut w = [0u8; 4];
            for (d, s) in w.iter_mut().zip(c) {
                *d = *s;
            }
            u32::from_ne_bytes(w)
        })
        .collect()
}

fn table_for(source: &CFType, kbd_type: u32) -> HashMap<char, Stroke> {
    let Some(bytes) = layout_bytes(source) else {
        return HashMap::new();
    };
    let uchr = aligned(&bytes);
    build_layout_table(|code, m| translate(&uchr, code, m, kbd_type))
}

/// Build the table with TIS. Must run on the main thread.
fn build_with_tis() -> HashMap<char, Stroke> {
    // SAFETY: LMGetKbdType takes no arguments.
    let kbd_type = u32::from(unsafe { LMGetKbdType() });
    // SAFETY: plain Copy functions; ownership handled by `owned`.
    let current = owned(unsafe { TISCopyCurrentKeyboardLayoutInputSource() });
    let mut table = current
        .as_deref()
        .map(|s| table_for(s, kbd_type))
        .unwrap_or_default();
    // Non-Latin layouts: merge an ASCII-capable layout so `cmd+c` resolves.
    // SAFETY: as above.
    if let Some(ascii) = owned(unsafe { TISCopyCurrentASCIICapableKeyboardLayoutInputSource() }) {
        for (k, v) in table_for(&ascii, kbd_type) {
            table.entry(k).or_insert(v);
        }
    }
    table
}

fn store(table: HashMap<char, Stroke>) {
    let s = shared();
    let mut c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
    c.table = Some(table);
    c.built = Some(Instant::now());
    c.pending = false;
    s.ready.notify_all();
}

/// Called by CoreFoundation (through the main run loop) when the user
/// switches keyboard layout or input source.
unsafe extern "C-unwind" fn layout_changed(
    _center: *mut CFNotificationCenter,
    _observer: *mut c_void,
    _name: *const CFNotificationName,
    _object: *const c_void,
    _info: *const CFDictionary,
) {
    // Never unwind into CoreFoundation.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if super::is_main_thread() {
            store(build_with_tis());
        } else {
            let mut c = shared().cache.lock().unwrap_or_else(|e| e.into_inner());
            c.built = None;
            request_main_rebuild(&mut c);
        }
    }));
}

/// Register [`layout_changed`] once (on the main thread, so delivery goes
/// through the main run loop).
fn watch_layout_changes() {
    static WATCHING: AtomicBool = AtomicBool::new(false);
    if WATCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(center) = CFNotificationCenter::distributed_center() else {
        WATCHING.store(false, Ordering::Release);
        return;
    };
    // SAFETY: a constant CFString exported by Carbon, valid for the life of
    // the process.
    let name = unsafe { kTISNotifySelectedKeyboardInputSourceChanged };
    // SAFETY: as above; a non-null constant is a live CFString.
    let name = NonNull::new(name.cast_mut().cast::<CFString>()).map(|p| unsafe { p.as_ref() });
    if name.is_none() {
        WATCHING.store(false, Ordering::Release);
        return;
    }
    // The observer is only a token for removal (never removed: the watch
    // lasts for the process); the address of a static is unique and stable.
    let token: *const c_void = (&WATCHING as *const AtomicBool).cast();
    // SAFETY: `layout_changed` matches CFNotificationCallback and touches
    // only process-wide state; the name is a valid CFString; a null object
    // matches any sender.
    unsafe {
        center.add_observer(
            token,
            Some(layout_changed),
            name,
            std::ptr::null(),
            CFNotificationSuspensionBehavior::DeliverImmediately,
        );
    }
}

/// Build now and watch for layout switches, if on the main thread. See
/// [`crate::warm_keyboard_layout`].
pub fn warm_keyboard_layout() {
    if super::is_main_thread() {
        watch_layout_changes();
        store(build_with_tis());
    }
}

/// Queue a rebuild on the main thread unless one is already queued.
fn request_main_rebuild(c: &mut Cache) {
    if c.pending {
        return;
    }
    c.pending = true;
    DispatchQueue::main().exec_async(|| store(build_with_tis()));
}

/// The stroke that types `ch` (lower-cased) on the active layout. `Ok(None)`
/// when the layout has no key for it. Fails when no table exists and the
/// main thread did not build one within [`FIRST_WAIT`].
pub fn stroke_for(ch: char) -> Result<Option<Stroke>, String> {
    let ch = ch.to_lowercase().next().unwrap_or(ch);
    let s = shared();
    if super::is_main_thread() {
        let fresh = {
            let c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
            c.built.is_some_and(|t| t.elapsed() < MAX_AGE)
        };
        if !fresh {
            store(build_with_tis());
        }
        let c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
        return Ok(c.table.as_ref().and_then(|t| t.get(&ch)).copied());
    }
    let mut c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
    let stale = c.built.is_none_or(|t| t.elapsed() >= MAX_AGE);
    if stale {
        request_main_rebuild(&mut c);
        let wait = if c.table.is_none() {
            FIRST_WAIT
        } else {
            STALE_WAIT
        };
        let (guard, _) = s
            .ready
            .wait_timeout_while(c, wait, |c| c.pending)
            .unwrap_or_else(|e| e.into_inner());
        c = guard;
    }
    match c.table.as_ref() {
        Some(t) => Ok(t.get(&ch).copied()),
        None => Err(NO_MAIN_LOOP.to_owned()),
    }
}

/// An input source selected before typing, to select again afterwards.
pub struct SavedSource(CFRetained<CFType>);

// SAFETY: a TISInputSourceRef is an immutable CF object with thread-safe
// reference counting; it is only passed to TIS on the main thread.
unsafe impl Send for SavedSource {}

fn source_info(source: &CFType) -> SourceInfo {
    // SAFETY: constant CFStrings exported by Carbon.
    let (k_id, k_type, k_ascii) = unsafe {
        (
            kTISPropertyInputSourceID,
            kTISPropertyInputSourceType,
            kTISPropertyInputSourceIsASCIICapable,
        )
    };
    let text = |key| {
        property(source, key)
            .and_then(|v| v.downcast_ref::<CFString>())
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    SourceInfo {
        id: text(k_id),
        kind: text(k_type),
        ascii_capable: property(source, k_ascii)
            .and_then(|v| v.downcast_ref::<CFBoolean>())
            .is_some_and(|b| b.as_bool()),
    }
}

/// On the main thread: the current source and the ASCII-capable one, when
/// the current one may compose typed text.
fn composing_sources() -> Option<(CFRetained<CFType>, CFRetained<CFType>)> {
    // SAFETY: plain Copy functions; ownership handled by `owned`.
    let current = owned(unsafe { TISCopyCurrentKeyboardInputSource() })?;
    // SAFETY: as above.
    let ascii = owned(unsafe { TISCopyCurrentASCIICapableKeyboardInputSource() })?;
    needs_ascii_switch(&source_info(&current), &source_info(&ascii)).then_some((current, ascii))
}

/// On the main thread: select `source` and rebuild the character table for
/// it at once (the first key after a switch must not use the previous
/// source's table). Returns the TIS status.
fn select_on_main(source: &CFType) -> i32 {
    // SAFETY: `source` is a live input source for the call.
    let err = unsafe { TISSelectInputSource(as_source(source)) };
    store(build_with_tis());
    err
}

/// On the main thread: select the ASCII-capable source when the current one
/// may compose text. Returns the source to restore.
fn select_ascii_on_main() -> Result<Option<SavedSource>, String> {
    let Some((current, ascii)) = composing_sources() else {
        return Ok(None);
    };
    let err = select_on_main(&ascii);
    if err != 0 {
        return Err(format!(
            "cannot switch to an ASCII input source before typing (error {err})"
        ));
    }
    Ok(Some(SavedSource(current)))
}

/// How long text events may still be on their way to the app after the
/// last one was posted: the source is given back only after this.
const RESTORE_DELAY: Duration = Duration::from_millis(150);
/// With no explicit restore, the source is given back this long after the
/// last text event (a backstop so a switch never outlives a command).
const IDLE_RESTORE: Duration = Duration::from_millis(400);

const MAIN_BUSY: &str = "cannot check the input method before typing: the main thread is not \
     servicing its queue";

type Slot = Arc<Mutex<SwitchSlot<SavedSource>>>;

fn lock_slot(slot: &Slot) -> MutexGuard<'_, SwitchSlot<SavedSource>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// The input-source switch around typed text, for one backend.
///
/// A composing input method (Japanese, Chinese, Korean...) would turn
/// posted text into kana or leave it uncommitted, so before system-wide
/// text the current ASCII-capable source is selected. The user's source
/// is selected again by [`TypingSource::restore`] (before the next
/// non-text event, at the end of a command, on drop) and, failing that,
/// automatically [`IDLE_RESTORE`] after the last text event. A switch
/// whose main-thread job comes too late never happens (see
/// [`crate::handoff`]).
pub struct TypingSource {
    slot: Slot,
}

impl Default for TypingSource {
    fn default() -> Self {
        Self {
            slot: Arc::new(Mutex::new(SwitchSlot::default())),
        }
    }
}

impl TypingSource {
    /// Before a text event. With `may_switch == false` (text posted to one
    /// process, Background mode) the system-wide source is never changed:
    /// when the active source would compose the text, this fails instead.
    pub fn before_text(&self, may_switch: bool) -> Result<(), String> {
        {
            let mut slot = lock_slot(&self.slot);
            if slot.is_switched() {
                // Typing goes on: no idle restore scheduled before now may run.
                slot.typed();
                return Ok(());
            }
        }
        if !may_switch {
            let composing = super::on_main(SWITCH_WAIT, || composing_sources().is_some())
                .ok_or_else(|| MAIN_BUSY.to_owned())?;
            return if composing {
                Err("the active input method would compose this text".to_owned())
            } else {
                Ok(())
            };
        }
        let saved = super::on_main_unless_late(SWITCH_WAIT, select_ascii_on_main)
            .ok_or_else(|| MAIN_BUSY.to_owned())??;
        if let Some(saved) = saved {
            lock_slot(&self.slot).switched(saved);
            std::thread::sleep(SOURCE_SETTLE);
        }
        Ok(())
    }

    /// After a text event: schedule the idle restore.
    pub fn after_text(&self) {
        let generation = {
            let mut slot = lock_slot(&self.slot);
            if !slot.is_switched() {
                return;
            }
            slot.typed()
        };
        let Ok(when) = DispatchTime::try_from(IDLE_RESTORE) else {
            return;
        };
        let slot = Arc::clone(&self.slot);
        // Runs on the main thread; nothing in it panics (dispatch calls it
        // through an `extern "C"` trampoline).
        let _ = DispatchQueue::main().after(when, move || {
            let saved = lock_slot(&slot).take_if_idle(generation);
            if let Some(saved) = saved
                && select_on_main(&saved.0) != 0
            {
                crate::ime::note_restore_failure();
            }
        });
    }

    /// Select the user's source again now, if we switched it: after
    /// [`RESTORE_DELAY`], on the main thread. If the main thread is late,
    /// the restore still runs there later (and is taken as done). `Err`
    /// with the TIS status when selecting failed; the failure is also
    /// recorded for [`crate::take_restore_failure`].
    pub fn restore(&self) -> Result<(), i32> {
        let saved = lock_slot(&self.slot).take();
        let Some(saved) = saved else {
            return Ok(());
        };
        std::thread::sleep(RESTORE_DELAY);
        let status = super::on_main(SWITCH_WAIT, move || {
            // Move the whole `SavedSource` (it is `Send`), not its field.
            let saved = saved;
            select_on_main(&saved.0)
        });
        match status {
            Some(err) if err != 0 => {
                crate::ime::note_restore_failure();
                Err(err)
            }
            _ => Ok(()),
        }
    }
}

/// Pause around a switch to the ASCII source so events already posted are
/// handled under the source they were posted for.
const SOURCE_SETTLE: Duration = Duration::from_millis(30);
