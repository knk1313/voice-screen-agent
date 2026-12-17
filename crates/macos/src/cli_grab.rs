//! `/usr/sbin/screencapture` によるフォールバックの画面 grabber。ScreenCaptureKit より
//! 遅く(grab ごとにプロセス起動と PNG の往復が要る)、自分たちのオーバーレイを
//! 除外することもできないが、Screen Recording 以外には何も必要としない。

use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use image::imageops::FilterType;
use vsa_types::fit_size;
use vsa_types::frame::{CaptureError, DisplayGeometry, RawImage, ScreenGrabber};

use crate::DisplaySwitch;

const SCREENCAPTURE_BIN: &str = "/usr/sbin/screencapture";
const GRAB_TIMEOUT: Duration = Duration::from_secs(10);

/// ディスプレイの矩形(グローバルポイント)を、音なしで PNG 1枚にする `screencapture` の
/// 引数。カーソルを含む。
pub fn screencapture_args(display: &DisplayGeometry, out: &Path) -> Vec<OsString> {
    let rect = format!(
        "{},{},{},{}",
        display.origin_x.round() as i64,
        display.origin_y.round() as i64,
        display.width_pt.round().max(1.0) as i64,
        display.height_pt.round().max(1.0) as i64
    );
    vec![
        "-x".into(),
        "-C".into(),
        "-t".into(),
        "png".into(),
        format!("-R{rect}").into(),
        out.as_os_str().to_owned(),
    ]
}

/// PNG をデコードし、長辺が `max_edge` 以下になるよう縮小する。
pub fn decode_and_fit(png: &[u8], max_edge: u32) -> Result<RawImage, CaptureError> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| CaptureError::Failed(format!("screencapture output is not a PNG: {e}")))?
        .to_rgba8();
    let (w, h) = (img.width(), img.height());
    let (tw, th) = fit_size(w, h, max_edge);
    let img = if (tw, th) == (w, h) {
        img
    } else {
        image::imageops::resize(&img, tw, th, FilterType::Triangle)
    };
    Ok(RawImage {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    })
}

/// このユーザーだけが入れて、誰にも予測できない名前を持つディレクトリ。drop されると
/// 削除される。`screencapture` はシンボリックリンクをたどり、既定のモードで書き込む。
/// そのため、共有の一時フォルダにある推測できるパスには、決して書き込ませてはならない。
/// 別のユーザーがそれを先に作っておくと、スクリーンショットを読んだり、偽物を
/// 渡したりできてしまう。
#[derive(Debug)]
pub struct PrivateDir {
    path: PathBuf,
}

/// 未使用のランダムな名前を探す試行回数。
const DIR_ATTEMPTS: u32 = 16;

/// 予測できない64ビット。プロセスのランダムなキーによる SipHash。
fn random_u64(counter: u64) -> u64 {
    let mut h = RandomState::new().build_hasher();
    h.write_u64(counter);
    h.write_u32(std::process::id());
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    h.write_u128(nanos);
    h.finish()
}

impl PrivateDir {
    /// `base` の下に、モード 0700 で `vsa-grab-<random>` を作る。`mkdir` は既存の
    /// エントリ(シンボリックリンクを含む)があると失敗するので、仕込まれたパスが
    /// 再利用されることはない。
    pub fn create_in(base: &Path) -> io::Result<Self> {
        for attempt in 0..DIR_ATTEMPTS {
            let name = format!("vsa-grab-{:016x}", random_u64(u64::from(attempt)));
            let path = base.join(name);
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free name for a private temporary folder",
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// `/usr/sbin/screencapture` による [`ScreenGrabber`]。
///
/// どのウィンドウも除外できない。オーバーレイがオンだと、すべてのフレームに
/// マーカーと pill が写り、変化ゲートが自分たちの描画に反応する。CLI は、この
/// grabber とオーバーレイの併用を拒否する。その場合は [`crate::ScreenshotGrabber`] を
/// 使う。
#[derive(Debug)]
pub struct CliGrabber {
    display: DisplayGeometry,
    switch: DisplaySwitch,
    dir: PrivateDir,
    next: AtomicU64,
}

impl CliGrabber {
    /// Screen Recording が許可されていない場合は [`CaptureError::Permission`] で失敗する。
    /// `screencapture` は、許可がなくても「成功」して壁紙とメニューバーだけを返し、
    /// プランナーが空のデスクトップを相手に操作してしまうため。最初の拒否では、
    /// システムに、このアプリをシステム設定に一覧表示するよう依頼する。
    pub fn new(display: DisplayGeometry) -> Result<Self, CaptureError> {
        if !Path::new(SCREENCAPTURE_BIN).exists() {
            return Err(CaptureError::Failed(format!(
                "{SCREENCAPTURE_BIN} not found (it exists only on macOS)"
            )));
        }
        if !crate::platform::screen_recording_allowed() {
            let _ = crate::platform::request_screen_recording();
            return Err(CaptureError::Permission(PERMISSION_HELP.to_owned()));
        }
        let dir = PrivateDir::create_in(&std::env::temp_dir()).map_err(|e| {
            CaptureError::Failed(format!("cannot create a private temporary folder: {e}"))
        })?;
        Ok(Self {
            display,
            switch: DisplaySwitch::default(),
            dir,
            next: AtomicU64::new(0),
        })
    }

    fn temp_path(&self) -> PathBuf {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        self.dir.path().join(format!("grab-{n}.png"))
    }
}

const PERMISSION_HELP: &str = "grant Screen Recording to this app (System Settings > Privacy & \
     Security > Screen & System Audio Recording), then restart it";

impl CliGrabber {
    /// 撮るディスプレイを変えるハンドル。
    pub fn display_switch(&self) -> DisplaySwitch {
        self.switch.clone()
    }
}

impl ScreenGrabber for CliGrabber {
    fn name(&self) -> &str {
        "screencapture"
    }

    fn display(&self) -> DisplayGeometry {
        self.display.clone()
    }

    fn grab_into(&mut self, max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
        let path = self.temp_path();
        if let Some(display) = self.switch.take() {
            self.display = display;
        }
        let result = run_and_read(&screencapture_args(&self.display, &path), &path);
        let _ = std::fs::remove_file(&path);
        *out = decode_and_fit(&result?, max_edge)?;
        Ok(())
    }
}

fn run_and_read(args: &[OsString], path: &Path) -> Result<Vec<u8>, CaptureError> {
    let mut child = Command::new(SCREENCAPTURE_BIN)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| CaptureError::Failed(format!("cannot run screencapture: {e}")))?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() >= GRAB_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CaptureError::Failed("screencapture timed out".to_owned()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(CaptureError::Failed(format!("screencapture: {e}"))),
        }
    };
    match std::fs::read(path) {
        Ok(bytes) if !bytes.is_empty() => Ok(bytes),
        _ if status.success() => Err(CaptureError::Permission(format!(
            "screencapture wrote no image; {PERMISSION_HELP}"
        ))),
        _ => Err(CaptureError::Failed(format!(
            "screencapture failed ({status})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display() -> DisplayGeometry {
        DisplayGeometry {
            display_id: 2,
            origin_x: -1440.0,
            origin_y: 0.0,
            width_pt: 1440.0,
            height_pt: 900.0,
            scale: 2.0,
        }
    }

    #[test]
    fn arguments_capture_the_display_rect() {
        let args = screencapture_args(&display(), Path::new("/tmp/a b.png"));
        let args: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "-x",
                "-C",
                "-t",
                "png",
                "-R-1440,0,1440,900",
                "/tmp/a b.png"
            ]
        );
    }

    #[test]
    fn decodes_and_downscales_png() {
        let img = image::RgbaImage::from_pixel(400, 200, image::Rgba([10, 20, 30, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let raw = decode_and_fit(&png, 100).unwrap();
        assert_eq!((raw.width, raw.height), (100, 50));
        assert_eq!(raw.rgba.len(), 100 * 50 * 4);
        assert_eq!(&raw.rgba[..4], &[10, 20, 30, 255]);
        let same = decode_and_fit(&png, 1280).unwrap();
        assert_eq!((same.width, same.height), (400, 200));
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(
            decode_and_fit(b"nope", 10),
            Err(CaptureError::Failed(_))
        ));
    }

    #[test]
    fn private_dir_is_owner_only_unique_and_removed() {
        let base = std::env::temp_dir();
        let a = PrivateDir::create_in(&base).unwrap();
        let b = PrivateDir::create_in(&base).unwrap();
        assert_ne!(a.path(), b.path());
        assert!(a.path().is_dir());
        let name = a.path().file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("vsa-grab-") && name.len() == "vsa-grab-".len() + 16);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(a.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        std::fs::write(a.path().join("grab-0.png"), b"x").unwrap();
        let path = a.path().to_path_buf();
        drop(a);
        assert!(!path.exists());
    }

    #[test]
    fn names_are_not_derived_from_the_pid_alone() {
        assert_ne!(random_u64(0), random_u64(0));
        assert!(PrivateDir::create_in(Path::new("/nonexistent/vsa")).is_err());
    }

    #[test]
    fn missing_binary_is_an_error_off_macos() {
        if !Path::new(SCREENCAPTURE_BIN).exists() {
            assert!(CliGrabber::new(display()).is_err());
        }
    }
}
