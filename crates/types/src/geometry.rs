//! スクリーンショットのピクセル、グローバルな画面のポイント、そして両者の対応づけ。

use crate::frame::{DisplayGeometry, Frame};

/// 長辺が `max_edge` 以下になるように縮小した画像のサイズ。縦横比は保ち、
/// 整数ピクセルに丸める。拡大はしない。`max_edge == 0` は制限なしを表す。
/// 辺は最低でも 1 にするので、退化したサイズ（辺が 0）は、空の画像では
/// なく 1 になる。
pub fn fit_size(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let (w, h) = (width.max(1), height.max(1));
    let long = w.max(h);
    if max_edge == 0 || long <= max_edge {
        return (w, h);
    }
    let s = f64::from(max_edge) / f64::from(long);
    let fit = |v: u32| ((f64::from(v) * s).round() as u32).clamp(1, max_edge);
    (fit(w), fit(h))
}

/// スクリーンショットのピクセルでの点（モデルが書く座標系）。原点は左上。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// スクリーンショットのピクセルでの矩形。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn center(&self) -> Point {
        Point::new(self.x + self.w / 2, self.y + self.h / 2)
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.x < self.x + self.w && p.y >= self.y && p.y < self.y + self.h
    }

    pub fn area(&self) -> i64 {
        i64::from(self.w.max(0)) * i64::from(self.h.max(0))
    }
}

/// グローバルな画面座標での点。原点はメインディスプレイの左上、Y は
/// 下向きで、単位はポイント（バッキングピクセルではない）。OS の入力が使う座標系。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlobalPoint {
    pub x: f64,
    pub y: f64,
}

impl GlobalPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// 1 つのフレームについての、スクリーンショットのピクセルとグローバルなポイントの
/// 相互変換。純粋な計算。
///
/// モデルが見るのは、縮小したスクリーンショット（`shot_w` x `shot_h` ピクセル）で、
/// `origin` から始まる `width_pt` x `height_pt` ポイントの領域に対応する。
/// Retina はポイントに対応づけて扱い、バッキングピクセルは使わない。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mapping {
    pub shot_w: u32,
    pub shot_h: u32,
    pub origin_x: f64,
    pub origin_y: f64,
    pub width_pt: f64,
    pub height_pt: f64,
}

impl Mapping {
    /// フレームに対する対応づけ。ディスプレイの幾何情報がないフレームは、1:1 に対応づける。
    pub fn for_frame(frame: &Frame) -> Self {
        match &frame.display {
            Some(d) => Self::new(frame.width, frame.height, d),
            None => Self {
                shot_w: frame.width,
                shot_h: frame.height,
                origin_x: 0.0,
                origin_y: 0.0,
                width_pt: f64::from(frame.width),
                height_pt: f64::from(frame.height),
            },
        }
    }

    pub fn new(shot_w: u32, shot_h: u32, d: &DisplayGeometry) -> Self {
        Self {
            shot_w,
            shot_h,
            origin_x: d.origin_x,
            origin_y: d.origin_y,
            width_pt: d.width_pt,
            height_pt: d.height_pt,
        }
    }

    /// スクリーンショットのピクセルを、そのピクセルの中心にあたるグローバルな
    /// ポイントに変える。範囲外の入力はフレーム内に丸める。0.1 pt に丸める。
    pub fn to_global(&self, p: Point) -> GlobalPoint {
        let w = f64::from(self.shot_w.max(1));
        let h = f64::from(self.shot_h.max(1));
        let x = f64::from(p.x).clamp(0.0, w - 1.0);
        let y = f64::from(p.y).clamp(0.0, h - 1.0);
        let gx = self.origin_x + (x + 0.5) * self.width_pt / w;
        let gy = self.origin_y + (y + 0.5) * self.height_pt / h;
        GlobalPoint::new((gx * 10.0).round() / 10.0, (gy * 10.0).round() / 10.0)
    }

    /// グローバルなポイントをスクリーンショットのピクセルに変える。このフレームの外なら `None`。
    pub fn to_shot(&self, g: GlobalPoint) -> Option<Point> {
        let lx = g.x - self.origin_x;
        let ly = g.y - self.origin_y;
        if !(lx >= 0.0 && lx < self.width_pt && ly >= 0.0 && ly < self.height_pt) {
            return None;
        }
        Some(Point::new(
            (lx * f64::from(self.shot_w) / self.width_pt) as i32,
            (ly * f64::from(self.shot_h) / self.height_pt) as i32,
        ))
    }

    /// スクリーンショットのピクセルでの長さを、ポイントに変える（x と y のスケール）。
    pub fn scale_delta(&self, dx: f64, dy: f64) -> (f64, f64) {
        (
            dx * self.width_pt / f64::from(self.shot_w.max(1)),
            dy * self.height_pt / f64::from(self.shot_h.max(1)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retina_secondary() -> Mapping {
        // メインの左に置いた 1440x900 pt のディスプレイの、1280x800 のスクリーンショット。
        Mapping {
            shot_w: 1280,
            shot_h: 800,
            origin_x: -1440.0,
            origin_y: 0.0,
            width_pt: 1440.0,
            height_pt: 900.0,
        }
    }

    #[test]
    fn fit_size_caps_the_long_edge_and_never_upscales() {
        for (w, h, m, want) in [
            (2560, 1600, 1280, (1280, 800)),
            (2880, 1800, 1280, (1280, 800)),
            (1600, 2560, 1280, (800, 1280)),
            (1000, 500, 1280, (1000, 500)),
            (1280, 720, 1280, (1280, 720)),
            (1919, 1079, 1280, (1280, 720)),
            (3000, 1, 1280, (1280, 1)),
            (5120, 10, 1280, (1280, 3)),
            (1, 3000, 100, (1, 100)),
            (100, 100, 0, (100, 100)),
            (0, 0, 100, (1, 1)),
            (0, 500, 100, (1, 100)),
        ] {
            assert_eq!(fit_size(w, h, m), want, "{w}x{h} max {m}");
        }
    }

    #[test]
    fn maps_pixel_centres_to_points() {
        let m = retina_secondary();
        assert_eq!(
            m.to_global(Point::new(0, 0)),
            GlobalPoint::new(-1439.4, 0.6)
        );
        assert_eq!(
            m.to_global(Point::new(1279, 799)),
            GlobalPoint::new(-0.6, 899.4)
        );
    }

    #[test]
    fn clamps_out_of_range_pixels() {
        let m = retina_secondary();
        assert_eq!(
            m.to_global(Point::new(-50, 5000)),
            m.to_global(Point::new(0, 799))
        );
    }

    #[test]
    fn round_trips_and_rejects_other_displays() {
        let m = retina_secondary();
        let g = m.to_global(Point::new(640, 400));
        assert_eq!(m.to_shot(g), Some(Point::new(640, 400)));
        assert_eq!(m.to_shot(GlobalPoint::new(10.0, 10.0)), None);
    }
}
