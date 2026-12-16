//! 実行中のアプリ、画面上のウィンドウ一覧、権限のチェックと要求。
//!
//! ここにある公開関数は、呼び出したスレッド(tokio のワーカー、キャプチャスレッド)で
//! 実行される。それぞれが本体を autorelease pool で包むので、AppKit と Foundation が
//! autorelease したオブジェクトは、呼び出しごとに解放される。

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

/// 実行中のアプリの `AppInfo`。名前がないときは `fallback_name` を使う。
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

/// bundle id、次に名前、次に実行ファイル名で一致する、実行中のアプリ。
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

/// 実行中のアプリの一覧は、AppKit がメインの run loop で更新する。そのため、メイン
/// スレッドが [`super::run_main_queue`](またはオーバーレイのループ)を回している間だけ
/// 最新になる。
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

/// 前面から背面の順の、画面上のウィンドウ(デスクトップの要素は除く)。
pub fn on_screen_windows() -> Vec<WinInfo> {
    autoreleasepool(|_| window_list())
}

fn window_list() -> Vec<WinInfo> {
    let opts = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(opts, 0) else {
        return Vec::new();
    };
    // SAFETY: CFArray は NSArray と toll-free bridged である。要素は、使う前に下の
    // `downcast` で確認する。`list` は `arr` より長く生きる。
    let arr: &NSArray<AnyObject> = unsafe { &*(&*list as *const CFArray).cast() };
    arr.iter()
        .filter_map(|o| o.downcast::<NSDictionary>().ok())
        .filter_map(|d| parse_window(&d))
        .collect()
}

/// 辞書のキーとして使う CF 文字列の定数。
fn key(s: &CFString) -> &AnyObject {
    // SAFETY: CFString は NSString と toll-free bridged で、オブジェクトである。
    unsafe { &*(s as *const CFString).cast::<AnyObject>() }
}

fn number(d: &NSDictionary, k: &AnyObject) -> Option<Retained<NSNumber>> {
    d.objectForKey(k)?.downcast::<NSNumber>().ok()
}

fn parse_window(d: &NSDictionary) -> Option<WinInfo> {
    // SAFETY (statics): kCGWindow* のキーは CoreGraphics がエクスポートする定数の
    // CFString で、プロセスが生きている間ずっと有効である。
    let (k_num, k_pid, k_layer, k_bounds, k_owner) = unsafe {
        (
            key(kCGWindowNumber),
            key(kCGWindowOwnerPID),
            key(kCGWindowLayer),
            key(kCGWindowBounds),
            key(kCGWindowOwnerName),
        )
    };
    // SAFETY: 上と同じ。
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
    // alpha がなければ、普通の不透明なウィンドウを意味する。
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

/// 最前面のアプリ。システムの答え(`NSWorkspace`。メインスレッドがループを回している
/// 間は最新で、CLI は常にそうしている)、なければ最前面の可視ウィンドウの所有者。
/// ウィンドウ一覧だけだと、全画面の透明なヘルパーウィンドウが最前面に「いる」ことに
/// なってしまっていた。
pub fn frontmost_app() -> Option<AppInfo> {
    autoreleasepool(|_| frontmost(&[]))
}

pub fn frontmost_app_label() -> Option<String> {
    autoreleasepool(|_| {
        let front = frontmost(&[])?;
        let stem = app_by_pid(front.pid)
            .and_then(|app| app.bundleURL())
            .and_then(|u| u.lastPathComponent())
            .map(|s| s.to_string())
            .map(|s| s.strip_suffix(".app").map(str::to_owned).unwrap_or(s));
        Some(crate::app_label(&front.name, stem.as_deref()))
    })
}

/// pid が `skip_pids` に含まれない最前面のアプリ。システムの最前面のアプリが飛ばされ
/// なければそれ、そうでなければ、飛ばされた pid が所有しない最前面の可視の通常
/// ウィンドウの所有者。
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

/// `pid` の親 pid。カーネルのプロセステーブルから得る。
fn parent_pid(pid: i32) -> Option<i32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdshortinfo>();
    let size_c = libc::c_int::try_from(size).ok()?;
    // SAFETY: `info` は、PROC_PIDT_SHORTBSDINFO 用のちょうど `size` バイトの書き込み
    // 可能なバッファで、呼び出しはそれ以上を書き込まず、書き込んだバイト数を返す。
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
    // SAFETY: カーネルが構造体全体を埋めた(上で確認済み)。中身は単なる整数と
    // バイト配列で、どのビットパターンでも有効である。
    let info = unsafe { info.assume_init() };
    i32::try_from(info.pbsi_ppid).ok()
}

/// `pid` にある通常(Dock にある)アプリ。ヘルパーとエージェントはターミナルではない。
fn regular_app(pid: i32) -> Option<AppInfo> {
    let app = app_by_pid(pid)?;
    (app.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .then(|| info(&app, ""))
        .flatten()
}

/// この bundle identifier を持つ、最初の実行中のアプリ。
fn running_by_bundle(id: &str) -> Option<AppInfo> {
    let apps =
        NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(id));
    apps.iter().find_map(|a| info(&a, ""))
}

/// このプロセスを動かしているターミナルアプリ([`crate::host_terminal`] を参照)。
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

/// [`activate_app`] が、前面に出す各方法の効果が現れるのを待つ時間。
const ACTIVATE_WAIT: Duration = Duration::from_millis(400);
/// `open` が依頼を LaunchServices に渡すのにかけてよい時間。
const OPEN_WAIT: Duration = Duration::from_secs(2);
const OPEN_BIN: &str = "/usr/bin/open";

/// `pid` がいま最前面にあるか。どちらの情報源でもよい(システムの答えは、ウィンドウ
/// サーバーより少し遅れることがあり、ウィンドウのないアプリは、ウィンドウ一覧には
/// 決して現れない)。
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

/// `open` で、LaunchServices にアプリを前面に出すよう頼む。システムは、これを
/// バックグラウンドのプロセスからでも受け付ける。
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

/// [`crate::activate_app`] を参照。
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
    // macOS 14 以降、activate は協調的である。アクティブなアプリでないプロセス(こちらは
    // ターミナルの中で動いている)からの依頼は、無視されることがある。LaunchServices は
    // `open` で activate する。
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
    // SAFETY: 引数なし。Boolean を返す。
    unsafe { AXIsProcessTrusted() != 0 }
}

/// プロンプトを出さずに、システムがマイクのアクセスについて答えること。
pub(crate) fn microphone_status() -> Option<AVAuthorizationStatus> {
    // SAFETY: AVMediaTypeAudio は AVFoundation がエクスポートする定数の NSString である。
    let media = unsafe { AVMediaTypeAudio }?;
    // SAFETY: AVMediaTypeAudio は受け付けられる2つのメディア型の1つなので、呼び出しは
    // 例外を投げない。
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

/// Screen Recording の事前チェック。あくまでヒント。ターミナルから実行するツールでは、
/// ScreenCaptureKit が許可することと食い違うことがある。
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
        // SAFETY: NSDictionary は CFDictionary と toll-free bridged である。辞書は
        // このクロージャの終わりまで生きていて、呼び出しはそれを保持しない。
        unsafe { AXIsProcessTrustedWithOptions(ptr.cast()) != 0 }
    })
}

pub fn request_microphone(wait: Duration) -> Option<bool> {
    autoreleasepool(|_| {
        let status = microphone_status()?;
        if status != AVAuthorizationStatus::NotDetermined {
            return microphone_answer(Some(status));
        }
        // SAFETY: `microphone_status` と同じ。
        let media = unsafe { AVMediaTypeAudio }?;
        let (tx, rx) = mpsc::sync_channel::<bool>(1);
        // 任意のキューで1回だけ呼ばれ、ユーザーの答えを受け取る。
        let handler = RcBlock::new(move |granted: Bool| {
            let _ = tx.try_send(granted.as_bool());
        });
        // SAFETY: 有効なメディア型と、宣言されたシグネチャに合うヒープ上のブロック。
        // AVFoundation はそのブロックをコピーする。
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &handler) };
        rx.recv_timeout(wait).ok()
    })
}

pub fn secure_input_active() -> bool {
    // SAFETY: 引数なし。Boolean を返す。
    unsafe { IsSecureEventInputEnabled() != 0 }
}
