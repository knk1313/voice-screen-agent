//! `docs/MAC-TESTPLAN.md` のチェックのうち、`vsa` バイナリではまだ確認できないもの
//! (CLI がこれらの値を表示しない)向けのプローブ。Mac で実行する:
//!
//! - `cargo run -p vsa-macos --example mac_probe -- apps 20`: 20秒間、1秒ごとに、
//!   最前面のアプリ、Background のデフォルトの対象、このプロセスを動かしている
//!   ターミナル(pid、bundle identifier、名前)を表示する。
//! - `cargo run -p vsa-macos --example mac_probe -- activate PID`: 確認のときと同じ
//!   方法でアプリを前面に出し、前面に来たかを報告する。
//! - `cargo run -p vsa-macos --example mac_probe -- type "text"`: 3秒後に、入力ソースの
//!   切り替えを通してシステム全体にテキストを入力し、`type` コマンドと同じように
//!   settle する(ユーザーの入力ソースを返す)。
//! - `cargo run -p vsa-macos --example mac_probe -- type-to PID "text"`: 同じことを、
//!   1つのプロセスに post して行う(Background モードのフォールバック)。
//! - `cargo run -p vsa-macos --example mac_probe -- displays`: つながっているディスプレイ、
//!   操作するウィンドウがあるディスプレイ、切り替えて撮る時間(画像は保存しない)
//! - `cargo run -p vsa-macos --example mac_probe -- motion`: 5秒間の画面の変化を、画面全体と
//!   操作中のアプリのウィンドウの中とで数える(画像は保存しない)
//! - `cargo run -p vsa-macos --example mac_probe -- perms`: 音声つきの drive 実行に、
//!   まだ何が足りないか。
//! - `cargo run -p vsa-macos --example mac_probe -- grab FILE.png`: ポインタの下にある
//!   ディスプレイの ScreenCaptureKit の画像を、capturer が取るのと同じ形(長辺 1280 px)で
//!   1枚取り、PNG として保存する。
//!
//! メインスレッドは(CLI と同じように)メインキューをサービスし、プローブは2つ目の
//! スレッドで動く。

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

/// 操作するウィンドウがあるディスプレイと、それを調べる時間、別のディスプレイに切り替えて
/// 撮る時間。画像は保存しない。
fn displays() {
    let all = vsa_macos::displays();
    for d in &all {
        println!(
            "display {}: {:.0}x{:.0} pt @{}x at {:.0},{:.0}",
            d.display_id, d.width_pt, d.height_pt, d.scale, d.origin_x, d.origin_y
        );
    }
    for _ in 0..5 {
        let started = std::time::Instant::now();
        let front = vsa_macos::frontmost_app_excluding(&[]).map(|a| a.pid);
        let found = vsa_macos::working_display(front, &[]).map(|d| d.display_id);
        println!("working display {found:?} in {:?}", started.elapsed());
    }
    let Some(first) = all.first() else {
        return;
    };
    let mut grabber = match ScreenshotGrabber::new(first.clone(), GrabOptions::default()) {
        Ok(g) => g,
        Err(e) => {
            println!("no grabber: {e}");
            return;
        }
    };
    let switch = grabber.display_switch();
    let mut out = RawImage::empty();
    for d in all.iter().chain(all.iter()) {
        switch.set(d.clone());
        for what in ["first", "next"] {
            let started = std::time::Instant::now();
            match grabber.grab_into(1008, &mut out) {
                Ok(()) => println!(
                    "display {} {what} grab: {}x{} in {:?}",
                    grabber.display().display_id,
                    out.width,
                    out.height,
                    started.elapsed()
                ),
                Err(e) => println!("display {} failed: {e}", d.display_id),
            }
        }
    }
}

/// メインのディスプレイを0.25秒おきに5秒撮り、変わったと判定した回数を、画面全体と、
/// 操作中のアプリのウィンドウの中とで比べる。画像は保存しない。
fn motion() {
    let Some(display) = vsa_macos::displays().into_iter().next() else {
        println!("no display");
        return;
    };
    let mut grabber = match ScreenshotGrabber::new(display.clone(), GrabOptions::default()) {
        Ok(g) => g,
        Err(e) => {
            println!("no grabber: {e}");
            return;
        }
    };
    let front = vsa_macos::frontmost_app().map(|a| a.name);
    println!("front app: {front:?}");
    let auth = vsa_macos::auth_prompt().map(|a| a.name);
    println!("security prompt: {auth:?}");
    let mut gate = vsa_capture::ChangeGate::new(1.5, Duration::from_secs(2));
    let mut out = RawImage::empty();
    let (mut whole, mut focus, mut area_ms) = (0, 0, 0.0_f64);
    let begun = std::time::Instant::now();
    for i in 0..21 {
        let started = std::time::Instant::now();
        if let Err(e) = grabber.grab_into(1008, &mut out) {
            println!("grab failed: {e}");
            return;
        }
        let at = std::time::Instant::now();
        let area = vsa_macos::working_area(&display, out.width, out.height, &[])
            .map(|(include, exclude)| vsa_capture::FocusArea { include, exclude });
        area_ms = area_ms.max(at.elapsed().as_secs_f64() * 1000.0);
        if i == 0 {
            println!("area: {area:?}");
        }
        let d = gate.check_in(&out, begun.elapsed().as_secs_f64(), area.as_ref());
        if i > 0 {
            whole += u32::from(d.changed);
            focus += u32::from(d.changed_in_focus);
        }
        std::thread::sleep(Duration::from_millis(250).saturating_sub(started.elapsed()));
    }
    println!("changed: whole screen {whole}/20, in the working windows {focus}/20");
    println!("reading the windows took at most {area_ms:.1} ms");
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
        "displays" => displays(),
        "motion" => motion(),
        _ => println!(
            "usage: mac_probe apps [SECONDS] | activate PID | type TEXT | type-to PID TEXT | perms | grab FILE.png | displays | motion"
        ),
    }
}

/// drop されるときにフラグを立てる。ワーカーが panic しても、メインのループが終わる
/// ようにするため。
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
