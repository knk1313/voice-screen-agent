//! Screen geometry: global points (origin at the main display's top-left,
//! Y down) versus AppKit screen frames (origin at the main display's
//! bottom-left, Y up), and the coordinates inside one overlay view.
//!
//! The overlay views are flipped (origin top-left, Y down), so a view
//! coordinate is the global point minus the screen's top-left corner in
//! global points.

use vsa_types::GlobalPoint;

/// A rectangle as AppKit reports screen frames: origin at the bottom-left of
/// the main display, Y up, in points.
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

/// One screen in global points (top-left origin, Y down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenGeom {
    /// Top-left corner in global points.
    pub origin: GlobalPoint,
    pub width: f64,
    pub height: f64,
}

impl ScreenGeom {
    /// True when `p` lies on this screen (right and bottom edges excluded).
    pub fn contains(&self, p: GlobalPoint) -> bool {
        p.x >= self.origin.x
            && p.x < self.origin.x + self.width
            && p.y >= self.origin.y
            && p.y < self.origin.y + self.height
    }

    /// `p` in this screen's (flipped) view coordinates.
    pub fn to_local(self, p: GlobalPoint) -> LocalPoint {
        LocalPoint {
            x: p.x - self.origin.x,
            y: p.y - self.origin.y,
        }
    }
}

/// A point inside one overlay view: origin top-left of that screen, Y down.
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

/// Convert AppKit screen frames to global geometry. The first frame must be
/// the main display (AppKit's `NSScreen.screens[0]`, the one with the menu
/// bar): its height defines where global Y = 0 is.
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

/// A global point in AppKit global coordinates, given the main display's
/// AppKit frame. Only the tests use it, to check the flip both ways.
#[cfg(test)]
pub fn global_to_appkit(p: GlobalPoint, main: AppKitRect) -> (f64, f64) {
    (p.x, main.y + main.h - p.y)
}

/// Index of the screen showing `p`, if any.
pub fn screen_index_for(screens: &[ScreenGeom], p: GlobalPoint) -> Option<usize> {
    screens.iter().position(|s| s.contains(p))
}

/// Which screen shows `p` and where it is in that screen's view. Only the tests use it.
#[cfg(test)]
pub fn locate(screens: &[ScreenGeom], p: GlobalPoint) -> Option<(usize, LocalPoint)> {
    let i = screen_index_for(screens, p)?;
    let s = screens.get(i)?;
    Some((i, s.to_local(p)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Main 1440x900; a 1920x1080 display to the left, top edges aligned;
    /// a 1680x1050 display above the main one, left edges aligned.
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
            // Left display: global x is negative, local x counts from its edge.
            ((-1.0, 0.0), Some((1, (1919.0, 0.0)))),
            ((-1920.0, 1079.0), Some((1, (0.0, 1079.0)))),
            ((-100.0, 1000.0), Some((1, (1820.0, 1000.0)))),
            ((-100.0, 1080.0), None),
            // Display above: global y is negative.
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
        // The AppKit point lands inside the same screen's AppKit frame.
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
