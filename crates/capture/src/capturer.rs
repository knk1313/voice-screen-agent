//! キャプチャスレッド。grab、ゲート判定、エンコード、push を行う。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use vsa_types::{CaptureError, DisplayGeometry, Frame, RawImage, ScreenGrabber, SessionClock};

use crate::gate::{ChangeGate, FocusArea};
use crate::ring::FrameRing;
use crate::scale::{encode_jpeg_with, resize_into};

/// モデルに見せるフレームの長辺の既定。28 の倍数にして、画像のトークン数
/// (28x28 のパッチの数)に端数の無駄を出さない。1512x982 pt の画面で 1008x655 px、
/// 864 トークンになる(1120 px では 1040、1280 px では 1380 トークン)。トークンが少ない
/// ほど、モデルが最初の文字を返すまでが短い。
pub const DEFAULT_MAX_EDGE: u32 = 1008;
/// 長辺の下限と上限。上限は画像の長辺の上限(2576 px)。
pub(crate) const MIN_MAX_EDGE: u32 = 280;
pub(crate) const MAX_MAX_EDGE: u32 = 2576;
/// モデルに送る JPEG の品質の既定。
pub const DEFAULT_JPEG_QUALITY: u8 = 70;

/// `VSA_MAX_EDGE` の値から長辺を決める。空、数字でない、0 は既定値。範囲に丸める。
pub(crate) fn parse_max_edge(value: Option<&str>) -> u32 {
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|n| *n > 0)
        .map_or(DEFAULT_MAX_EDGE, |n| n.clamp(MIN_MAX_EDGE, MAX_MAX_EDGE))
}

/// `VSA_JPEG_QUALITY` の値から品質を決める。空、数字でない、0 は既定値。100 に丸める。
pub(crate) fn parse_jpeg_quality(value: Option<&str>) -> u8 {
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|n| *n > 0)
        .map_or(DEFAULT_JPEG_QUALITY, |n| {
            u8::try_from(n.min(100)).unwrap_or(DEFAULT_JPEG_QUALITY)
        })
}

/// キャプチャの設定。
#[derive(Clone, Debug)]
pub struct CaptureConfig {
    /// アクティブ時の毎秒の grab 回数(上限値。grab が遅いと下がる)。
    pub fps: f64,
    /// 休んだ状態で始める([`Capturer::set_active`] で撮り始めるまで、1枚も撮らない)。
    pub start_idle: bool,
    /// モデルに見せるフレームの長辺。
    pub max_edge: u32,
    pub jpeg_quality: u8,
    /// 変化ゲートの閾値(輝度差の平均、0..255)。
    pub threshold: f32,
    /// 何も変化がなくても、少なくともこの間隔でフレームを残す。
    pub heartbeat: Duration,
    /// [`Capturer`] を drop するとき、実行中の grab をどれだけ待つか。これを過ぎたら
    /// スレッドは放置して勝手に終わらせる(grab がハングすることがあるため)。
    pub join_wait: Duration,
    /// 権限エラーの後に置く待ち時間。拒否された grab で OS に負荷をかけ続けないようにする。
    pub permission_backoff: Duration,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            fps: 4.0,
            start_idle: false,
            max_edge: DEFAULT_MAX_EDGE,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            threshold: 1.5,
            heartbeat: Duration::from_secs(2),
            join_wait: Duration::from_secs(2),
            permission_backoff: Duration::from_secs(1),
        }
    }
}

impl CaptureConfig {
    /// 既定値に、環境変数 `VSA_MAX_EDGE`(長辺)と `VSA_JPEG_QUALITY`(品質)を重ねる。
    pub fn from_env() -> Self {
        Self {
            max_edge: parse_max_edge(std::env::var("VSA_MAX_EDGE").ok().as_deref()),
            jpeg_quality: parse_jpeg_quality(std::env::var("VSA_JPEG_QUALITY").ok().as_deref()),
            ..Self::default()
        }
    }
}

/// `vsa capture` と診断向けのカウンタ。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaptureStats {
    /// 成功した grab の数。
    pub grabs: u64,
    /// リングに push したフレームの数。
    pub kept: u64,
    /// ゲートが捨てた grab の数。
    pub dropped: u64,
    /// 失敗した grab またはエンコードの数。
    pub errors: u64,
    pub last_grab_ms: f64,
    pub last_encode_ms: f64,
    /// 直近の grab のスコア。
    pub last_score: f32,
}

#[derive(Default)]
struct Shared {
    stats: Mutex<CaptureStats>,
    last_error: Mutex<Option<String>>,
    /// 停止要求と起床フラグ。あわせて condvar も持ち、眠っているスレッドをすぐ
    /// 起こせるようにする。
    ctl: (Mutex<Ctl>, Condvar),
    /// 休んでいる間は true。スレッドは眠り、画面を撮らない。
    idle: AtomicBool,
}

#[derive(Default)]
struct Ctl {
    stop: bool,
    /// すぐ撮らせるときに立てる。今の sleep を打ち切るためのもの。
    wake: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 撮った画面(ディスプレイと、画像の幅と高さ)のうち、操作中のアプリの範囲を返すフック。
/// 分からなければ `None`。grab のたびにキャプチャスレッドで呼ぶ。
pub type FocusAreaFn = Box<dyn FnMut(&DisplayGeometry, u32, u32) -> Option<FocusArea> + Send>;

/// 専用スレッドでキャプチャのループを動かす。drop すると停止して join する。
pub struct Capturer {
    shared: Arc<Shared>,
    ring: Arc<FrameRing>,
    thread: Option<JoinHandle<()>>,
    join_wait: Duration,
}

impl Capturer {
    /// `ring` へのキャプチャを始める。スレッドを起動できなかった場合、そのエラーは
    /// [`Capturer::last_failure`] に現れる。
    pub fn start(
        grabber: Box<dyn ScreenGrabber>,
        ring: Arc<FrameRing>,
        clock: SessionClock,
        cfg: CaptureConfig,
    ) -> Capturer {
        Self::start_with_focus(grabber, ring, clock, cfg, None)
    }

    /// [`Capturer::start`] に、操作中のアプリの範囲を返すフックを渡す
    /// ([`vsa_types::Frame::changed_in_focus`])。
    pub fn start_with_focus(
        grabber: Box<dyn ScreenGrabber>,
        ring: Arc<FrameRing>,
        clock: SessionClock,
        cfg: CaptureConfig,
        focus: Option<FocusAreaFn>,
    ) -> Capturer {
        let shared = Arc::new(Shared {
            idle: AtomicBool::new(cfg.start_idle),
            ..Shared::default()
        });
        let worker = Arc::clone(&shared);
        let frames = Arc::clone(&ring);
        let join_wait = cfg.join_wait;
        let spawned = std::thread::Builder::new()
            .name("vsa-capture".into())
            .spawn(move || run(grabber, &frames, clock, &cfg, &worker, focus));
        let thread = match spawned {
            Ok(h) => Some(h),
            Err(e) => {
                *lock(&shared.last_error) = Some(format!("could not start capture thread: {e}"));
                None
            }
        };
        Capturer {
            shared,
            ring,
            thread,
            join_wait,
        }
    }

    pub fn stats(&self) -> CaptureStats {
        *lock(&self.shared.stats)
    }

    /// `fps` で撮る(`true`)か、1枚も撮らずに休む(`false`)かを切り替える。休んでいる間は
    /// CPU を使わず、macOS の画面収録の表示も出ない。撮り始めるときは、休む前のフレームを
    /// 捨ててからスレッドをすぐ起こす。読む側は、今の画面を写した最初の1枚を待つ。
    pub fn set_active(&self, active: bool) {
        let was_idle = self.shared.idle.swap(!active, Ordering::SeqCst);
        if active && was_idle {
            self.ring.clear();
            self.wake();
        }
    }

    /// 次の grab を待たずに、すぐ撮らせる。撮っている最中なら、その次を待たせない。
    pub fn wake(&self) {
        lock(&self.shared.ctl.0).wake = true;
        self.shared.ctl.1.notify_all();
    }

    /// セッション中で最新のキャプチャ失敗。セッションのサマリー向け
    /// (sticky で、grab が回復しても消えない。今まさに失敗しているかどうかを示す
    /// [`vsa_types::FrameFeed::last_error`] とは違う)。権限エラーは、対処法を
    /// 明記した形で1回だけ保存する。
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
            // grab はハングすることがある(システムのキャプチャ呼び出しが固まる)。
            // そのためシャットダウンは決してそれを待たない。スレッドはその grab が戻った後に止まる。
            let end = Instant::now() + self.join_wait;
            while !h.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            if h.is_finished() {
                // スレッド内の panic は `run` ですでに封じ込めてある。
                let _ = h.join();
            }
        }
    }
}

/// 最長 `d` だけ sleep し、停止が要求されたら早めに true を返す。起床(キャプチャが
/// active になった)は sleep を早く終えるが、停止ではない。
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

/// 休んでいる間は眠る。停止が要求されていたら true を返す。
fn stopped_or_rest(shared: &Shared) -> bool {
    let mut ctl = lock(&shared.ctl.0);
    // `set_active` は、`idle` を下ろしてから `ctl` を握って起こすので、取りこぼさない。
    while !ctl.stop && shared.idle.load(Ordering::SeqCst) {
        ctl = shared
            .ctl
            .1
            .wait(ctl)
            .unwrap_or_else(PoisonError::into_inner);
    }
    ctl.stop
}

/// 1回の grab、ゲート判定、push のステップに必要なものすべて。
struct Pipeline<'a> {
    ring: &'a FrameRing,
    clock: SessionClock,
    cfg: &'a CaptureConfig,
    gate: ChangeGate,
    display: DisplayGeometry,
    /// 1つの grab バッファ。セッション中のすべての grab で再利用する。
    buf: RawImage,
    /// `max_edge` を無視する grabber 向けの縮小先。再利用する。
    scaled: RawImage,
    /// JPEG エンコーダ用の RGB 作業バッファ。再利用する。
    rgb: Vec<u8>,
    /// 直近にエンコードしたフレームの JPEG とサイズ。変化のないハートビートで共有する。
    prev_jpeg: Option<(Bytes, u32, u32)>,
    focus: Option<FocusAreaFn>,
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
        // grabber は解像度や配置の変更に追従していることがある。
        // フレームには、取得元の grab のジオメトリを持たせる。
        let display = grabber.display();
        // リングが空なら(休んだあと、ディスプレイを変えて戻したとき)、読む側は次の1枚を
        // 待っているので、必ず残す。変化の印は、同じディスプレイの、空にする前の画面と比べて
        // 付ける。無条件に「変化した」とすると、直前の入力にアプリが反応したと読み違え、
        // 反応する前の画面で計画してしまう。
        let awaited = self.ring.is_empty();
        if display.display_id != self.display.display_id {
            // 別のディスプレイの絵とは比べない。同じ大きさで似た画面だと「変化なし」になり、
            // 前のディスプレイの JPEG を使い回してしまう。
            self.gate = ChangeGate::new(self.cfg.threshold, self.cfg.heartbeat);
            self.prev_jpeg = None;
        }
        if awaited {
            self.prev_jpeg = None;
        }
        self.display = display;
        let grab_ms = started.elapsed().as_secs_f64() * 1000.0;
        // 通常は `None`。grabber がすでに `max_edge` に合わせて縮小しているため。
        let img = if resize_into(&self.buf, self.cfg.max_edge, &mut self.scaled) {
            &self.scaled
        } else {
            &self.buf
        };
        let area = self
            .focus
            .as_mut()
            .and_then(|f| f(&self.display, img.width, img.height));
        let d = self.gate.check_in(img, t, area.as_ref());
        {
            let mut s = lock(&shared.stats);
            s.grabs += 1;
            s.last_grab_ms = grab_ms;
            s.last_score = d.score;
            if !d.keep && !awaited {
                s.dropped += 1;
            }
        }
        if !d.keep && !awaited {
            // 残した最新フレームとまだ一致している。これにより、観測側は「静かな画面」と
            // 「止まったキャプチャ」を区別できる。
            self.ring.mark_verified(t);
            return Ok(());
        }
        // 同じサイズの画面が変化していないときのハートビートは、同じ絵である。
        // 再エンコードせず、前の JPEG を共有する。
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
            changed_in_focus: d.changed_in_focus,
            label: String::new(),
        });
        if awaited && !d.changed {
            // 空にする前の画面と同じだと確かめた。
            self.ring.mark_verified(t);
        }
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
    focus: Option<FocusAreaFn>,
) {
    let fps = sanitized_fps(cfg.fps, 4.0);
    let period = Duration::from_secs_f64(1.0 / fps);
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
        focus,
    };
    let mut reported_permission = false;
    while !stopped_or_rest(shared) {
        let started = Instant::now();
        let outcome = catch_unwind(AssertUnwindSafe(|| pipe.step(grabber.as_mut(), shared)));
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
                // 1回だけ報告し、拒否されている間は OS に負荷をかけない。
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

    /// スクリプトを順に再生し、その後は `fallback` を繰り返す。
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

    /// 呼び出し側のバッファをその場で埋め、その場所を記録する。`fail` が立っている間は
    /// 失敗する。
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

    /// [`ReuseGrabber`] を操作するテスト側のハンドル。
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
        // 権限エラーの後のバックオフは `permission_backoff` である。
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

    /// 最初の grab の後でディスプレイが変わったことを報告する。`block` が立っている
    /// 場合、2回目の grab は解放されるまでブロックする。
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
        // 切り離したスレッドが終わるのを待つ。
        *lock(&gate.0) = true;
        gate.1.notify_all();
    }

    #[test]
    fn the_default_edge_keeps_a_laptop_screenshot_near_a_thousand_image_tokens() {
        let cfg = CaptureConfig::default();
        assert_eq!(cfg.max_edge, DEFAULT_MAX_EDGE);
        assert_eq!(cfg.max_edge % 28, 0);
        let (w, h) = vsa_types::fit_size(3024, 1964, cfg.max_edge);
        assert!(crate::visual_tokens(w, h) <= 1100, "{w}x{h}");
        let before = vsa_types::fit_size(3024, 1964, 1280);
        assert!(crate::visual_tokens(w, h) * 10 < crate::visual_tokens(before.0, before.1) * 8);
    }

    #[test]
    fn the_image_settings_are_parsed_clamped_and_fall_back_to_the_defaults() {
        assert_eq!(parse_max_edge(None), DEFAULT_MAX_EDGE);
        assert_eq!(parse_max_edge(Some("")), DEFAULT_MAX_EDGE);
        assert_eq!(parse_max_edge(Some("abc")), DEFAULT_MAX_EDGE);
        assert_eq!(parse_max_edge(Some("0")), DEFAULT_MAX_EDGE);
        assert_eq!(parse_max_edge(Some(" 1280 ")), 1280);
        assert_eq!(parse_max_edge(Some("10")), MIN_MAX_EDGE);
        assert_eq!(parse_max_edge(Some("99999")), MAX_MAX_EDGE);
        assert_eq!(parse_jpeg_quality(None), DEFAULT_JPEG_QUALITY);
        assert_eq!(parse_jpeg_quality(Some("85")), 85);
        assert_eq!(parse_jpeg_quality(Some("0")), DEFAULT_JPEG_QUALITY);
        assert_eq!(parse_jpeg_quality(Some("500")), 100);
        assert_eq!(parse_jpeg_quality(Some("x")), DEFAULT_JPEG_QUALITY);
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
    fn a_resting_capture_grabs_nothing_and_restarts_with_a_fresh_frame() {
        let cfg = CaptureConfig {
            start_idle: true,
            ..fast_cfg()
        };
        let (cap, ring, probe) = start_reuse(cfg, false);
        let grabs = || probe.grabs.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(grabs(), 0, "nothing before the first run");

        cap.set_active(true);
        assert!(wait_until(|| ring.newest().is_some() && grabs() >= 3));
        cap.set_active(false);
        // 切り替わった時点で進行中だった grab が終わるのを待つ。
        std::thread::sleep(Duration::from_millis(50));
        let (rested, old) = (grabs(), ring.newest().expect("frame"));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(grabs(), rested, "no grab while resting");

        cap.set_active(true);
        // 休む前の画面を、今の画面として返さない。
        assert!(ring.newest().is_none_or(|f| f.seq > old.seq));
        assert!(wait_until(|| ring.newest().is_some_and(|f| f.t > old.t)));

        // 休んでいるスレッドも、すぐ止まる。
        cap.set_active(false);
        let t = Instant::now();
        drop(cap);
        assert!(t.elapsed() < Duration::from_secs(1));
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

    /// 2回目の grab から別のディスプレイを写す。絵はどちらも同じ。
    struct SwitchingGrabber(u32);

    impl ScreenGrabber for SwitchingGrabber {
        fn name(&self) -> &str {
            "moving"
        }
        fn display(&self) -> DisplayGeometry {
            DisplayGeometry {
                display_id: self.0.min(2),
                origin_x: 0.0,
                origin_y: 0.0,
                width_pt: 96.0,
                height_pt: 60.0,
                scale: 2.0,
            }
        }
        fn grab_into(&mut self, _max_edge: u32, out: &mut RawImage) -> Result<(), CaptureError> {
            self.0 += 1;
            *out = solid(80);
            Ok(())
        }
    }

    #[tokio::test]
    async fn the_first_frame_of_another_display_is_kept_even_if_it_looks_the_same() {
        let ring = Arc::new(FrameRing::new(8));
        let cfg = CaptureConfig {
            fps: 200.0,
            heartbeat: Duration::from_secs(60),
            ..CaptureConfig::default()
        };
        let _c = Capturer::start(
            Box::new(SwitchingGrabber(0)),
            Arc::clone(&ring),
            SessionClock::new(),
            cfg,
        );
        let on = |id| move |f: &Frame| f.display.as_ref().is_some_and(|d| d.display_id == id);
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end && !ring.latest(8).iter().any(|f| on(2)(f)) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let frames = ring.latest(8);
        assert_eq!(frames.iter().filter(|f| on(1)(f)).count(), 1);
        let second = frames.iter().find(|f| on(2)(f)).expect("kept");
        assert!(second.changed);
    }

    /// 別のディスプレイに変えて、撮る前に元へ戻しても、ハートビートを待たずに1枚残す。
    #[tokio::test]
    async fn a_cleared_ring_gets_the_next_grab_even_if_nothing_changed() {
        let ring = Arc::new(FrameRing::new(8));
        let cfg = CaptureConfig {
            fps: 0.1,
            heartbeat: Duration::from_secs(60),
            ..CaptureConfig::default()
        };
        let script: Script = Arc::default();
        let c = Capturer::start(
            Box::new(FakeGrabber {
                script,
                fallback: 80,
                panic_once: false,
            }),
            Arc::clone(&ring),
            SessionClock::new(),
            cfg,
        );
        assert!(ring.wait_first(Duration::from_secs(2)).await.is_some());
        ring.expect_display(99);
        assert!(ring.newest().is_none());
        ring.expect_display(7);
        // 起こせば、10秒の間隔も待たない
        c.wake();
        assert!(ring.wait_first(Duration::from_secs(2)).await.is_some());
    }

    /// 休んだあとの最初の1枚は必ず届くが、休む前と同じ画面なら「変化した」とは言わない。
    /// 言うと、直前の入力にアプリがもう反応したと読み違える。
    #[tokio::test(flavor = "multi_thread")]
    async fn the_first_frame_after_a_rest_is_a_change_only_if_the_screen_changed() {
        let script: Script = Arc::default();
        let ring = Arc::new(FrameRing::new(8));
        let cap = Capturer::start(
            Box::new(FakeGrabber {
                script: Arc::clone(&script),
                fallback: 10,
                panic_once: false,
            }),
            Arc::clone(&ring),
            SessionClock::new(),
            CaptureConfig {
                fps: 50.0,
                ..CaptureConfig::default()
            },
        );
        let wait = Duration::from_secs(5);
        assert!(ring.wait_first(wait).await.expect("a frame").changed);
        let rest = || async {
            cap.set_active(false);
            // 休む直前に始めた grab が終わるのを待つ。
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        rest().await;
        cap.set_active(true);
        let same = ring.wait_first(wait).await.expect("a frame");
        assert!(!same.changed && !same.changed_in_focus, "{same:?}");
        assert!(!same.jpeg.is_empty());
        rest().await;
        lock(&script).extend((0..500).map(|_| Ok(solid(200))));
        cap.set_active(true);
        let other = ring.wait_first(wait).await.expect("a frame");
        assert!(other.changed && other.changed_in_focus, "{other:?}");
    }
}
