//! 画面のジオメトリ。グローバルポイント(原点はメインディスプレイの左上で Y が下向き)と、
//! AppKit の screen frame(原点はメインディスプレイの左下で Y が上向き)の違い、
//! および1つのオーバーレイビュー内の座標を扱う。
//!
//! オーバーレイのビューは flipped(原点が左上で Y が下向き)なので、ビュー座標は
//! グローバルポイントから、その画面の左上隅(グローバルポイント)を引いたものになる。

use vsa_types::GlobalPoint;

/// AppKit が報告する screen frame の形式の矩形。原点はメインディスプレイの左下で、
/// Y は上向き、単位はポイント。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppKitRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl AppKitRect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

/// グローバルポイントで表した1つの画面(原点は左上、Y は下向き)。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenGeom {
    /// グローバルポイントでの左上隅。
    pub origin: GlobalPoint,
    pub width: f64,
    pub height: f64,
}

impl ScreenGeom {
    /// `p` がこの画面の上にあるとき true(右端と下端は含まない)。
    pub fn contains(&self, p: GlobalPoint) -> bool {
        p.x >= self.origin.x
            && p.x < self.origin.x + self.width
            && p.y >= self.origin.y
            && p.y < self.origin.y + self.height
    }

    /// この画面の(flipped な)ビュー座標で表した `p`。
    pub fn to_local(self, p: GlobalPoint) -> LocalPoint {
        LocalPoint {
            x: p.x - self.origin.x,
            y: p.y - self.origin.y,
        }
    }
}

/// 1つのオーバーレイビュー内の点。原点はその画面の左上で、Y は下向き。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalPoint {
    pub x: f64,
    pub y: f64,
}

impl LocalPoint {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// AppKit の screen frame をグローバルなジオメトリに変換する。最初の frame は
/// メインディスプレイ(AppKit の `NSScreen.screens[0]`、メニューバーがあるもの)で
/// なければならない。その高さが、グローバル Y = 0 の位置を決める。
pub fn screens_from_appkit(frames: &[AppKitRect]) -> Vec<ScreenGeom> {
    let Some(main) = frames.first() else {
        return Vec::new();
    };
    let main_top = main.y + main.h;
    frames
        .iter()
        .map(|f| ScreenGeom {
            origin: GlobalPoint::new(f.x, main_top - (f.y + f.h)),
            width: f.w,
            height: f.h,
        })
        .collect()
}

/// グローバルポイントを AppKit のグローバル座標に変換する。メインディスプレイの
/// AppKit frame を渡して求める。テストだけが使い、反転が両方向で正しいかを確かめる。
#[cfg(test)]
pub fn global_to_appkit(p: GlobalPoint, main: AppKitRect) -> (f64, f64) {
    (p.x, main.y + main.h - p.y)
}

/// `p` を表示している画面のインデックス。なければ `None`。
pub fn screen_index_for(screens: &[ScreenGeom], p: GlobalPoint) -> Option<usize> {
    screens.iter().position(|s| s.contains(p))
}

/// `p` を表示している画面と、その画面のビュー内での位置。テストだけが使う。
#[cfg(test)]
pub fn locate(screens: &[ScreenGeom], p: GlobalPoint) -> Option<(usize, LocalPoint)> {
    let i = screen_index_for(screens, p)?;
    let s = screens.get(i)?;
    Some((i, s.to_local(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// メインは 1440x900。左に 1920x1080 のディスプレイがあり、上端がそろっている。
    /// メインの上に 1680x1050 のディスプレイがあり、左端がそろっている。
    fn layout() -> Vec<ScreenGeom> {
        screens_from_appkit(&[
            AppKitRect::new(0.0, 0.0, 1440.0, 900.0),
            AppKitRect::new(-1920.0, -180.0, 1920.0, 1080.0),
            AppKitRect::new(0.0, 900.0, 1680.0, 1050.0),
        ])
    }

    #[test]
    fn appkit_frames_become_global_geometry() {
        let s = layout();
        assert_eq!(
            s,
            vec![
                ScreenGeom {
                    origin: GlobalPoint::new(0.0, 0.0),
                    width: 1440.0,
                    height: 900.0
                },
                ScreenGeom {
                    origin: GlobalPoint::new(-1920.0, 0.0),
                    width: 1920.0,
                    height: 1080.0
                },
                ScreenGeom {
                    origin: GlobalPoint::new(0.0, -1050.0),
                    width: 1680.0,
                    height: 1050.0
                },
            ]
        );
    }

    #[test]
    fn locate_table() {
        let s = layout();
        type Case = ((f64, f64), Option<(usize, (f64, f64))>);
        let cases: &[Case] = &[
            ((0.0, 0.0), Some((0, (0.0, 0.0)))),
            ((720.0, 450.0), Some((0, (720.0, 450.0)))),
            ((1439.5, 899.5), Some((0, (1439.5, 899.5)))),
            ((1440.0, 10.0), None),
            // 左のディスプレイ。グローバル x は負になり、ローカル x はその端から数える。
            ((-1.0, 0.0), Some((1, (1919.0, 0.0)))),
            ((-1920.0, 1079.0), Some((1, (0.0, 1079.0)))),
            ((-100.0, 1000.0), Some((1, (1820.0, 1000.0)))),
            ((-100.0, 1080.0), None),
            // 上のディスプレイ。グローバル y は負になる。
            ((10.0, -1.0), Some((2, (10.0, 1049.0)))),
            ((1600.0, -1050.0), Some((2, (1600.0, 0.0)))),
            ((1600.0, -1051.0), None),
            ((1500.0, 100.0), None),
        ];
        for ((x, y), want) in cases {
            let got = locate(&s, GlobalPoint::new(*x, *y));
            let want = want.map(|(i, (lx, ly))| (i, LocalPoint::new(lx, ly)));
            assert_eq!(got, want, "point ({x}, {y})");
        }
    }

    #[test]
    fn global_to_appkit_flips_around_main_height() {
        let main = AppKitRect::new(0.0, 0.0, 1440.0, 900.0);
        assert_eq!(
            global_to_appkit(GlobalPoint::new(0.0, 0.0), main),
            (0.0, 900.0)
        );
        assert_eq!(
            global_to_appkit(GlobalPoint::new(-100.0, 1000.0), main),
            (-100.0, -100.0)
        );
        assert_eq!(
            global_to_appkit(GlobalPoint::new(10.0, -1050.0), main),
            (10.0, 1950.0)
        );
        // AppKit の点は、同じ画面の AppKit frame の内側に入る。
        let left = AppKitRect::new(-1920.0, -180.0, 1920.0, 1080.0);
        let (ax, ay) = global_to_appkit(GlobalPoint::new(-100.0, 1000.0), main);
        assert!(ax >= left.x && ax < left.x + left.w && ay >= left.y && ay < left.y + left.h);
    }

    #[test]
    fn no_screens_means_nothing_located() {
        assert!(screens_from_appkit(&[]).is_empty());
        assert_eq!(locate(&[], GlobalPoint::new(0.0, 0.0)), None);
    }
}
