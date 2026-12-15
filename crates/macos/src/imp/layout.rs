//! Character -> key stroke table for the active keyboard layout.
//!
//! The Text Input Sources API (TIS) asserts that it runs on the main thread
//! on recent macOS, while input is posted from worker threads. So the table
//! is built on the main thread (directly when we are on it, else through
//! the main dispatch queue) and cached; workers only read the cache. If the
//! main thread never services its queue (no Cocoa loop), a degraded table
//! is built from `CGEvent`'s own key translation (plain layer only).

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2_core_foundation::{CFData, CFRetained, CFType};
use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID};

use crate::keycodes::{Stroke, build_layout_table};

/// How long a built table is trusted before it is rebuilt (layout switches).
const MAX_AGE: Duration = Duration::from_secs(2);
/// How long a worker waits for the main thread to build the first table.
const MAIN_WAIT: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct Cache {
    table: Option<HashMap<char, Stroke>>,
    built: Option<Instant>,
    /// A rebuild was queued on the main thread and has not run yet.
    pending: bool,
    /// The table came from the CGEvent fallback, not from TIS.
    degraded: bool,
}

struct Shared {
    cache: Mutex<Cache>,
    ready: Condvar,
}

fn shared() -> &'static Arc<Shared> {
    static S: std::sync::OnceLock<Arc<Shared>> = std::sync::OnceLock::new();
    S.get_or_init(|| {
        Arc::new(Shared {
            cache: Mutex::new(Cache::default()),
            ready: Condvar::new(),
        })
    })
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: *const c_void) -> *mut c_void;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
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

/// The `uchr` layout bytes of an input source (copied out).
fn layout_bytes(source: &CFType) -> Option<Vec<u8>> {
    let src = (source as *const CFType).cast_mut().cast::<c_void>();
    // SAFETY: `src` is a live TISInputSourceRef; the property key is a
    // constant CFString. The result is not retained (Get rule) and stays
    // valid while `source` lives, which outlasts this function's use of it.
    let data = unsafe { TISGetInputSourceProperty(src, kTISPropertyUnicodeKeyLayoutData) };
    let data = NonNull::new(data.cast::<CFData>())?;
    // SAFETY: the property value is a CFData (documented type); we only read
    // it while `source` is alive.
    let data = unsafe { data.as_ref() };
    let v = data.to_vec();
    (!v.is_empty()).then_some(v)
}

/// What `code` types with `uc_mod` on the layout in `uchr` (no dead keys).
fn translate(uchr: &[u32], code: u16, uc_mod: u32, kbd_type: u32) -> Option<String> {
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
            K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK,
            &mut dead,
            chars.len(),
            &mut len,
            chars.as_mut_ptr(),
        )
    };
    if err != 0 || len == 0 || len > chars.len() {
        return None;
    }
    String::from_utf16(chars.get(..len)?).ok()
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

/// Degraded table from CGEvent's own translation (plain layer only).
fn build_with_cgevent() -> HashMap<char, Stroke> {
    let source = CGEventSource::new(CGEventSourceStateID::Private);
    build_layout_table(|code, m| {
        if m != 0 {
            return None;
        }
        let ev = CGEvent::new_keyboard_event(source.as_deref(), code, true)?;
        let mut chars = [0u16; 4];
        let mut len: std::ffi::c_ulong = 0;
        // SAFETY: `chars` has room for 4 units and `len` is a valid out-pointer.
        unsafe {
            CGEvent::keyboard_get_unicode_string(
                Some(&ev),
                chars.len() as _,
                &mut len,
                chars.as_mut_ptr(),
            );
        }
        let len = usize::try_from(len).ok()?;
        String::from_utf16(chars.get(..len.min(chars.len()))?).ok()
    })
}

fn store(table: HashMap<char, Stroke>, degraded: bool) {
    let s = shared();
    let mut c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
    // A real table is never replaced by a degraded one.
    if degraded && c.table.is_some() && !c.degraded {
        return;
    }
    c.table = Some(table);
    c.built = Some(Instant::now());
    c.degraded = degraded;
    if !degraded {
        c.pending = false;
    }
    s.ready.notify_all();
}

/// Build now if on the main thread. See [`crate::warm_keyboard_layout`].
pub fn warm_keyboard_layout() {
    if super::is_main_thread() {
        store(build_with_tis(), false);
    }
}

/// Queue a rebuild on the main thread unless one is already queued.
fn request_main_rebuild(c: &mut Cache) {
    if c.pending {
        return;
    }
    c.pending = true;
    DispatchQueue::main().exec_async(|| store(build_with_tis(), false));
}

/// The stroke that types `ch` (lower-cased) on the active layout.
pub fn stroke_for(ch: char) -> Option<Stroke> {
    let ch = ch.to_lowercase().next().unwrap_or(ch);
    if super::is_main_thread() {
        let fresh = {
            let c = shared().cache.lock().unwrap_or_else(|e| e.into_inner());
            !c.degraded && c.built.is_some_and(|t| t.elapsed() < MAX_AGE)
        };
        if !fresh {
            store(build_with_tis(), false);
        }
    } else {
        let s = shared();
        let mut c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
        let stale = c.degraded || c.built.is_none_or(|t| t.elapsed() >= MAX_AGE);
        if stale {
            request_main_rebuild(&mut c);
        }
        if c.table.is_none() {
            let (guard, _) = s
                .ready
                .wait_timeout_while(c, MAIN_WAIT, |c| c.table.is_none())
                .unwrap_or_else(|e| e.into_inner());
            c = guard;
            if c.table.is_none() {
                drop(c);
                store(build_with_cgevent(), true);
                c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
            }
        }
        return c.table.as_ref().and_then(|t| t.get(&ch)).copied();
    }
    let c = shared().cache.lock().unwrap_or_else(|e| e.into_inner());
    c.table.as_ref().and_then(|t| t.get(&ch)).copied()
}
