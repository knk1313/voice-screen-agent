//! `vsa capture`: run the capture pipeline for a while and print what the
//! change gate kept; with `--save DIR`, write each kept frame (the JPEG the
//! planner would get) into DIR, to check what the model sees (is the
//! overlay left out, are the colours right).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vsa_capture::{CaptureStats, FrameRing};
use vsa_types::{FrameFeed, SessionClock, SharedFrame};

use crate::args::CaptureArgs;
use crate::term::{errln, outln};

/// How often new kept frames are looked for when saving.
const SAVE_POLL: Duration = Duration::from_millis(100);

/// `frame-000012.jpg`
pub fn frame_file_name(seq: u64) -> String {
    format!("frame-{seq:06}.jpg")
}

/// The frames in `frames` newer than `last_saved`, oldest first.
pub fn unsaved(frames: &[SharedFrame], last_saved: u64) -> Vec<&SharedFrame> {
    frames.iter().filter(|f| f.seq > last_saved).collect()
}

/// Writes kept frames into a folder. Screenshots show whatever was on
/// screen, so the folder (when created here) and the files are owner-only,
/// like the run log.
pub struct Saver {
    dir: PathBuf,
    last: u64,
    saved: usize,
}

impl Saver {
    pub fn new(dir: &Path) -> Result<Self, String> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            last: 0,
            saved: 0,
        })
    }

    /// Save every frame in the ring not saved yet.
    pub fn save_new(&mut self, ring: &FrameRing) -> Result<(), String> {
        let frames = ring.latest(usize::MAX);
        for f in unsaved(&frames, self.last) {
            let path = self.dir.join(frame_file_name(f.seq));
            write_private(&path, &f.jpeg)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            self.last = f.seq;
            self.saved += 1;
        }
        Ok(())
    }

    /// The folder frames go to.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// How many frames were written so far.
    pub fn saved(&self) -> usize {
        self.saved
    }
}

/// A [`Saver`] shared by the run session's watch task and its end.
#[derive(Clone)]
pub struct FrameSaving {
    saver: Arc<Mutex<Saver>>,
    ring: Arc<FrameRing>,
}

impl FrameSaving {
    pub fn new(saver: Saver, ring: Arc<FrameRing>) -> Self {
        Self {
            saver: Arc::new(Mutex::new(saver)),
            ring,
        }
    }

    /// Save what is new in the ring now.
    pub fn save_now(&self) -> Result<usize, String> {
        let mut saver = self.saver.lock().unwrap_or_else(|e| e.into_inner());
        saver.save_new(&self.ring)?;
        Ok(saver.saved())
    }

    /// Save new frames every [`SAVE_POLL`] until aborted. Stops at the
    /// first write error, which it prints once.
    pub fn spawn_watch(&self) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                if let Err(e) = this.save_now() {
                    errln!("vsa: --save-frames: {e}");
                    return;
                }
                tokio::time::sleep(SAVE_POLL).await;
            }
        })
    }
}

/// Write `bytes` to a new file only the owner can read.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(bytes)
}

/// One stats line.
pub fn stats_line(s: &CaptureStats) -> String {
    format!(
        "grabs {:>4}  kept {:>4}  dropped {:>4}  errors {:>3}  last score {:>6.2}  grab {:>5.0} ms  encode {:>4.0} ms",
        s.grabs, s.kept, s.dropped, s.errors, s.last_score, s.last_grab_ms, s.last_encode_ms
    )
}

pub async fn run(args: &CaptureArgs) -> u8 {
    if !(args.seconds.is_finite() && args.seconds > 0.0 && args.seconds <= 3600.0) {
        errln!("vsa: --seconds must be between 0 and 3600");
        return 1;
    }
    let mut saver = match args.save.as_deref().map(Saver::new).transpose() {
        Ok(s) => s,
        Err(e) => {
            errln!("vsa: {e}");
            return 1;
        }
    };
    let grabber = match vsa_runtime::wiring::grabber(&args.frames, args.capture.runtime()) {
        Ok(g) => g.grabber,
        Err(e) => {
            errln!("vsa: {e}");
            return 1;
        }
    };
    let d = grabber.display();
    outln!(
        "capture: {} on display {} ({:.0}x{:.0} pt @{}x) for {} s",
        grabber.name(),
        d.display_id,
        d.width_pt,
        d.height_pt,
        d.scale,
        args.seconds
    );
    let clock = SessionClock::new();
    let (ring, capturer) = vsa_runtime::wiring::start_capture(grabber, clock);
    capturer.set_active(true);
    let end = Duration::from_secs_f64(args.seconds);
    let start = tokio::time::Instant::now();
    let mut next_stats = Duration::from_secs(1);
    loop {
        let left = end.saturating_sub(start.elapsed());
        if left.is_zero() {
            break;
        }
        tokio::select! {
            () = tokio::time::sleep(left.min(SAVE_POLL)) => {}
            _ = tokio::signal::ctrl_c() => break,
        }
        if let Some(s) = saver.as_mut()
            && let Err(e) = s.save_new(&ring)
        {
            errln!("vsa: {e}");
            return 1;
        }
        if start.elapsed() >= next_stats {
            next_stats += Duration::from_secs(1);
            outln!("[{:>6.1}] {}", clock.now(), stats_line(&capturer.stats()));
        }
    }
    let stats = capturer.stats();
    let error = capturer.last_failure();
    drop(capturer);
    if let Some(s) = saver.as_mut() {
        if let Err(e) = s.save_new(&ring) {
            errln!("vsa: {e}");
            return 1;
        }
        outln!("saved {} frame(s) in {}", s.saved(), s.dir().display());
    }
    outln!("total: {}", stats_line(&stats));
    if let Some(e) = error {
        outln!("last error: {e}");
    }
    if stats.grabs == 0 { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_line_shows_the_counters() {
        let s = CaptureStats {
            grabs: 12,
            kept: 3,
            dropped: 9,
            ..CaptureStats::default()
        };
        let l = stats_line(&s);
        assert!(l.contains("grabs   12") && l.contains("kept    3"), "{l}");
    }

    fn frame(seq: u64) -> SharedFrame {
        std::sync::Arc::new(vsa_types::Frame {
            jpeg: Default::default(),
            width: 1,
            height: 1,
            t: 0.0,
            seq,
            display: None,
            changed: true,
            diff: 0.0,
            changed_rect: None,
            label: String::new(),
        })
    }

    #[test]
    fn only_frames_not_saved_yet_are_written_with_sortable_names() {
        let frames = vec![frame(3), frame(4), frame(5)];
        let seqs: Vec<u64> = unsaved(&frames, 3).iter().map(|f| f.seq).collect();
        assert_eq!(seqs, vec![4, 5]);
        assert!(unsaved(&frames, 5).is_empty());
        assert_eq!(frame_file_name(12), "frame-000012.jpg");
    }

    #[cfg(unix)]
    #[test]
    fn saved_frames_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("vsa-saver-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut saver = Saver::new(&dir.join("frames")).expect("saver");
        let ring = FrameRing::new(4);
        ring.push(vsa_types::Frame {
            jpeg: b"jpeg".to_vec().into(),
            ..(*frame(1)).clone()
        });
        saver.save_new(&ring).expect("save");
        assert_eq!(saver.saved(), 1);
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(saver.dir()), 0o700);
        let file = std::fs::read_dir(saver.dir())
            .expect("dir")
            .next()
            .expect("one file")
            .expect("entry")
            .path();
        assert_eq!(mode(&file), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
