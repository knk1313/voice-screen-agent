//! The capture thread: grab, gate, encode, push.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use vsa_types::{CaptureError, DisplayGeometry, Frame, RawImage, ScreenGrabber, SessionClock};

use crate::gate::ChangeGate;
use crate::ring::FrameRing;
use crate::scale::{encode_jpeg_with, resize_into};

/// Capture settings.
#[derive(Clone, Debug)]
pub struct CaptureConfig {
    /// Grabs per second while active (upper bound; slow grabs lower it).
    pub fps: f64,
    /// Grabs per second while idle (see [`Capturer::set_active`]); never
    /// above `fps`.
    pub idle_fps: f64,
    /// Long edge of the frames the model sees.
    pub max_edge: u32,
    pub jpeg_quality: u8,
    /// Change-gate threshold (mean luma difference, 0..255).
    pub threshold: f32,
    /// Keep a frame at least this often even when nothing changed.
    pub heartbeat: Duration,
    /// How long dropping a [`Capturer`] waits for a grab in progress before
    /// it leaves the thread to finish on its own (a grab can hang).
    pub join_wait: Duration,
    /// Pause after a permission error, so a denied grab does not hammer the
    /// OS.
    pub permission_backoff: Duration,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            fps: 4.0,
            idle_fps: 1.0,
            max_edge: 1280,
            jpeg_quality: 70,
            threshold: 1.5,
            heartbeat: Duration::from_secs(2),
            join_wait: Duration::from_secs(2),
            permission_backoff: Duration::from_secs(1),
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
    /// Stop request and wake-up flag, plus a condvar so a sleeping thread
    /// wakes at once.
    ctl: (Mutex<Ctl>, Condvar),
    /// True while capture runs at `idle_fps`. Capture starts active.
    idle: AtomicBool,
}

#[derive(Default)]
struct Ctl {
    stop: bool,
    /// Set when the capture rate went up: cut the current sleep short.
    wake: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs the capture loop on its own thread; stops and joins on drop.
pub struct Capturer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    join_wait: Duration,
}

impl Capturer {
    /// Start capturing into `ring`. If the thread cannot be spawned the error
    /// shows up in [`Capturer::last_failure`].
    pub fn start(
        grabber: Box<dyn ScreenGrabber>,
        ring: Arc<FrameRing>,
        clock: SessionClock,
        cfg: CaptureConfig,
    ) -> Capturer {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        let join_wait = cfg.join_wait;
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
        Capturer {
            shared,
            thread,
            join_wait,
        }
    }

    pub fn stats(&self) -> CaptureStats {
        *lock(&self.shared.stats)
    }

    /// Switch between the configured `fps` (`true`, the start-up state) and
    /// `idle_fps` (`false`). Becoming active wakes the thread at once instead
    /// of waiting out an idle period.
    pub fn set_active(&self, active: bool) {
        let was_idle = self.shared.idle.swap(!active, Ordering::SeqCst);
        if active && was_idle {
            lock(&self.shared.ctl.0).wake = true;
            self.shared.ctl.1.notify_all();
        }
    }

    /// The most recent capture failure of the session, for its summary
    /// (sticky: it is not cleared when grabs recover, unlike
    /// [`vsa_types::FrameFeed::last_error`], which says whether capture is
    /// failing right now). A permission error is stored once, with the fix
    /// spelled out.
    pub fn last_failure(&self) -> Option<String> {
        lock(&self.shared.last_error).clone()
    }
}

impl Drop for Capturer {
    fn drop(&mut self) {
        {
            lock(&self.shared.ctl.0).stop = true;
            self.shared.ctl.1.notify_all();
        }
        if let Some(h) = self.thread.take() {
            // A grab can hang (a stuck system capture call): never block
            // shutdown on it. The thread stops after that grab returns.
            let end = Instant::now() + self.join_wait;
            while !h.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            if h.is_finished() {
                // A panic inside the thread is already contained in `run`.
                let _ = h.join();
            }
        }
    }
}

/// Sleep up to `d`, returning true early if a stop was requested. A wake-up
/// (capture became active) ends the sleep early but is not a stop.
fn sleep_or_stop(shared: &Shared, d: Duration) -> bool {
    let deadline = Instant::now() + d;
    let mut ctl = lock(&shared.ctl.0);
    while !ctl.stop && !ctl.wake {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        ctl = shared
            .ctl
            .1
            .wait_timeout(ctl, left)
            .map(|(g, _)| g)
            .unwrap_or_else(|p| p.into_inner().0);
    }
    ctl.wake = false;
    ctl.stop
}

fn is_stopped(shared: &Shared) -> bool {
    lock(&shared.ctl.0).stop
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
    /// Downscale target for grabbers that ignore `max_edge`; reused.
    scaled: RawImage,
    /// RGB scratch for the JPEG encoder; reused.
    rgb: Vec<u8>,
    /// The last encoded frame's JPEG and size, shared by unchanged heartbeats.
    prev_jpeg: Option<(Bytes, u32, u32)>,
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
        // The grabber may have followed a resolution or arrangement change:
        // frames carry the geometry of the grab they came from.
        self.display = grabber.display();
        let grab_ms = started.elapsed().as_secs_f64() * 1000.0;
        // Normally `None`: grabbers already scale to `max_edge`.
        let img = if resize_into(&self.buf, self.cfg.max_edge, &mut self.scaled) {
            &self.scaled
        } else {
            &self.buf
        };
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
        // A heartbeat of an unchanged screen of the same size is the same
        // picture: share the previous JPEG instead of encoding again.
        let reused = self
            .prev_jpeg
            .as_ref()
            .filter(|(_, w, h)| !d.changed && (*w, *h) == (img.width, img.height))
            .map(|(jpeg, _, _)| jpeg.clone());
        let enc_start = Instant::now();
        let encoded = reused.is_none();
        let jpeg = match reused {
            Some(jpeg) => jpeg,
            None => {
                let jpeg = encode_jpeg_with(img, self.cfg.jpeg_quality, &mut self.rgb)?;
                self.prev_jpeg = Some((jpeg.clone(), img.width, img.height));
                jpeg
            }
        };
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
        if encoded {
            s.last_encode_ms = encode_ms;
        }
        Ok(())
    }
}

fn sanitized_fps(fps: f64, default: f64) -> f64 {
    if fps.is_finite() && fps > 0.0 {
        fps.max(0.1)
    } else {
        default
    }
}

fn run(
    mut grabber: Box<dyn ScreenGrabber>,
    ring: &FrameRing,
    clock: SessionClock,
    cfg: &CaptureConfig,
    shared: &Shared,
) {
    let fps = sanitized_fps(cfg.fps, 4.0);
    let period = Duration::from_secs_f64(1.0 / fps);
    let idle_period = Duration::from_secs_f64(1.0 / sanitized_fps(cfg.idle_fps, 1.0).min(fps));
    let mut pipe = Pipeline {
        ring,
        clock,
        cfg,
        gate: ChangeGate::new(cfg.threshold, cfg.heartbeat),
        display: grabber.display(),
        buf: RawImage::empty(),
        scaled: RawImage::empty(),
        rgb: Vec::new(),
        prev_jpeg: None,
    };
    let mut reported_permission = false;
    while !is_stopped(shared) {
        let started = Instant::now();
        let outcome = catch_unwind(AssertUnwindSafe(|| pipe.step(grabber.as_mut(), shared)));
        let period = if shared.idle.load(Ordering::SeqCst) {
            idle_period
        } else {
            period
        };
        let mut wait = period.saturating_sub(started.elapsed());
        let err = match outcome {
            Ok(Ok(())) => {
                ring.set_error(None);
                None
            }
            Ok(Err(e)) => Some(e),
            Err(_) => Some(CaptureError::Failed("screen grabber panicked".into())),
        };
        if let Some(e) = err {
            lock(&shared.stats).errors += 1;
            if matches!(e, CaptureError::Permission(_)) {
                // Report once, and do not hammer the OS while it is denied.
                let msg = format!(
                    "{e}. Allow screen recording for this app in System Settings > Privacy & Security > Screen Recording, then restart."
                );
                if !reported_permission {
                    reported_permission = true;
                    *lock(&shared.last_error) = Some(msg.clone());
                }
                ring.set_error(Some(msg));
                wait = wait.max(cfg.permission_backoff);
            } else {
                let msg = e.to_string();
                *lock(&shared.last_error) = Some(msg.clone());
                ring.set_error(Some(msg));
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
    use std::sync::atomic::AtomicUsize;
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

    /// Fills the caller's buffer in place and records where it lives; fails
    /// while `fail` is set.
    struct ReuseGrabber {
        ptrs: Arc<Mutex<Vec<usize>>>,
        fail: Arc<AtomicBool>,
        grabs: Arc<AtomicUsize>,
    }

    impl ScreenGrabber for ReuseGrabber {
        fn name(&self) -> &str {
            "reuse"
        }
        fn display(&self) -> DisplayGeometry {
            FakeGrabber {
                script: Arc::default(),
                fallback: 0,
                panic_once: false,
            }
            .display()
        }
        fn grab_into(&mut self, _max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
            self.grabs.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(CaptureError::Failed("display asleep".into()));
            }
            lock(&self.ptrs).push(out.rgba.as_ptr() as usize);
            out.width = 192;
            out.height = 120;
            out.rgba.clear();
            out.rgba.resize(192 * 120 * 4, 40);
            Ok(())
        }
    }

    fn start_reuse(
        cfg: CaptureConfig,
        fail: bool,
    ) -> (Capturer, Arc<FrameRing>, Arc<ReuseGrabber2>) {
        let ring = Arc::new(FrameRing::new(8));
        let probe = Arc::new(ReuseGrabber2 {
            ptrs: Arc::default(),
            fail: Arc::new(AtomicBool::new(fail)),
            grabs: Arc::default(),
        });
        let g = ReuseGrabber {
            ptrs: Arc::clone(&probe.ptrs),
            fail: Arc::clone(&probe.fail),
            grabs: Arc::clone(&probe.grabs),
        };
        (
            Capturer::start(Box::new(g), Arc::clone(&ring), SessionClock::new(), cfg),
            ring,
            probe,
        )
    }

    /// Test-side handles onto a [`ReuseGrabber`].
    struct ReuseGrabber2 {
        ptrs: Arc<Mutex<Vec<usize>>>,
        fail: Arc<AtomicBool>,
        grabs: Arc<AtomicUsize>,
    }

    fn fast_cfg() -> CaptureConfig {
        CaptureConfig {
            fps: 200.0,
            heartbeat: Duration::from_secs(3600),
            join_wait: Duration::from_millis(50),
            permission_backoff: Duration::from_millis(50),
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
        assert_eq!(cap.last_failure(), None);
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
        assert!(cap.last_failure().unwrap().contains("gone"));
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
        // Backoff after a permission error is `permission_backoff`.
        assert!(wait_until(
            || ring.newest().is_some() || cap.stats().errors >= 2
        ));
        let msg = cap.last_failure().unwrap();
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
        assert!(cap.last_failure().unwrap().contains("panicked"));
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

    /// Reports a display that changes after the first grab; the second
    /// grab blocks until released when `block` is set.
    struct MovingGrabber {
        grabs: Arc<AtomicUsize>,
        block: Option<Arc<(Mutex<bool>, Condvar)>>,
    }

    impl ScreenGrabber for MovingGrabber {
        fn name(&self) -> &str {
            "moving"
        }
        fn display(&self) -> DisplayGeometry {
            let mut d = FakeGrabber {
                script: Arc::default(),
                fallback: 0,
                panic_once: false,
            }
            .display();
            if self.grabs.load(Ordering::SeqCst) >= 2 {
                d.display_id = 9;
                d.width_pt = 200.0;
            }
            d
        }
        fn grab_into(&mut self, _max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
            let n = self.grabs.fetch_add(1, Ordering::SeqCst);
            if n >= 1
                && let Some(b) = &self.block
            {
                let mut released = lock(&b.0);
                while !*released {
                    released = b.1.wait(released).unwrap_or_else(|p| p.into_inner());
                }
            }
            *out = solid(if n.is_multiple_of(2) { 40 } else { 200 });
            Ok(())
        }
    }

    #[test]
    fn frames_follow_a_display_change() {
        let ring = Arc::new(FrameRing::new(8));
        let g = MovingGrabber {
            grabs: Arc::default(),
            block: None,
        };
        let cap = Capturer::start(
            Box::new(g),
            Arc::clone(&ring),
            SessionClock::new(),
            fast_cfg(),
        );
        assert!(wait_until(|| ring.latest(8).len() >= 2));
        let frames = ring.latest(8);
        assert_eq!(frames[0].display.as_ref().map(|d| d.display_id), Some(7));
        let last = frames.last().and_then(|f| f.display.clone()).unwrap();
        assert_eq!((last.display_id, last.width_pt), (9, 200.0));
        drop(cap);
    }

    #[test]
    fn drop_does_not_wait_forever_for_a_stuck_grab() {
        let ring = Arc::new(FrameRing::new(8));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let grabs = Arc::new(AtomicUsize::new(0));
        let g = MovingGrabber {
            grabs: Arc::clone(&grabs),
            block: Some(Arc::clone(&gate)),
        };
        let cap = Capturer::start(
            Box::new(g),
            Arc::clone(&ring),
            SessionClock::new(),
            fast_cfg(),
        );
        assert!(wait_until(|| grabs.load(Ordering::SeqCst) >= 2));
        let t = Instant::now();
        drop(cap);
        let took = t.elapsed();
        assert!(
            took >= Duration::from_millis(50) && took < Duration::from_secs(1),
            "{took:?}"
        );
        // Let the detached thread finish.
        *lock(&gate.0) = true;
        gate.1.notify_all();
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

    #[test]
    fn heartbeat_frame_shares_the_previous_jpeg() {
        let cfg = CaptureConfig {
            heartbeat: Duration::from_millis(30),
            ..fast_cfg()
        };
        let (cap, ring) = start(vec![], cfg, false);
        assert!(wait_until(|| cap.stats().kept >= 4));
        let frames = ring.latest(8);
        let first = &frames[0];
        assert!(first.changed);
        for f in &frames[1..] {
            assert!(!f.changed);
            assert_eq!(f.jpeg.as_ptr(), first.jpeg.as_ptr(), "no re-encode");
            assert_eq!(f.jpeg, first.jpeg);
            assert!(f.seq > first.seq && f.t > first.t);
        }
    }

    #[test]
    fn size_change_on_heartbeat_encodes_again() {
        let small = RawImage {
            width: 96,
            height: 60,
            rgba: vec![40; 96 * 60 * 4],
        };
        let cfg = CaptureConfig {
            heartbeat: Duration::from_millis(30),
            ..fast_cfg()
        };
        let (cap, ring) = start(vec![Ok(solid(40)), Ok(small)], cfg, false);
        assert!(wait_until(|| cap.stats().kept >= 2));
        let frames = ring.latest(8);
        assert_ne!(frames[0].jpeg.as_ptr(), frames[1].jpeg.as_ptr());
        assert_eq!((frames[1].width, frames[1].height), (96, 60));
    }

    #[test]
    fn grab_buffer_is_reused_for_every_grab() {
        let (cap, _ring, probe) = start_reuse(fast_cfg(), false);
        assert!(wait_until(|| cap.stats().grabs >= 6));
        let ptrs = lock(&probe.ptrs).clone();
        let later = &ptrs[1..];
        assert!(later.len() >= 4);
        assert!(later.iter().all(|p| *p == later[0]), "{ptrs:?}");
    }

    #[test]
    fn set_active_switches_rate_and_wakes_at_once() {
        // The slowest idle rate (0.1 per second, a 10 s period): idle grabs
        // are rare whatever the load, and only an immediate wake can deliver
        // more grabs within the 5 s `wait_until` bound.
        let cfg = CaptureConfig {
            idle_fps: 0.1,
            ..fast_cfg()
        };
        let (cap, ring, probe) = start_reuse(cfg, false);
        cap.set_active(false);
        assert!(wait_until(|| ring.newest().is_some()));
        let idle_grabs = probe.grabs.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        let after = probe.grabs.load(Ordering::SeqCst);
        // At most the grab that was under way when the switch came.
        assert!(after <= idle_grabs + 1, "idle: {idle_grabs} -> {after}");
        cap.set_active(true);
        assert!(wait_until(
            || probe.grabs.load(Ordering::SeqCst) >= after + 5
        ));
    }

    #[test]
    fn idle_fps_above_fps_is_capped_and_bad_values_fall_back() {
        for idle_fps in [1000.0, 0.0, f64::NAN] {
            let cfg = CaptureConfig {
                fps: 20.0,
                idle_fps,
                ..fast_cfg()
            };
            let (cap, ring, _probe) = start_reuse(cfg, false);
            cap.set_active(false);
            assert!(
                wait_until(|| ring.newest().is_some()),
                "idle_fps {idle_fps}"
            );
            let t = Instant::now();
            drop(cap);
            assert!(t.elapsed() < Duration::from_secs(1));
        }
    }

    #[test]
    fn ring_last_error_is_set_while_failing_and_cleared_on_recovery() {
        let (cap, ring, probe) = start_reuse(fast_cfg(), true);
        assert!(wait_until(|| ring.last_error().is_some()));
        assert!(ring.last_error().unwrap().contains("display asleep"));
        assert!(ring.newest().is_none());
        probe.fail.store(false, Ordering::SeqCst);
        assert!(wait_until(|| ring.last_error().is_none()));
        assert!(wait_until(|| ring.newest().is_some()));
        assert!(
            cap.last_failure().unwrap().contains("display asleep"),
            "the capturer's own error stays sticky"
        );
    }
}
