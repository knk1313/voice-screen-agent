//! Running apps, the on-screen window list, permission checks and requests.
//!
//! The public functions here run on whatever thread calls them (tokio
//! workers, the capture thread); each wraps its body in an autorelease pool
//! so objects AppKit and Foundation autorelease are freed per call.

use std::ffi::c_void;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2_app_kit::{
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication,
    NSWorkspace,
};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_foundation::{CFArray, CFString};
use objc2_core_graphics::{
    CGPreflightListenEventAccess, CGPreflightScreenCaptureAccess, CGRequestListenEventAccess,
    CGRequestScreenCaptureAccess, CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowAlpha,
    kCGWindowBounds, kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, ns_string};

use crate::terminal::{HostClues, first_app_ancestor, host_terminal_from};
use crate::windows::{self, WinInfo};
use crate::{AppInfo, Permissions};

fn app_name(app: &NSRunningApplication) -> Option<String> {
    app.localizedName().map(|s| s.to_string())
}

fn bundle_id(app: &NSRunningApplication) -> Option<String> {
    app.bundleIdentifier()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

/// `AppInfo` for a running app; `fallback_name` when it has no name.
fn info(app: &NSRunningApplication, fallback_name: &str) -> Option<AppInfo> {
    let pid = app.processIdentifier();
    (pid > 0).then(|| AppInfo {
        pid,
        name: app_name(app).unwrap_or_else(|| fallback_name.to_owned()),
        bundle_id: bundle_id(app),
    })
}

fn app_by_pid(pid: i32) -> Option<Retained<NSRunningApplication>> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
}

fn executable_name(app: &NSRunningApplication) -> Option<String> {
    app.executableURL()
        .and_then(|u| u.lastPathComponent())
        .map(|s| s.to_string())
}

/// Running apps matching by bundle id, then name, then executable name.
fn find_running(name_or_bundle: &str) -> Option<Retained<NSRunningApplication>> {
    let q = name_or_bundle.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let apps = NSWorkspace::sharedWorkspace()
        .runningApplications()
        .to_vec();
    let eq = |s: Option<String>| s.map(|s| s.to_lowercase() == q).unwrap_or(false);
    let by_bundle = apps.iter().find(|a| eq(bundle_id(a)));
    let by_name = || apps.iter().find(|a| eq(app_name(a)));
    let by_exec = || apps.iter().find(|a| eq(executable_name(a)));
    by_bundle.or_else(by_name).or_else(by_exec).cloned()
}

/// The running-app list is updated by AppKit on the main run loop, so it is
/// current only while the main thread runs [`super::run_main_queue`] (or
/// the overlay loop).
pub fn find_app(name_or_bundle: &str) -> Option<AppInfo> {
    autoreleasepool(|_| {
        let app = find_running(name_or_bundle)?;
        info(&app, name_or_bundle.trim())
    })
}

pub fn running_app_bundle(name_or_bundle: &str) -> Option<PathBuf> {
    autoreleasepool(|_| {
        let app = find_running(name_or_bundle)?;
        let path = app.bundleURL()?.path()?.to_string();
        path.ends_with(".app").then(|| PathBuf::from(path))
    })
}

/// Front-to-back on-screen windows (desktop elements excluded).
pub fn on_screen_windows() -> Vec<WinInfo> {
    autoreleasepool(|_| window_list())
}

fn window_list() -> Vec<WinInfo> {
    let opts = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(opts, 0) else {
        return Vec::new();
    };
    // SAFETY: CFArray is toll-free bridged to NSArray; the elements are
    // checked with `downcast` below before use. `list` outlives `arr`.
    let arr: &NSArray<AnyObject> = unsafe { &*(&*list as *const CFArray).cast() };
    arr.iter()
        .filter_map(|o| o.downcast::<NSDictionary>().ok())
        .filter_map(|d| parse_window(&d))
        .collect()
}

/// A CF string constant as a dictionary key.
fn key(s: &CFString) -> &AnyObject {
    // SAFETY: CFString is toll-free bridged to NSString, an object.
    unsafe { &*(s as *const CFString).cast::<AnyObject>() }
}

fn number(d: &NSDictionary, k: &AnyObject) -> Option<Retained<NSNumber>> {
    d.objectForKey(k)?.downcast::<NSNumber>().ok()
}

fn parse_window(d: &NSDictionary) -> Option<WinInfo> {
    // SAFETY (statics): the kCGWindow* keys are constant CFStrings exported
    // by CoreGraphics and valid for the life of the process.
    let (k_num, k_pid, k_layer, k_bounds, k_owner) = unsafe {
        (
            key(kCGWindowNumber),
            key(kCGWindowOwnerPID),
            key(kCGWindowLayer),
            key(kCGWindowBounds),
            key(kCGWindowOwnerName),
        )
    };
    // SAFETY: as above.
    let k_alpha = unsafe { key(kCGWindowAlpha) };
    let id = u32::try_from(number(d, k_num)?.integerValue()).ok()?;
    let pid = i32::try_from(number(d, k_pid)?.integerValue()).ok()?;
    let layer = number(d, k_layer)
        .map(|n| n.integerValue() as i64)
        .unwrap_or(0);
    let bounds = d.objectForKey(k_bounds)?.downcast::<NSDictionary>().ok()?;
    let field = |name: &NSString| -> f64 {
        bounds
            .objectForKey(name)
            .and_then(|o| o.downcast::<NSNumber>().ok())
            .map(|n| n.doubleValue())
            .unwrap_or(0.0)
    };
    let owner = d
        .objectForKey(k_owner)
        .and_then(|o| o.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();
    // A missing alpha means an ordinary opaque window.
    let alpha = number(d, k_alpha).map_or(1.0, |n| n.doubleValue());
    Some(WinInfo {
        id,
        pid,
        layer,
        x: field(ns_string!("X")),
        y: field(ns_string!("Y")),
        w: field(ns_string!("Width")),
        h: field(ns_string!("Height")),
        owner,
        alpha,
    })
}

/// The frontmost app: the system's answer (`NSWorkspace`, current while
/// the main thread runs its loop, which the CLI always does), else the
/// owner of the frontmost visible window. Review round 2, M2: the window
/// list alone let a transparent full-screen helper window "be" in front.
pub fn frontmost_app() -> Option<AppInfo> {
    autoreleasepool(|_| frontmost(&[]))
}

/// The frontmost app whose pid is not in `skip_pids`: the system's
/// frontmost app when it is not skipped, else the owner of the frontmost
/// visible normal window not owned by a skipped pid.
pub fn frontmost_app_excluding(skip_pids: &[i32]) -> Option<AppInfo> {
    autoreleasepool(|_| frontmost(skip_pids))
}

fn own_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(-1)
}

fn frontmost(skip_pids: &[i32]) -> Option<AppInfo> {
    let mut skip = skip_pids.to_vec();
    skip.push(own_pid());
    if let Some(app) = NSWorkspace::sharedWorkspace().frontmostApplication()
        && !skip.contains(&app.processIdentifier())
        && let Some(found) = info(&app, "")
    {
        return Some(found);
    }
    let wins = window_list();
    let w = windows::frontmost(&wins, &skip)?;
    match app_by_pid(w.pid) {
        Some(app) => info(&app, &w.owner),
        None => Some(AppInfo {
            pid: w.pid,
            name: w.owner.clone(),
            bundle_id: None,
        }),
    }
}

/// The parent pid of `pid`, from the kernel's process table.
fn parent_pid(pid: i32) -> Option<i32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdshortinfo>();
    let size_c = libc::c_int::try_from(size).ok()?;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes for the
    // PROC_PIDT_SHORTBSDINFO flavour; the call writes at most that much and
    // returns how many bytes it wrote.
    let wrote = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size_c,
        )
    };
    if usize::try_from(wrote).ok() != Some(size) {
        return None;
    }
    // SAFETY: the kernel filled the whole struct (checked above); it is
    // plain integers and byte arrays, valid for any bit pattern.
    let info = unsafe { info.assume_init() };
    i32::try_from(info.pbsi_ppid).ok()
}

/// A regular (Dock) app at `pid`: helpers and agents are not terminals.
fn regular_app(pid: i32) -> Option<AppInfo> {
    let app = app_by_pid(pid)?;
    (app.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .then(|| info(&app, ""))
        .flatten()
}

/// The first running app with this bundle identifier.
fn running_by_bundle(id: &str) -> Option<AppInfo> {
    let apps =
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(id));
    apps.iter().find_map(|a| info(&a, ""))
}

/// The terminal app that runs this process (see [`crate::host_terminal`]).
pub fn host_terminal() -> Option<AppInfo> {
    autoreleasepool(|_| {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let clues = HostClues {
            ancestor_app: first_app_ancestor(own_pid(), parent_pid, regular_app),
            cf_bundle_id: env("__CFBundleIdentifier"),
            term_program: env("TERM_PROGRAM"),
            over_ssh: env("SSH_CONNECTION").is_some(),
        };
        host_terminal_from(&clues, running_by_bundle)
    })
}

/// How long [`activate_app`] waits for each way of activating to show.
const ACTIVATE_WAIT: Duration = Duration::from_millis(400);
/// How long `open` may take to hand the request to LaunchServices.
const OPEN_WAIT: Duration = Duration::from_secs(2);
const OPEN_BIN: &str = "/usr/bin/open";

/// Whether `pid` is in front now, by either source (the system's answer
/// can lag the window server for a moment, and an app without windows
/// never shows in the window list).
fn is_front(pid: i32) -> bool {
    autoreleasepool(|_| {
        let system = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .is_some_and(|a| a.processIdentifier() == pid);
        system || windows::frontmost(&window_list(), &[own_pid()]).is_some_and(|w| w.pid == pid)
    })
}

fn wait_front(pid: i32, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    loop {
        if is_front(pid) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Ask LaunchServices to bring the app forward with `open`, which the
/// system honours from a background process.
fn open_app(target: &str) -> bool {
    let Ok(mut child) = Command::new(OPEN_BIN)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let until = Instant::now() + OPEN_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// See [`crate::activate_app`].
pub fn activate_app(pid: i32) -> bool {
    if pid <= 0 || pid == own_pid() {
        return false;
    }
    let bundle = autoreleasepool(|_| {
        let app = app_by_pid(pid)?;
        if app.isTerminated() {
            return None;
        }
        let _ = app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
        Some(
            app.bundleURL()
                .and_then(|u| u.path())
                .map(|p| p.to_string()),
        )
    });
    let Some(bundle) = bundle else {
        return false;
    };
    if wait_front(pid, ACTIVATE_WAIT) {
        return true;
    }
    // Since macOS 14 activation is cooperative: a request from a process
    // that is not the active app (we run inside the terminal) may be
    // ignored. LaunchServices activates on `open`.
    match bundle.filter(|p| p.ends_with(".app")) {
        Some(path) => open_app(&path) && wait_front(pid, ACTIVATE_WAIT),
        None => false,
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

fn accessibility_trusted() -> bool {
    // SAFETY: no arguments; returns a Boolean.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// What the system says about microphone access, without prompting.
pub(crate) fn microphone_status() -> Option<AVAuthorizationStatus> {
    // SAFETY: AVMediaTypeAudio is a constant NSString exported by AVFoundation.
    let media = unsafe { AVMediaTypeAudio }?;
    // SAFETY: AVMediaTypeAudio is one of the two accepted media types, so the
    // call does not throw.
    Some(unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) })
}

fn microphone_answer(status: Option<AVAuthorizationStatus>) -> Option<bool> {
    match status? {
        AVAuthorizationStatus::Authorized => Some(true),
        AVAuthorizationStatus::Denied | AVAuthorizationStatus::Restricted => Some(false),
        _ => None,
    }
}

pub fn permissions() -> Permissions {
    autoreleasepool(|_| Permissions {
        screen_recording: CGPreflightScreenCaptureAccess(),
        accessibility: accessibility_trusted(),
        input_monitoring: Some(CGPreflightListenEventAccess()),
        microphone: microphone_answer(microphone_status()),
    })
}

/// The Screen Recording preflight. A hint only: for a tool run from a
/// terminal it may disagree with what ScreenCaptureKit allows.
pub fn screen_recording_allowed() -> bool {
    CGPreflightScreenCaptureAccess()
}

pub fn request_screen_recording() -> bool {
    CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess()
}

pub fn request_input_monitoring() -> bool {
    CGPreflightListenEventAccess() || CGRequestListenEventAccess()
}

pub fn request_accessibility() -> bool {
    autoreleasepool(|_| {
        let key = ns_string!("AXTrustedCheckOptionPrompt");
        let yes = NSNumber::numberWithBool(true);
        let options = NSDictionary::<NSString, NSNumber>::from_slices(&[key], &[&*yes]);
        let ptr: *const NSDictionary<NSString, NSNumber> = &*options;
        // SAFETY: NSDictionary is toll-free bridged to CFDictionary; the
        // dictionary lives until the end of this closure and the call does
        // not keep it.
        unsafe { AXIsProcessTrustedWithOptions(ptr.cast()) != 0 }
    })
}

pub fn request_microphone(wait: Duration) -> Option<bool> {
    autoreleasepool(|_| {
        let status = microphone_status()?;
        if status != AVAuthorizationStatus::NotDetermined {
            return microphone_answer(Some(status));
        }
        // SAFETY: as in `microphone_status`.
        let media = unsafe { AVMediaTypeAudio }?;
        let (tx, rx) = mpsc::sync_channel::<bool>(1);
        // Called once, on an arbitrary queue, with the user's answer.
        let handler = RcBlock::new(move |granted: Bool| {
            let _ = tx.try_send(granted.as_bool());
        });
        // SAFETY: a valid media type and a heap block matching the declared
        // signature; AVFoundation copies the block.
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &handler) };
        rx.recv_timeout(wait).ok()
    })
}

pub fn secure_input_active() -> bool {
    // SAFETY: no arguments; returns a Boolean.
    unsafe { IsSecureEventInputEnabled() != 0 }
}
