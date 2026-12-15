//! Running apps, the on-screen window list, permission checks and requests.
//!
//! The public functions here run on whatever thread calls them (tokio
//! workers, the capture thread); each wraps its body in an autorelease pool
//! so objects AppKit and Foundation autorelease are freed per call.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool};
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_foundation::{CFArray, CFString};
use objc2_core_graphics::{
    CGPreflightListenEventAccess, CGPreflightScreenCaptureAccess, CGRequestListenEventAccess,
    CGRequestScreenCaptureAccess, CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowBounds,
    kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, ns_string};

use crate::windows::{self, WinInfo};
use crate::{AppInfo, Permissions};

fn app_name(app: &NSRunningApplication) -> Option<String> {
    app.localizedName().map(|s| s.to_string())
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
    let by_bundle = apps
        .iter()
        .find(|a| eq(a.bundleIdentifier().map(|s| s.to_string())));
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
        let pid = app.processIdentifier();
        if pid <= 0 {
            return None;
        }
        Some(AppInfo {
            pid,
            name: app_name(&app).unwrap_or_else(|| name_or_bundle.trim().to_owned()),
        })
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
    Some(WinInfo {
        id,
        pid,
        layer,
        x: field(ns_string!("X")),
        y: field(ns_string!("Y")),
        w: field(ns_string!("Width")),
        h: field(ns_string!("Height")),
        owner,
    })
}

/// The frontmost app from the window list: unlike NSWorkspace's cached
/// value, this is current even when no AppKit run loop is running.
pub fn frontmost_app() -> Option<AppInfo> {
    autoreleasepool(|_| frontmost())
}

fn frontmost() -> Option<AppInfo> {
    let own = std::process::id() as i32;
    let wins = window_list();
    if let Some(w) = windows::frontmost(&wins, own) {
        let name = NSRunningApplication::runningApplicationWithProcessIdentifier(w.pid)
            .and_then(|a| app_name(&a))
            .unwrap_or_else(|| w.owner.clone());
        return Some(AppInfo { pid: w.pid, name });
    }
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let pid = app.processIdentifier();
    (pid > 0).then(|| AppInfo {
        pid,
        name: app_name(&app).unwrap_or_default(),
    })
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
