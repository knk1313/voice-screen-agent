//! macOS: real `AXUIElement`s behind the platform-free node trait.
//!
//! Ownership: every `AXUIElementRef` / `CFTypeRef` we hold lives inside a
//! `core_foundation` RAII wrapper. Values returned by `...Create...` and
//! `...Copy...` functions are +1 and wrapped with the create rule; values
//! borrowed from inside a container (array elements, framework constants)
//! are wrapped with the get rule, which retains them. Every pointer is
//! null-checked before it is wrapped.

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Once};

use async_trait::async_trait;
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, CFTypeID, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use vsa_types::{
    AppOpener, CommandSink, ElementSource, ElementTable, ExecOutcome, Frame, HeldState, Mapping,
    OsEvent, ParsedCommand, SessionClock, StopFlag,
};

use crate::exec::{ExecCore, blocking};
use crate::node::{AxNode, GlobalRect};
use crate::table::{SourceCore, WalkLimits};

type AXUIElementRef = CFTypeRef;
type AXError = i32;
const AX_SUCCESS: AXError = 0;
/// `kAXValueCGPointType`.
const AX_VALUE_CG_POINT: u32 = 1;
/// `kAXValueCGSizeType`.
const AX_VALUE_CG_SIZE: u32 = 2;
/// Seconds any one AX call may wait for the target app before giving up
/// (the system default is about 6 s, too long for a turn).
const MESSAGING_TIMEOUT_S: f32 = 1.0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementIsAttributeSettable(
        element: AXUIElementRef,
        attribute: CFStringRef,
        settable: *mut u8,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementCopyElementAtPosition(
        application: AXUIElementRef,
        x: f32,
        y: f32,
        element: *mut AXUIElementRef,
    ) -> AXError;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> AXError;
    fn AXValueGetTypeID() -> CFTypeID;
    fn AXValueGetValue(value: CFTypeRef, the_type: u32, value_ptr: *mut c_void) -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

/// Take ownership of a +1 reference (Create/Copy rule). `None` for null.
fn own(raw: CFTypeRef) -> Option<CFType> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is non-null and we own one reference to it (it came from
    // a Create/Copy function); the wrapper releases exactly that reference.
    Some(unsafe { CFType::wrap_under_create_rule(raw) })
}

/// Retain a borrowed reference (Get rule). `None` for null.
fn retain(raw: CFTypeRef) -> Option<CFType> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is non-null and alive for the duration of this call
    // (its container is alive); the wrapper adds and later drops one
    // reference of its own.
    Some(unsafe { CFType::wrap_under_get_rule(raw) })
}

fn ax_element_type() -> CFTypeID {
    // SAFETY: no arguments; returns a constant.
    unsafe { AXUIElementGetTypeID() }
}

fn ax_value_type() -> CFTypeID {
    // SAFETY: no arguments; returns a constant.
    unsafe { AXValueGetTypeID() }
}

/// A retained `AXUIElementRef`.
#[derive(Clone, Debug)]
pub(crate) struct AxRef(CFType);

// SAFETY: an AXUIElementRef is an immutable CF object; CF retain/release
// are thread-safe, and the Accessibility client calls only send messages to
// the target process, so they may be made from any thread.
unsafe impl Send for AxRef {}
// SAFETY: as above; no method mutates the wrapper itself.
unsafe impl Sync for AxRef {}

impl AxRef {
    /// Accept a CF object only when it really is an AXUIElement.
    fn from_cf(obj: CFType) -> Option<Self> {
        (obj.type_of() == ax_element_type()).then_some(Self(obj))
    }

    fn raw(&self) -> AXUIElementRef {
        self.0.as_CFTypeRef()
    }

    /// The application element for a process. Creating it does not check
    /// that the process exists; reads on it simply fail when it does not.
    fn application(pid: i32) -> Option<Self> {
        // SAFETY: plain value argument; the result is +1 (Create rule) or
        // null, and `own` handles both.
        let raw = unsafe { AXUIElementCreateApplication(pid) };
        own(raw).and_then(Self::from_cf)
    }

    /// Copy one attribute value (+1, owned by the returned wrapper).
    fn copy_attr(&self, name: &str) -> Option<CFType> {
        let key = CFString::new(name);
        let mut value: CFTypeRef = ptr::null();
        // SAFETY: `self.raw()` is a live AXUIElement retained by `self`,
        // `key` outlives the call, and `value` is a valid out pointer.
        let err = unsafe {
            AXUIElementCopyAttributeValue(self.raw(), key.as_concrete_TypeRef(), &mut value)
        };
        // Wrap whatever came back so it is released even on an error.
        let owned = own(value);
        if err == AX_SUCCESS { owned } else { None }
    }

    /// An `AXValue` of the given type (`CGPoint` or `CGSize`) read into `T`.
    fn ax_value<T: Copy + Default>(&self, name: &str, kind: u32) -> Option<T> {
        let v = self.copy_attr(name)?;
        if v.type_of() != ax_value_type() {
            return None;
        }
        let mut out = T::default();
        // SAFETY: `v` is a live AXValue; `out` is a properly aligned `T`
        // matching `kind` (CGPoint / CGSize are two f64s, as AX writes them);
        // AXValueGetValue returns 0 and writes nothing on a type mismatch.
        let ok = unsafe { AXValueGetValue(v.as_CFTypeRef(), kind, (&mut out as *mut T).cast()) };
        (ok != 0).then_some(out)
    }

    fn cf_string(v: &CFType) -> Option<String> {
        if let Some(s) = v.downcast::<CFString>() {
            return Some(s.to_string());
        }
        let n = v.downcast::<CFNumber>()?;
        if let Some(i) = n.to_i64() {
            return Some(i.to_string());
        }
        n.to_f64().map(|f| f.to_string())
    }
}

impl AxNode for AxRef {
    fn string_attr(&self, name: &str) -> Option<String> {
        let v = self.copy_attr(name)?;
        Self::cf_string(&v)
    }

    fn bool_attr(&self, name: &str) -> Option<bool> {
        let v = self.copy_attr(name)?;
        if let Some(b) = v.downcast::<CFBoolean>() {
            return Some(bool::from(b));
        }
        v.downcast::<CFNumber>()?.to_i64().map(|i| i != 0)
    }

    fn node_attr(&self, name: &str) -> Option<Self> {
        self.copy_attr(name).and_then(Self::from_cf)
    }

    fn nodes_attr(&self, name: &str) -> Vec<Self> {
        let Some(arr) = self.copy_attr(name).and_then(|v| v.downcast::<CFArray>()) else {
            return Vec::new();
        };
        arr.get_all_values()
            .into_iter()
            .filter_map(retain)
            .filter_map(Self::from_cf)
            .collect()
    }

    fn frame(&self) -> Option<GlobalRect> {
        let p: CGPoint = self.ax_value("AXPosition", AX_VALUE_CG_POINT)?;
        let s: CGSize = self.ax_value("AXSize", AX_VALUE_CG_SIZE)?;
        let r = GlobalRect::new(p.x, p.y, s.width, s.height);
        r.is_finite().then_some(r)
    }

    fn actions(&self) -> Vec<String> {
        let mut names: CFArrayRef = ptr::null();
        // SAFETY: `self.raw()` is live; `names` is a valid out pointer.
        let err = unsafe { AXUIElementCopyActionNames(self.raw(), &mut names) };
        let Some(owned) = own(names.cast()) else {
            return Vec::new();
        };
        if err != AX_SUCCESS {
            return Vec::new();
        }
        let Some(arr) = owned.downcast::<CFArray>() else {
            return Vec::new();
        };
        arr.get_all_values()
            .into_iter()
            .filter_map(retain)
            .filter_map(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .collect()
    }

    fn same_as(&self, other: &Self) -> bool {
        // CFType's equality is CFEqual, which compares AX elements by
        // identity in the target process.
        self.0 == other.0
    }

    fn element_at(&self, x: f64, y: f64) -> Option<Self> {
        if !(x.is_finite() && y.is_finite()) {
            return None;
        }
        let mut out: AXUIElementRef = ptr::null();
        // SAFETY: `self.raw()` is live; `out` is a valid out pointer; the
        // result is +1 (Copy rule) or null.
        let err =
            unsafe { AXUIElementCopyElementAtPosition(self.raw(), x as f32, y as f32, &mut out) };
        let owned = own(out);
        if err == AX_SUCCESS {
            owned.and_then(Self::from_cf)
        } else {
            None
        }
    }

    fn perform(&self, action: &str) -> bool {
        let name = CFString::new(action);
        // SAFETY: `self.raw()` and `name` are live for the call.
        let err = unsafe { AXUIElementPerformAction(self.raw(), name.as_concrete_TypeRef()) };
        err == AX_SUCCESS
    }

    fn is_settable(&self, name: &str) -> bool {
        let key = CFString::new(name);
        let mut settable: u8 = 0;
        // SAFETY: `self.raw()` and `key` are live; `settable` is a valid out
        // pointer to a Boolean (unsigned char).
        let err = unsafe {
            AXUIElementIsAttributeSettable(self.raw(), key.as_concrete_TypeRef(), &mut settable)
        };
        err == AX_SUCCESS && settable != 0
    }

    fn set_bool(&self, name: &str, value: bool) -> bool {
        let key = CFString::new(name);
        let v = CFBoolean::from(value);
        // SAFETY: element, key and value are live CF objects for the call;
        // the setter does not take ownership.
        let err = unsafe {
            AXUIElementSetAttributeValue(self.raw(), key.as_concrete_TypeRef(), v.as_CFTypeRef())
        };
        err == AX_SUCCESS
    }

    fn set_string(&self, name: &str, value: &str) -> bool {
        let key = CFString::new(name);
        let v = CFString::new(value);
        // SAFETY: element, key and value are live CF objects for the call;
        // the setter does not take ownership.
        let err = unsafe {
            AXUIElementSetAttributeValue(self.raw(), key.as_concrete_TypeRef(), v.as_CFTypeRef())
        };
        err == AX_SUCCESS
    }
}

/// Cap how long any AX call of this process may block on an unresponsive
/// app. Set once on the system-wide element, which makes it the global
/// default for our process.
fn set_messaging_timeout() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: no arguments; the result is +1 or null.
        let raw = unsafe { AXUIElementCreateSystemWide() };
        if let Some(system) = own(raw) {
            // SAFETY: `system` is a live AXUIElement for the call.
            let _ = unsafe {
                AXUIElementSetMessagingTimeout(system.as_CFTypeRef(), MESSAGING_TIMEOUT_S)
            };
        }
    });
}

/// Reads the element table of one app (by pid) and remembers the newest
/// table's live elements for [`BackgroundExecutor`].
pub struct AxElementSource {
    pid: i32,
    core: Arc<SourceCore<AxRef>>,
}

impl std::fmt::Debug for AxElementSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AxElementSource")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl AxElementSource {
    pub fn new(pid: i32) -> Self {
        set_messaging_timeout();
        Self {
            pid,
            core: Arc::new(SourceCore::new(
                AxRef::application(pid),
                WalkLimits::default(),
            )),
        }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }
}

#[async_trait]
impl ElementSource for AxElementSource {
    async fn table_for(&self, frame: &Frame) -> Option<Arc<ElementTable>> {
        let core = Arc::clone(&self.core);
        let mapping = Mapping::for_frame(frame);
        let seq = frame.seq;
        let table = blocking(move || core.read(mapping, seq)).await.flatten()?;
        table.fits(frame).then_some(table)
    }

    fn latest(&self) -> Option<Arc<ElementTable>> {
        self.core.latest().map(|stored| Arc::clone(&stored.table))
    }
}

/// Background mode: acts on the target app without moving the user's
/// pointer or taking focus. Accessibility first; whatever it cannot do goes
/// to the `fallback` sink. See the crate docs.
pub struct BackgroundExecutor {
    pid: i32,
    core: ExecCore<AxRef>,
}

impl BackgroundExecutor {
    /// `fallback` runs whatever accessibility cannot: the CLI passes an
    /// event executor that posts to `PostTarget::Process(pid)`. `source`
    /// must read the same app (its newest table resolves `#N`). With
    /// `live == false` accessibility routes are decided but not performed
    /// (`Via::DryRun`), `open` only resolves the name, and `fallback` must
    /// not be live either.
    pub fn new(
        pid: i32,
        fallback: Box<dyn CommandSink>,
        source: Arc<AxElementSource>,
        opener: Arc<dyn AppOpener>,
        clock: SessionClock,
        stop: StopFlag,
        live: bool,
    ) -> Self {
        set_messaging_timeout();
        Self {
            pid,
            core: ExecCore::new(
                Arc::clone(&source.core),
                fallback,
                opener,
                clock,
                stop,
                live,
            ),
        }
    }

    /// The target app's process id.
    pub fn pid(&self) -> i32 {
        self.pid
    }
}

#[async_trait]
impl CommandSink for BackgroundExecutor {
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        self.core.execute(cmd, frame).await
    }

    fn held(&self) -> HeldState {
        self.core.held()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        self.core.release_all()
    }
}

/// Whether this process may use Accessibility. With `prompt`, macOS shows
/// its "allow in System Settings" dialog when it may not.
pub fn is_trusted(prompt: bool) -> bool {
    // SAFETY: reading an immutable framework constant (a CFStringRef).
    let key_raw = unsafe { kAXTrustedCheckOptionPrompt };
    let Some(key) = retain(key_raw.cast()) else {
        return false;
    };
    let value = CFBoolean::from(prompt).as_CFType();
    let options = CFDictionary::from_CFType_pairs(&[(key, value)]);
    // SAFETY: `options` is a live CFDictionary for the call.
    let trusted = unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
    trusted != 0
}
