//! `vsa capture`: run the capture pipeline for a while and print what the
//! change gate kept.

use std::time::Duration;

use vsa_capture::CaptureStats;
use vsa_types::SessionClock;

use crate::args::CaptureArgs;
use crate::wiring;

/// One stats line.
pub fn stats_line(s: &CaptureStats) -> String {
    format!(
        "grabs {:>4}  kept {:>4}  dropped {:>4}  errors {:>3}  last score {:>6.2}  grab {:>5.0} ms  encode {:>4.0} ms",
        s.grabs, s.kept, s.dropped, s.errors, s.last_score, s.last_grab_ms, s.last_encode_ms
    )
}

pub async fn run(args: &CaptureArgs) -> u8 {
    if !(args.seconds.is_finite() && args.seconds > 0.0 && args.seconds <= 3600.0) {
        eprintln!("vsa: --seconds must be between 0 and 3600");
        return 1;
    }
    let grabber = match wiring::grabber(&args.frames, args.capture) {
        Ok(g) => g.grabber,
        Err(e) => {
            eprintln!("vsa: {e}");
            return 1;
        }
    };
    let d = grabber.display();
    println!(
        "capture: {} on display {} ({:.0}x{:.0} pt @{}x) for {} s",
        grabber.name(),
        d.display_id,
        d.width_pt,
        d.height_pt,
        d.scale,
        args.seconds
    );
    let clock = SessionClock::new();
    let (_ring, capturer) = wiring::start_capture(grabber, clock);
    capturer.set_active(true);
    let end = Duration::from_secs_f64(args.seconds);
    let start = tokio::time::Instant::now();
    loop {
        let left = end.saturating_sub(start.elapsed());
        if left.is_zero() {
            break;
        }
        tokio::select! {
            () = tokio::time::sleep(left.min(Duration::from_secs(1))) => {}
            _ = tokio::signal::ctrl_c() => break,
        }
        println!("[{:>6.1}] {}", clock.now(), stats_line(&capturer.stats()));
    }
    let stats = capturer.stats();
    let error = capturer.last_error();
    drop(capturer);
    println!("total: {}", stats_line(&stats));
    if let Some(e) = error {
        println!("last error: {e}");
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
}
