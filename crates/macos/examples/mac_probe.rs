//! Probes for the checks in `docs/MAC-TESTPLAN.md` that the `vsa` binary
//! cannot show yet (the CLI does not print these values). Run on a Mac:
//!
//! - `cargo run -p vsa-macos --example mac_probe -- apps 20`: once a second
//!   for 20 s, the frontmost app, the default Background target and the
//!   terminal that runs this process (pid, bundle identifier, name).
//! - `cargo run -p vsa-macos --example mac_probe -- activate PID`: bring an
//!   app forward the way a confirmation will, and say whether it came.
//! - `cargo run -p vsa-macos --example mac_probe -- type "text"`: after 3 s,
//!   type the text system-wide through the input-source switch and settle
//!   (give the user's input source back), as a `type` command does.
//! - `cargo run -p vsa-macos --example mac_probe -- type-to PID "text"`: the
//!   same, posted to one process (Background mode's fallback).
//! - `cargo run -p vsa-macos --example mac_probe -- perms`: what a drive run
//!   with voice would still need.
//! - `cargo run -p vsa-macos --example mac_probe -- grab FILE.png`: one
//!   ScreenCaptureKit picture of the display under the pointer, as the
//!   capturer takes it (1280 px long edge), saved as PNG.
//!
//! The main thread services the main queue (as the CLI does) while the
//! probe works on a second thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use vsa_macos::{AppInfo, CgEventBackend, GrabOptions, PermissionNeeds, ScreenshotGrabber};
use vsa_types::event::{InputBackend, OsEvent, PostTarget};
use vsa_types::frame::{RawImage, ScreenGrabber};
use vsa_types::key::Modifiers;

fn show(label: &str, app: Option<AppInfo>) {
    match app {
        Some(a) => println!(
            "{label}: pid {} bundle {} name {:?}",
            a.pid,
            a.bundle_id.as_deref().unwrap_or("-"),
            vsa_types::text::escape_hidden(&a.name)
        ),
        None => println!("{label}: none"),
    }
}

fn apps(seconds: u64) {
    show("host terminal", vsa_macos::host_terminal());
    for _ in 0..seconds {
        show("frontmost", vsa_macos::frontmost_app());
        show("default target", vsa_macos::default_target_app());
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn type_text(target: PostTarget, text: &str) {
    let mut backend = match CgEventBackend::new() {
        Ok(b) => b,
        Err(e) => {
            println!("no input backend: {e}");
            return;
        }
    };
    match target {
        PostTarget::Process(pid) => println!(
            "typing in 3 s into pid {pid}: leave another app in front (that app must not get it)"
        ),
        PostTarget::Hid => println!("typing in 3 s: click the app that should receive it"),
    }
    std::thread::sleep(Duration::from_secs(3));
    let units: Vec<char> = text.chars().collect();
    for chunk in units.chunks(10) {
        let event = OsEvent::Unicode {
            text: chunk.iter().collect(),
            flags: Modifiers::empty(),
        };
        if let Err(e) = backend.post(&event, target) {
            println!("refused: {e}");
            break;
        }
    }
    backend.settle();
    println!("settled; look at the input menu now and type something yourself");
    std::thread::sleep(Duration::from_secs(1));
}

fn perms() {
    let needs = PermissionNeeds {
        screen_recording: true,
        accessibility: true,
        input_monitoring: true,
        microphone: true,
    };
    let missing = vsa_macos::missing_permissions(&vsa_macos::permissions(), &needs);
    if missing.is_empty() {
        println!("nothing missing");
    }
    for m in missing {
        println!("missing: {} ({})", m.name, m.settings_pane);
    }
}

fn grab(path: &str) {
    let Some(display) = vsa_macos::display_under_cursor() else {
        println!("no display");
        return;
    };
    let started = std::time::Instant::now();
    let mut grabber = match ScreenshotGrabber::new(display, GrabOptions::default()) {
        Ok(g) => g,
        Err(e) => {
            println!("no grabber: {e}");
            return;
        }
    };
    let mut out = RawImage {
        width: 0,
        height: 0,
        rgba: Vec::new(),
    };
    if let Err(e) = grabber.grab_into(1280, &mut out) {
        println!("grab failed after {:?}: {e}", started.elapsed());
        return;
    }
    println!("{}x{} in {:?}", out.width, out.height, started.elapsed());
    match image::save_buffer(
        path,
        &out.rgba,
        out.width,
        out.height,
        image::ExtendedColorType::Rgba8,
    ) {
        Ok(()) => println!("saved {path}"),
        Err(e) => println!("cannot save: {e}"),
    }
}

fn run(args: Vec<String>) {
    let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    match arg(1) {
        "apps" => apps(arg(2).parse().unwrap_or(10)),
        "activate" => match arg(2).parse::<i32>() {
            Ok(pid) => println!("in front: {}", vsa_macos::activate_app(pid)),
            Err(_) => println!("activate needs a pid"),
        },
        "type" => type_text(PostTarget::Hid, arg(2)),
        "type-to" => match arg(2).parse::<i32>() {
            Ok(pid) => type_text(PostTarget::Process(pid), arg(3)),
            Err(_) => println!("type-to needs a pid and a text"),
        },
        "perms" => perms(),
        "grab" => grab(arg(2)),
        _ => println!(
            "usage: mac_probe apps [SECONDS] | activate PID | type TEXT | type-to PID TEXT | perms | grab FILE.png"
        ),
    }
}

/// Sets the flag when dropped, so the main loop ends even when the worker
/// panics.
struct Done(Arc<AtomicBool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn main() {
    vsa_macos::warm_keyboard_layout();
    let done = Arc::new(AtomicBool::new(false));
    let guard = Done(Arc::clone(&done));
    let args: Vec<String> = std::env::args().collect();
    let worker = std::thread::spawn(move || {
        let _guard = guard;
        run(args);
    });
    vsa_macos::run_main_queue(|| done.load(Ordering::SeqCst));
    let _ = worker.join();
}
