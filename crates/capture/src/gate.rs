//! Change gate: keep a frame when it differs enough from the last kept
//! frame, or when the heartbeat is due.

use std::time::Duration;

use vsa_types::{RawImage, Rect};

use crate::scale::is_valid;

const TW: usize = 96;
const TH: usize = 60;
const CELLS: usize = TW * TH;
/// A thumbnail cell counts as changed when its luma moves by more than this.
const CELL_THRESHOLD: u8 = 6;

/// Luma of an RGBA pixel, 0..=255 (weights sum to 256).
fn luma(px: &[u8]) -> u32 {
    match px {
        [r, g, b, ..] => (77 * u32::from(*r) + 150 * u32::from(*g) + 29 * u32::from(*b)) >> 8,
        _ => 0,
    }
}

/// Box-average grayscale thumbnail (96x60) straight from RGBA, integer math.
/// Every pixel contributes to exactly one cell (at least one pixel per cell
/// for images smaller than the grid). A malformed image gives all zeros.
fn thumbnail_into(img: &RawImage, out: &mut [u8]) {
    out.fill(0);
    if !is_valid(img) {
        return;
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let xb = |c: usize| c * w / TW;
    let stride = w * 4;
    for (r, orow) in out.chunks_exact_mut(TW).enumerate() {
        let y0 = r * h / TH;
        let y1 = ((r + 1) * h / TH).max(y0 + 1).min(h);
        let mut sums = [0u32; TW];
        for y in y0..y1 {
            let Some(row) = img.rgba.get(y * stride..(y + 1) * stride) else {
                continue;
            };
            for (c, sum) in sums.iter_mut().enumerate() {
                let x0 = xb(c);
                let x1 = xb(c + 1).max(x0 + 1).min(w);
                if let Some(px) = row.get(x0 * 4..x1 * 4) {
                    *sum += px.chunks_exact(4).map(luma).sum::<u32>();
                }
            }
        }
        for (c, (o, sum)) in orow.iter_mut().zip(sums).enumerate() {
            let x0 = xb(c);
            let x1 = xb(c + 1).max(x0 + 1).min(w);
            let n = ((y1 - y0) * (x1 - x0)).max(1) as u32;
            *o = (sum / n) as u8;
        }
    }
}

/// What the gate decided about one grab.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GateDecision {
    /// Push this frame to the ring.
    pub keep: bool,
    /// The score reached the threshold (false for a heartbeat-only keep).
    pub changed: bool,
    /// Mean absolute luma difference to the last kept frame, 0..=255.
    pub score: f32,
    /// Bounding box (frame pixels) of the thumbnail cells that changed by
    /// more than 6 luma. `None` on the first frame or when nothing moved that
    /// much.
    pub changed_rect: Option<Rect>,
}

struct Last {
    thumb: Vec<u8>,
    t: f64,
    width: u32,
    height: u32,
}

/// Compares each grab to the last *kept* frame, so slow drift accumulates
/// until it crosses the threshold instead of vanishing frame by frame.
pub struct ChangeGate {
    threshold: f32,
    heartbeat: f64,
    last: Option<Last>,
    scratch: Vec<u8>,
}

impl ChangeGate {
    /// `threshold`: minimum score to count as changed (default 1.5).
    /// `heartbeat`: keep at least this often even if nothing changed.
    pub fn new(threshold: f32, heartbeat: Duration) -> Self {
        Self {
            threshold,
            heartbeat: heartbeat.as_secs_f64(),
            last: None,
            scratch: vec![0; CELLS],
        }
    }

    /// Judge `img` captured at session time `t`.
    pub fn check(&mut self, img: &RawImage, t: f64) -> GateDecision {
        thumbnail_into(img, &mut self.scratch);
        let (score, changed_rect, heartbeat_due) = match &self.last {
            None => (255.0, None, true),
            Some(last) if (last.width, last.height) != (img.width, img.height) => (
                255.0,
                Some(Rect::new(0, 0, img.width as i32, img.height as i32)),
                true,
            ),
            Some(last) => {
                let (score, rect) = compare(&last.thumb, &self.scratch, img.width, img.height);
                (score, rect, t - last.t >= self.heartbeat)
            }
        };
        let changed = score >= self.threshold;
        let keep = changed || heartbeat_due;
        if keep {
            match &mut self.last {
                Some(last) => {
                    std::mem::swap(&mut last.thumb, &mut self.scratch);
                    last.t = t;
                    last.width = img.width;
                    last.height = img.height;
                }
                None => {
                    self.last = Some(Last {
                        thumb: self.scratch.clone(),
                        t,
                        width: img.width,
                        height: img.height,
                    });
                }
            }
        }
        GateDecision {
            keep,
            changed,
            score,
            changed_rect,
        }
    }
}

/// Mean absolute difference and the changed-cell bounding box.
fn compare(prev: &[u8], cur: &[u8], width: u32, height: u32) -> (f32, Option<Rect>) {
    let mut total = 0u64;
    let (mut min_c, mut min_r, mut max_c, mut max_r) = (usize::MAX, usize::MAX, 0usize, 0usize);
    let mut any = false;
    for (i, (&a, &b)) in prev.iter().zip(cur).enumerate() {
        let d = a.abs_diff(b);
        total += u64::from(d);
        if d > CELL_THRESHOLD {
            let (r, c) = (i / TW, i % TW);
            min_c = min_c.min(c);
            max_c = max_c.max(c);
            min_r = min_r.min(r);
            max_r = max_r.max(r);
            any = true;
        }
    }
    let score = total as f32 / CELLS as f32;
    if !any {
        return (score, None);
    }
    let (w, h) = (width as usize, height as usize);
    let x0 = min_c * w / TW;
    let y0 = min_r * h / TH;
    let x1 = ((max_c + 1) * w / TW).max(x0 + 1).min(w);
    let y1 = ((max_r + 1) * h / TH).max(y0 + 1).min(h);
    let rect = Rect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32);
    (score, Some(rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 960;
    const H: u32 = 600;

    fn gray(v: u8) -> RawImage {
        RawImage {
            width: W,
            height: H,
            rgba: [v, v, v, 255]
                .iter()
                .copied()
                .cycle()
                .take((W * H * 4) as usize)
                .collect(),
        }
    }

    /// Paint a pixel rectangle with gray `v`.
    fn paint(img: &mut RawImage, x: u32, y: u32, w: u32, h: u32, v: u8) {
        for yy in y..y + h {
            for xx in x..x + w {
                let o = ((yy * img.width + xx) * 4) as usize;
                img.rgba[o..o + 3].copy_from_slice(&[v, v, v]);
            }
        }
    }

    fn gate() -> ChangeGate {
        ChangeGate::new(1.5, Duration::from_secs(2))
    }

    #[test]
    fn first_frame_is_kept_and_changed_without_rect() {
        let d = gate().check(&gray(80), 0.0);
        assert!(d.keep && d.changed);
        assert_eq!(d.score, 255.0);
        assert_eq!(d.changed_rect, None);
    }

    #[test]
    fn identical_frame_scores_zero_and_is_dropped() {
        let mut g = gate();
        g.check(&gray(80), 0.0);
        let d = g.check(&gray(80), 0.5);
        assert_eq!(d.score, 0.0);
        assert!(!d.keep && !d.changed);
        assert_eq!(d.changed_rect, None);
    }

    #[test]
    fn small_change_dropped_until_heartbeat() {
        let mut g = gate();
        g.check(&gray(80), 0.0);
        let d = g.check(&gray(81), 1.0);
        assert!(d.score > 0.9 && d.score < 1.1, "{}", d.score);
        assert!(!d.keep && !d.changed);
        let d = g.check(&gray(81), 1.99);
        assert!(!d.keep);
        let d = g.check(&gray(81), 2.0);
        assert!(d.keep && !d.changed, "heartbeat keep is not a change");
    }

    #[test]
    fn heartbeat_timer_restarts_at_each_kept_frame() {
        let mut g = gate();
        g.check(&gray(80), 0.0);
        assert!(g.check(&gray(80), 2.5).keep);
        assert!(!g.check(&gray(80), 4.0).keep);
        assert!(g.check(&gray(80), 4.5).keep);
    }

    #[test]
    fn large_change_is_kept_as_changed() {
        let mut g = gate();
        g.check(&gray(80), 0.0);
        let d = g.check(&gray(100), 0.1);
        assert!(d.keep && d.changed);
        assert!((d.score - 20.0).abs() < 0.01);
    }

    #[test]
    fn changed_rect_bounds_a_known_block() {
        let mut g = gate();
        g.check(&gray(50), 0.0);
        let mut img = gray(50);
        // Cells are 10x10 px; this covers cells x 20..30, y 10..15.
        paint(&mut img, 200, 100, 100, 50, 255);
        let d = g.check(&img, 0.1);
        assert!(d.keep && d.changed);
        assert_eq!(d.changed_rect, Some(Rect::new(200, 100, 100, 50)));
    }

    #[test]
    fn changed_rect_covers_partial_cells_and_stays_in_bounds() {
        let mut g = gate();
        g.check(&gray(50), 0.0);
        let mut img = gray(50);
        paint(&mut img, 955, 595, 5, 5, 255);
        let r = g.check(&img, 0.1).changed_rect.unwrap();
        assert_eq!(r, Rect::new(950, 590, 10, 10));
        assert!(r.x + r.w <= W as i32 && r.y + r.h <= H as i32);
    }

    #[test]
    fn drift_accumulates_against_last_kept_frame() {
        let mut g = ChangeGate::new(0.001, Duration::from_secs(100));
        let base = gray(80);
        g.check(&base, 0.0);
        let mut img = gray(80);
        paint(&mut img, 90, 100, 10, 10, 84);
        let d = g.check(&img, 0.1);
        assert!(!d.keep, "4 luma on one cell is below the threshold");
        assert_eq!(d.changed_rect, None);
        paint(&mut img, 90, 100, 10, 10, 88);
        let d = g.check(&img, 0.2);
        assert!(d.keep && d.changed);
        assert_eq!(d.changed_rect, Some(Rect::new(90, 100, 10, 10)));
        assert!(!g.check(&img, 0.3).keep, "baseline moved to the kept frame");
    }

    #[test]
    fn size_change_counts_as_full_frame_change() {
        let mut g = gate();
        g.check(&gray(80), 0.0);
        let small = RawImage {
            width: 480,
            height: 300,
            rgba: vec![80; 480 * 300 * 4],
        };
        let d = g.check(&small, 0.1);
        assert!(d.keep && d.changed);
        assert_eq!(d.changed_rect, Some(Rect::new(0, 0, 480, 300)));
    }

    #[test]
    fn tiny_and_malformed_images_do_not_panic() {
        let mut g = gate();
        let tiny = RawImage {
            width: 3,
            height: 2,
            rgba: vec![9; 24],
        };
        assert!(g.check(&tiny, 0.0).keep);
        let bad = RawImage {
            width: 10,
            height: 10,
            rgba: vec![],
        };
        let _ = g.check(&bad, 0.1);
        let empty = RawImage {
            width: 0,
            height: 0,
            rgba: vec![],
        };
        let _ = g.check(&empty, 0.2);
    }

    #[test]
    fn thumbnail_averages_cells() {
        let mut img = gray(0);
        paint(&mut img, 0, 0, 5, 10, 200); // half of cell (0,0)
        let mut out = vec![0u8; CELLS];
        thumbnail_into(&img, &mut out);
        assert_eq!(out[0], 100);
        assert_eq!(out[1], 0);
        let white = gray(255);
        thumbnail_into(&white, &mut out);
        assert!(out.iter().all(|&v| v == 255));
    }
}
