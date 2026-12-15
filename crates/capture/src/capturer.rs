//! The capture thread: grab, gate, encode, push.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use vsa_types::{CaptureError, DisplayGeometry, Frame, RawImage, ScreenGrabber, SessionClock};

use crate::gate::ChangeGate;
use crate::ring::FrameRing;
use crate::scale::{encode_jpeg, resized};

/// Capture settings.
#[derive(Clone, Debug)]
pub struct CaptureConfig {
    /// Grabs per second (upper bound; slow grabs lower it).
    pub fps: f64,
    /// Long edge of the frames the model sees.
    pub max_edge: u32,
    pub jpeg_quality: u8,
    /// Change-gate threshold (mean luma difference, 0..255).
    pub threshold: f32,
    /// Keep a frame at least this often even when nothing changed.
    pub heartbeat: Duration,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            fps: 4.0,
            max_edge: 1280,
            jpeg_quality: 70,
            threshold: 1.5,
            heartbeat: Duration::from_secs(2),
        }
    }
}

/// Counters for `vsa capture` and diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaptureStats {
    /// Successful grabs.
    pub grabs: u64,
    /// Frames pushed to the ring.
    pub kept: u64,
    /// Grabs the gate dropped.
    pub dropped: u64,
    /// Failed grabs or encodes.
    pub errors: u64,
    pub last_grab_ms: f64,
    pub last_encode_ms: f64,
    /// Score of the most recent grab.
    pub last_score: f32,
}

#[derive(Default)]
struct Shared {
    stats: Mutex<CaptureStats>,
    last_error: Mutex<Option<String>>,
    /// Stop request plus a condvar so a sleeping thread wakes at once.
    stop: (Mutex<bool>, Condvar),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs the capture loop on its own thread; stops and joins on drop.
pub struct Capturer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Capturer {
    /// Start capturing into `ring`. If the thread cannot be spawned the error
    /// shows up in [`Capturer::last_error`].
    pub fn start(
        grabber: Box<dyn ScreenGrabber>,
        ring: Arc<FrameRing>,
        clock: SessionClock,
        cfg: CaptureConfig,
    ) -> Capturer {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("vsa-capture".into())
            .spawn(move || run(grabber, &ring, clock, &cfg, &worker));
        let thread = match spawned {
            Ok(h) => Some(h),
            Err(e) => {
                *lock(&shared.last_error) = Some(format!("could not start capture thread: {e}"));
                None
            }
        };
        Capturer { shared, thread }
    }

    pub fn stats(&self) -> CaptureStats {
        *lock(&self.shared.stats)
    }

    /// The most recent capture error (sticky: it is not cleared when grabs
    /// recover). A permission error is stored once, with the fix spelled out.
    pub fn last_error(&self) -> Option<String> {
        lock(&self.shared.last_error).clone()
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        {
            *lock(&self.shared.stop.0) = true;
            self.shared.stop.1.notify_all();
        }
        if let Some(h) = self.thread.take() {
            // A panic inside the thread is already contained in `run`.
            let _ = h.join();
        }
    }
}

/// Sleep up to `d`, returning true early if a stop was requested.
fn sleep_or_stop(shared: &Shared, d: Duration) -> bool {
    let deadline = Instant::now() + d;
    let mut stopped = lock(&shared.stop.0);
    while !*stopped {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        stopped = shared
            .stop
            .1
            .wait_timeout(stopped, left)
            .map(|(g, _)| g)
            .unwrap_or_else(|p| p.into_inner().0);
    }
    *stopped
}

fn is_stopped(shared: &Shared) -> bool {
    *lock(&shared.stop.0)
}

/// Everything one grab-gate-push step needs.
struct Pipeline<'a> {
    ring: &'a FrameRing,
    clock: SessionClock,
    cfg: &'a CaptureConfig,
    gate: ChangeGate,
    display: DisplayGeometry,
    /// The one grab buffer, reused for every grab of the session.
    buf: RawImage,
}

impl Pipeline<'_> {
    fn step(
        &mut self,
        grabber: &mut dyn ScreenGrabber,
        shared: &Shared,
    ) -> Result<(), CaptureError> {
        let t = self.clock.now();
        let started = Instant::now();
        grabber.grab_into(self.cfg.max_edge, &mut self.buf)?;
        let grab_ms = started.elapsed().as_secs_f64() * 1000.0;
        // Normally `None`: grabbers already scale to `max_edge`.
        let scaled = resized(&self.buf, self.cfg.max_edge);
        let img = scaled.as_ref().unwrap_or(&self.buf);
        let d = self.gate.check(img, t);
        {
            let mut s = lock(&shared.stats);
            s.grabs += 1;
            s.last_grab_ms = grab_ms;
            s.last_score = d.score;
            if !d.keep {
                s.dropped += 1;
            }
        }
        if !d.keep {
            // Still matches the newest kept frame: lets observers tell "quiet
            // screen" from "stale capture".
            self.ring.mark_verified(t);
            return Ok(());
        }
        let enc_start = Instant::now();
        let jpeg = encode_jpeg(img, self.cfg.jpeg_quality)?;
        let encode_ms = enc_start.elapsed().as_secs_f64() * 1000.0;
        self.ring.push(Frame {
            jpeg,
            width: img.width,
            height: img.height,
            t,
            seq: 0,
            display: Some(self.display.clone()),
            changed: d.changed,
            diff: d.score,
            changed_rect: d.changed_rect,
            label: String::new(),
        });
        let mut s = lock(&shared.stats);
        s.kept += 1;
        s.last_encode_ms = encode_ms;
        Ok(())
    }
}

fn run(
    mut grabber: Box<dyn ScreenGrabber>,
    ring: &FrameRing,
    clock: SessionClock,
    cfg: &CaptureConfig,
    shared: &Shared,
) {
    let fps = if cfg.fps.is_finite() && cfg.fps > 0.0 {
        cfg.fps.max(0.1)
    } else {
        4.0
    };
    let period = Duration::from_secs_f64(1.0 / fps);
    let mut pipe = Pipeline {
        ring,
        clock,
        cfg,
        gate: ChangeGate::new(cfg.threshold, cfg.heartbeat),
        display: grabber.display(),
        buf: RawImage::empty(),
    };
    let mut reported_permission = false;
    while !is_stopped(shared) {
        let started = Instant::now();
        let outcome = catch_unwind(AssertUnwindSafe(|| pipe.step(grabber.as_mut(), shared)));
        let mut wait = period.saturating_sub(started.elapsed());
        let err = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(_) => Some(CaptureError::Failed("screen grabber panicked".into())),
        };
        if let Some(e) = err {
            lock(&shared.stats).errors += 1;
            if matches!(e, CaptureError::Permission(_)) {
                // Report once, and do not hammer the OS while it is denied.
                if !reported_permission {
                    reported_permission = true;
                    *lock(&shared.last_error) = Some(format!(
                        "{e}. Allow screen recording for this app in System Settings > Privacy & Security > Screen Recording, then restart."
                    ));
                }
                wait = wait.max(Duration::from_secs(1));
            } else {
                *lock(&shared.last_error) = Some(e.to_string());
            }
        }
        if sleep_or_stop(shared, wait) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsa_types::FrameFeed;

    fn solid(v: u8) -> RawImage {
        RawImage {
            width: 192,
            height: 120,
            rgba: [v, v, v, 255]
                .iter()
                .copied()
                .cycle()
                .take(192 * 120 * 4)
                .collect(),
        }
    }

    type Script = Arc<Mutex<Vec<Result<RawImage, CaptureError>>>>;

    /// Plays the script in order, then repeats `fallback`.
    struct FakeGrabber {
        script: Script,
        fallback: u8,
        panic_once: bool,
    }

    impl ScreenGrabber for FakeGrabber {
        fn name(&self) -> &str {
            "fake"
        }
        fn display(&self) -> DisplayGeometry {
            DisplayGeometry {
                display_id: 7,
                origin_x: 0.0,
                origin_y: 0.0,
                width_pt: 96.0,
                height_pt: 60.0,
                scale: 2.0,
            }
        }
        fn grab_into(&mut self, _max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
            if std::mem::take(&mut self.panic_once) {
                panic!("boom");
            }
            let mut s = self.script.lock().unwrap();
            *out = if s.is_empty() {
                solid(self.fallback)
            } else {
                s.remove(0)?
            };
            Ok(())
        }
    }

    fn fast_cfg() -> CaptureConfig {
        CaptureConfig {
            fps: 200.0,
            heartbeat: Duration::from_secs(3600),
            ..CaptureConfig::default()
        }
    }

    fn start(
        script: Vec<Result<RawImage, CaptureError>>,
        cfg: CaptureConfig,
        panic_once: bool,
    ) -> (Capturer, Arc<FrameRing>) {
        let ring = Arc::new(FrameRing::new(8));
        let g = FakeGrabber {
            script: Arc::new(Mutex::new(script)),
            fallback: 40,
            panic_once,
        };
        (
            Capturer::start(Box::new(g), Arc::clone(&ring), SessionClock::new(), cfg),
            ring,
        )
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn keeps_changed_frames_and_drops_unchanged_marking_verified() {
        let script = vec![Ok(solid(40)), Ok(solid(40)), Ok(solid(200))];
        let (cap, ring) = start(script, fast_cfg(), false);
        assert!(wait_until(|| cap.stats().grabs >= 6));
        let st = cap.stats();
        assert_eq!(
            st.kept, 3,
            "first frame, the jump to 200 and back to 40: {st:?}"
        );
        assert!(st.dropped >= 3);
        let frames = ring.latest(8);
        assert_eq!(frames.len(), 3);
        assert!(frames[0].changed && frames[1].changed);
        assert_eq!(frames[1].changed_rect.map(|r| (r.w, r.h)), Some((192, 120)));
        assert_eq!((frames[0].width, frames[0].height), (192, 120));
        assert_eq!(frames[0].display.as_ref().map(|d| d.display_id), Some(7));
        let newest = ring.newest().unwrap();
        assert!(
            ring.verified_t().unwrap() > newest.t,
            "dropped grabs mark verified"
        );
        assert_eq!(cap.last_error(), None);
        let img = image::load_from_memory(&newest.jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (192, 120));
    }

    #[test]
    fn heartbeat_keeps_unchanged_frame_as_not_changed() {
        let cfg = CaptureConfig {
            heartbeat: Duration::from_millis(30),
            ..fast_cfg()
        };
        let (cap, ring) = start(vec![], cfg, false);
        assert!(wait_until(|| cap.stats().kept >= 3));
        let frames = ring.latest(8);
        assert!(frames[0].changed);
        assert!(frames[1..].iter().all(|f| !f.changed));
        assert_eq!(ring.latest(8).iter().filter(|f| f.changed).count(), 1);
    }

    #[test]
    fn survives_grab_errors_and_records_last_error() {
        let script = vec![
            Err(CaptureError::Failed("flaky".into())),
            Err(CaptureError::NoDisplay("gone".into())),
            Ok(solid(90)),
        ];
        let (cap, ring) = start(script, fast_cfg(), false);
        assert!(wait_until(|| ring.newest().is_some()));
        let st = cap.stats();
        assert_eq!(st.errors, 2);
        assert!(cap.last_error().unwrap().contains("gone"));
    }

    #[test]
    fn permission_error_is_reported_once_with_the_fix() {
        let script = vec![
            Err(CaptureError::Permission("denied".into())),
            Err(CaptureError::Permission("denied again".into())),
        ];
        let cfg = CaptureConfig {
            fps: 1000.0,
            ..fast_cfg()
        };
        let (cap, ring) = start(script, cfg, false);
        // Backoff after a permission error is one second.
        assert!(wait_until(
            || ring.newest().is_some() || cap.stats().errors >= 2
        ));
        let msg = cap.last_error().unwrap();
        assert!(
            msg.contains("denied") && msg.contains("Screen Recording"),
            "{msg}"
        );
        assert!(!msg.contains("again"));
    }

    #[test]
    fn grabber_panic_is_contained() {
        let (cap, ring) = start(vec![], fast_cfg(), true);
        assert!(wait_until(|| ring.newest().is_some()));
        assert!(cap.last_error().unwrap().contains("panicked"));
    }

    #[test]
    fn stops_promptly_on_drop_even_with_slow_fps() {
        let cfg = CaptureConfig {
            fps: 0.1,
            ..fast_cfg()
        };
        let (cap, ring) = start(vec![], cfg, false);
        assert!(wait_until(|| ring.newest().is_some()));
        let t = Instant::now();
        drop(cap);
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    #[test]
    fn bad_fps_values_fall_back_instead_of_panicking() {
        for fps in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let (cap, ring) = start(vec![], CaptureConfig { fps, ..fast_cfg() }, false);
            assert!(wait_until(|| ring.newest().is_some()), "fps {fps}");
            drop(cap);
        }
    }

    #[test]
    fn oversized_grabs_are_downscaled_to_max_edge() {
        let big = RawImage {
            width: 400,
            height: 200,
            rgba: vec![50; 400 * 200 * 4],
        };
        let cfg = CaptureConfig {
            max_edge: 100,
            ..fast_cfg()
        };
        let (_cap, ring) = start(vec![Ok(big)], cfg, false);
        assert!(wait_until(|| ring.newest().is_some()));
        let f = ring.latest(1).remove(0);
        assert_eq!((f.width, f.height), (100, 50));
    }
}
