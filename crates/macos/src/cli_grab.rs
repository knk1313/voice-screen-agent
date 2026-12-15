//! Fallback screen grabber over `/usr/sbin/screencapture`. Slower than
//! ScreenCaptureKit (a process and a PNG round trip per grab) and it cannot
//! leave our own overlay out, but it needs nothing beyond Screen Recording.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use image::imageops::FilterType;
use vsa_types::fit_size;
use vsa_types::frame::{CaptureError, DisplayGeometry, RawImage, ScreenGrabber};

const SCREENCAPTURE_BIN: &str = "/usr/sbin/screencapture";
const GRAB_TIMEOUT: Duration = Duration::from_secs(10);

/// `screencapture` arguments for one silent PNG of the display's rectangle
/// (global points), cursor included.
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

/// Decode a PNG and scale it so its long edge is at most `max_edge`.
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

/// [`ScreenGrabber`] over `/usr/sbin/screencapture`.
#[derive(Debug)]
pub struct CliGrabber {
    display: DisplayGeometry,
    dir: PathBuf,
}

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

impl CliGrabber {
    pub fn new(display: DisplayGeometry) -> Result<Self, CaptureError> {
        if !Path::new(SCREENCAPTURE_BIN).exists() {
            return Err(CaptureError::Failed(format!(
                "{SCREENCAPTURE_BIN} not found (it exists only on macOS)"
            )));
        }
        Ok(Self {
            display,
            dir: std::env::temp_dir(),
        })
    }

    fn temp_path(&self) -> PathBuf {
        let n = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        self.dir
            .join(format!("vsa-grab-{}-{n}.png", std::process::id()))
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
        _ if status.success() => Err(CaptureError::Permission(
            "screencapture wrote no image; grant Screen Recording in System Settings > \
             Privacy & Security > Screen & System Audio Recording"
                .to_owned(),
        )),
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
    fn missing_binary_is_an_error_off_macos() {
        if !Path::new(SCREENCAPTURE_BIN).exists() {
            assert!(CliGrabber::new(display()).is_err());
        }
    }
}
