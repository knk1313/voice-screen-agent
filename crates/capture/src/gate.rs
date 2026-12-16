//! 変化ゲート。直近に残したフレームと十分に差があるとき、またはハートビートの時刻に
//! なったときにフレームを残す。

use std::time::Duration;

use vsa_types::{RawImage, Rect};

use crate::scale::is_valid;

const TW: usize = 96;
const TH: usize = 60;
const CELLS: usize = TW * TH;
/// サムネイルのセルは、輝度の変化がこの値を超えたときに変化したとみなす。
const CELL_THRESHOLD: u8 = 6;
/// 点数が閾値に届かなくても、変化したセルがこの数以上あれば変化とみなす。
/// 入力欄に打った数文字は数セルしか変えず、画面全体の平均では閾値に届かない。
/// 点滅する挿入カーソルは1〜2セルなので数えない。
const MIN_CHANGED_CELLS: usize = 3;

/// RGBA ピクセルの輝度(0..=255。重みの合計は256)。
fn luma(&[r, g, b, _]: &[u8; 4]) -> u32 {
    (77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b)) >> 8
}

/// RGBA から直接作る箱平均のグレースケールサムネイル(96x60)。整数演算で計算する。
/// すべてのピクセルがちょうど1つのセルに寄与する(グリッドより小さい画像では、
/// セルあたり少なくとも1ピクセルになる)。不正な画像はすべてゼロになる。
fn thumbnail_into(img: &RawImage, out: &mut [u8]) {
    out.fill(0);
    if !is_valid(img) {
        return;
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let xb = |c: usize| c * w / TW;
    let stride = w * 4;
    for (r, orow) in out.as_chunks_mut::<TW>().0.iter_mut().enumerate() {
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
                    *sum += px.as_chunks::<4>().0.iter().map(luma).sum::<u32>();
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

/// 1回の grab についてゲートが下した判定。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GateDecision {
    /// このフレームをリングに push する。
    pub keep: bool,
    /// スコアが閾値に達したか、変化したセルが [`MIN_CHANGED_CELLS`] 以上ある
    /// (ハートビートだけで残した場合は false)。
    pub changed: bool,
    /// 直近に残したフレームとの輝度差の絶対値の平均(0..=255)。
    pub score: f32,
    /// 輝度が6を超えて変化したサムネイルのセルの外接矩形(フレームのピクセル単位)。
    /// 最初のフレームの場合や、それほど動いたセルがない場合は `None`。
    pub changed_rect: Option<Rect>,
}

struct Last {
    thumb: Vec<u8>,
    t: f64,
    width: u32,
    height: u32,
}

/// 各 grab を直近に*残した*フレームと比較する。そのため、ゆっくりした変化は
/// フレームごとに消えず、蓄積して閾値を超えた時点で検出される。
pub struct ChangeGate {
    threshold: f32,
    heartbeat: f64,
    last: Option<Last>,
    scratch: Vec<u8>,
}

impl ChangeGate {
    /// `threshold`: 変化とみなす最小スコア(既定は 1.5)。
    /// `heartbeat`: 何も変化がなくても、少なくともこの間隔で1枚は残す。
    pub fn new(threshold: f32, heartbeat: Duration) -> Self {
        Self {
            threshold,
            heartbeat: heartbeat.as_secs_f64(),
            last: None,
            scratch: vec![0; CELLS],
        }
    }

    /// セッション時刻 `t` に取得した `img` を判定する。
    pub fn check(&mut self, img: &RawImage, t: f64) -> GateDecision {
        thumbnail_into(img, &mut self.scratch);
        let (score, changed_rect, cells, heartbeat_due) = match &self.last {
            None => (255.0, None, CELLS, true),
            Some(last) if (last.width, last.height) != (img.width, img.height) => (
                255.0,
                Some(Rect::new(0, 0, img.width as i32, img.height as i32)),
                CELLS,
                true,
            ),
            Some(last) => {
                let (score, rect, cells) =
                    compare(&last.thumb, &self.scratch, img.width, img.height);
                (score, rect, cells, t - last.t >= self.heartbeat)
            }
        };
        let changed = score >= self.threshold || cells >= MIN_CHANGED_CELLS;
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

/// 差の絶対値の平均、変化したセルの外接矩形、変化したセルの数。
fn compare(prev: &[u8], cur: &[u8], width: u32, height: u32) -> (f32, Option<Rect>, usize) {
    let mut total = 0u64;
    let mut cells = 0usize;
    let (mut min_c, mut min_r, mut max_c, mut max_r) = (usize::MAX, usize::MAX, 0usize, 0usize);
    let mut any = false;
    for (i, (&a, &b)) in prev.iter().zip(cur).enumerate() {
        let d = a.abs_diff(b);
        total += u64::from(d);
        if d > CELL_THRESHOLD {
            cells += 1;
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
        return (score, None, 0);
    }
    let (w, h) = (width as usize, height as usize);
    let x0 = min_c * w / TW;
    let y0 = min_r * h / TH;
    let x1 = ((max_c + 1) * w / TW).max(x0 + 1).min(w);
    let y1 = ((max_r + 1) * h / TH).max(y0 + 1).min(h);
    let rect = Rect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32);
    (score, Some(rect), cells)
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

    /// 矩形のピクセル範囲をグレー `v` で塗る。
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
        // セルは 10x10 px。ここはセルの x 20..30、y 10..15 にあたる。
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
    fn a_few_typed_characters_count_as_a_change() {
        let mut g = gate();
        g.check(&gray(240), 0.0);
        let mut img = gray(240);
        // 入力欄に打った文字ほどの、3セルにまたがる横長の変化。平均では閾値に届かない。
        paint(&mut img, 200, 100, 30, 8, 30);
        let d = g.check(&img, 0.1);
        assert!(d.score < 1.5, "{}", d.score);
        assert!(d.keep && d.changed);
    }

    #[test]
    fn a_blinking_caret_is_not_a_change() {
        let mut g = gate();
        g.check(&gray(240), 0.0);
        let mut img = gray(240);
        // セルの境にまたがる細い縦線(2セル)。
        paint(&mut img, 209, 100, 2, 10, 30);
        let d = g.check(&img, 0.1);
        assert!(d.changed_rect.is_some());
        assert!(!d.keep && !d.changed);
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
        paint(&mut img, 0, 0, 5, 10, 200); // セル (0,0) の半分
        let mut out = vec![0u8; CELLS];
        thumbnail_into(&img, &mut out);
        assert_eq!(out[0], 100);
        assert_eq!(out[1], 0);
        let white = gray(255);
        thumbnail_into(&white, &mut out);
        assert!(out.iter().all(|&v| v == 255));
    }
}
