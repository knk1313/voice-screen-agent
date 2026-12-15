//! A grabber that replays image files: for tests, demos and systems without
//! a native capture backend.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use vsa_types::{CaptureError, DisplayGeometry, RawImage, ScreenGrabber};

use crate::scale::resize_into;

/// Cycles through PNG/JPEG files, advancing to the next one every `period`.
/// With a single file (or a zero period) the screen never changes. Files are
/// decoded on demand and the current one is cached.
pub struct ReplayGrabber {
    paths: Vec<PathBuf>,
    period: Duration,
    started: Instant,
    display: DisplayGeometry,
    cached: Option<(usize, RawImage)>,
}

impl ReplayGrabber {
    /// Fails when `paths` is empty or the first file cannot be decoded; the
    /// first image's size defines the reported display (scale 1).
    pub fn new(paths: Vec<PathBuf>, period: Duration) -> Result<Self, CaptureError> {
        let first = paths
            .first()
            .ok_or_else(|| CaptureError::NoDisplay("no replay images given".into()))?;
        let img = load(first)?;
        let display = DisplayGeometry {
            display_id: 0,
            origin_x: 0.0,
            origin_y: 0.0,
            width_pt: f64::from(img.width),
            height_pt: f64::from(img.height),
            scale: 1.0,
        };
        Ok(Self {
            paths,
            period,
            started: Instant::now(),
            display,
            cached: Some((0, img)),
        })
    }

    /// Which file is on screen after `elapsed`.
    fn index_at(&self, elapsed: Duration) -> usize {
        if self.period.is_zero() || self.paths.is_empty() {
            return 0;
        }
        let steps = elapsed.as_nanos() / self.period.as_nanos();
        (steps % self.paths.len() as u128) as usize
    }
}

fn load(path: &PathBuf) -> Result<RawImage, CaptureError> {
    let img = image::open(path)
        .map_err(|e| CaptureError::Failed(format!("{}: {e}", path.display())))?
        .to_rgba8();
    Ok(RawImage {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    })
}

impl ScreenGrabber for ReplayGrabber {
    fn name(&self) -> &str {
        "replay"
    }

    fn display(&self) -> DisplayGeometry {
        self.display.clone()
    }

    fn grab_into(&mut self, max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
        let idx = self.index_at(self.started.elapsed());
        if self.cached.as_ref().is_none_or(|(i, _)| *i != idx) {
            let path = self
                .paths
                .get(idx)
                .ok_or_else(|| CaptureError::Failed("replay index out of range".into()))?;
            self.cached = Some((idx, load(path)?));
        }
        let (_, img) = self
            .cached
            .as_ref()
            .ok_or_else(|| CaptureError::Failed("replay image missing".into()))?;
        if !resize_into(img, max_edge, out) {
            out.width = img.width;
            out.height = img.height;
            out.rgba.clear();
            out.rgba.extend_from_slice(&img.rgba);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vsa-capture-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(dir: &std::path::Path, name: &str, w: u32, h: u32, px: [u8; 3]) -> PathBuf {
        let path = dir.join(name);
        image::RgbImage::from_pixel(w, h, image::Rgb(px))
            .save(&path)
            .unwrap();
        path
    }

    #[test]
    fn index_cycles_by_period() {
        let dir = temp_dir("cycle");
        let paths = vec![
            write_png(&dir, "a.png", 8, 4, [255, 0, 0]),
            write_png(&dir, "b.png", 8, 4, [0, 255, 0]),
            write_png(&dir, "c.png", 8, 4, [0, 0, 255]),
        ];
        let g = ReplayGrabber::new(paths, Duration::from_millis(100)).unwrap();
        let at = |ms| g.index_at(Duration::from_millis(ms));
        assert_eq!(
            [at(0), at(99), at(100), at(250), at(300), at(650)],
            [0, 0, 1, 2, 0, 0]
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn grabs_decoded_pixels_and_display() {
        let dir = temp_dir("grab");
        let p = write_png(&dir, "a.png", 8, 4, [255, 0, 0]);
        let mut g = ReplayGrabber::new(vec![p], Duration::from_millis(10)).unwrap();
        assert_eq!(g.name(), "replay");
        assert_eq!((g.display().width_pt, g.display().scale), (8.0, 1.0));
        let mut img = RawImage::empty();
        for _ in 0..3 {
            g.grab_into(1280, &mut img).unwrap();
            assert_eq!((img.width, img.height), (8, 4));
            assert_eq!(&img.rgba[..4], &[255, 0, 0, 255]);
            std::thread::sleep(Duration::from_millis(12));
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn switches_files_over_time_and_scales_to_max_edge() {
        let dir = temp_dir("switch");
        let paths = vec![
            write_png(&dir, "a.png", 40, 20, [255, 0, 0]),
            write_png(&dir, "b.png", 40, 20, [0, 0, 255]),
        ];
        let mut g = ReplayGrabber::new(paths, Duration::from_millis(40)).unwrap();
        let mut seen = std::collections::HashSet::new();
        let end = Instant::now() + Duration::from_secs(3);
        let mut img = RawImage::empty();
        while seen.len() < 2 && Instant::now() < end {
            g.grab_into(20, &mut img).unwrap();
            assert_eq!((img.width, img.height), (20, 10));
            seen.insert(img.rgba[0]);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(seen.len(), 2, "both files were shown");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn grab_into_reuses_the_buffer_scaled_or_not() {
        let dir = temp_dir("reuse");
        let p = write_png(&dir, "a.png", 40, 20, [9, 9, 9]);
        for max_edge in [1280, 20] {
            let mut g = ReplayGrabber::new(vec![p.clone()], Duration::ZERO).unwrap();
            let mut img = RawImage::empty();
            g.grab_into(max_edge, &mut img).unwrap();
            let ptr = img.rgba.as_ptr();
            for _ in 0..3 {
                g.grab_into(max_edge, &mut img).unwrap();
                assert_eq!(img.rgba.as_ptr(), ptr, "max_edge {max_edge}");
            }
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn single_file_never_changes() {
        let dir = temp_dir("single");
        let p = write_png(&dir, "a.png", 8, 4, [1, 2, 3]);
        let g = ReplayGrabber::new(vec![p], Duration::from_millis(1)).unwrap();
        assert_eq!(g.index_at(Duration::from_secs(99)), 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn errors_for_empty_or_missing_files() {
        assert!(ReplayGrabber::new(vec![], Duration::from_secs(1)).is_err());
        let missing = PathBuf::from("/nonexistent/vsa/none.png");
        assert!(ReplayGrabber::new(vec![missing], Duration::from_secs(1)).is_err());
    }

    #[test]
    fn zero_period_stays_on_first_file() {
        let dir = temp_dir("zero");
        let paths = vec![
            write_png(&dir, "a.png", 4, 4, [1, 1, 1]),
            write_png(&dir, "b.png", 4, 4, [2, 2, 2]),
        ];
        let g = ReplayGrabber::new(paths, Duration::ZERO).unwrap();
        assert_eq!(g.index_at(Duration::from_secs(5)), 0);
        std::fs::remove_dir_all(dir).ok();
    }
}
