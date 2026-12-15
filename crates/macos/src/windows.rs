//! Pure lookups over the on-screen window list (front to back), as
//! `CGWindowListCopyWindowInfo` returns it.

use vsa_types::frame::DisplayGeometry;
use vsa_types::geometry::GlobalPoint;

/// One on-screen window, global points.
#[derive(Clone, Debug, PartialEq)]
pub struct WinInfo {
    pub id: u32,
    pub pid: i32,
    pub layer: i64,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub owner: String,
}

impl WinInfo {
    pub fn contains(&self, p: GlobalPoint) -> bool {
        p.x >= self.x && p.x < self.x + self.w && p.y >= self.y && p.y < self.y + self.h
    }
}

/// The owner of the frontmost normal (layer 0) window, skipping `skip_pid`
/// (our own process) and tiny helper windows.
pub fn frontmost(windows: &[WinInfo], skip_pid: i32) -> Option<&WinInfo> {
    windows
        .iter()
        .find(|w| w.layer == 0 && w.pid != skip_pid && w.w >= 8.0 && w.h >= 8.0)
}

/// The window of `pid` under `p`, else that app's frontmost normal window.
/// Events posted to a process skip the window server's hit test, so a
/// mouse event needs this window number for AppKit to route it.
pub fn window_for(windows: &[WinInfo], pid: i32, p: GlobalPoint) -> Option<u32> {
    let mut fallback = None;
    for w in windows.iter().filter(|w| w.pid == pid && w.layer == 0) {
        if w.contains(p) {
            return Some(w.id);
        }
        if fallback.is_none() {
            fallback = Some(w.id);
        }
    }
    fallback
}

/// How many on-screen windows `pid` owns. The screenshot grabber rebuilds
/// its content filter when our own count changes (an overlay window was
/// created or closed), so our windows never stay in a picture.
pub fn window_count(windows: &[WinInfo], pid: i32) -> usize {
    windows.iter().filter(|w| w.pid == pid).count()
}

/// The display containing `p`, if any.
pub fn display_at(displays: &[DisplayGeometry], p: GlobalPoint) -> Option<&DisplayGeometry> {
    displays.iter().find(|d| {
        p.x >= d.origin_x
            && p.x < d.origin_x + d.width_pt
            && p.y >= d.origin_y
            && p.y < d.origin_y + d.height_pt
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(id: u32, pid: i32, layer: i64, x: f64, y: f64, w: f64, h: f64) -> WinInfo {
        WinInfo {
            id,
            pid,
            layer,
            x,
            y,
            w,
            h,
            owner: format!("app{pid}"),
        }
    }

    #[test]
    fn frontmost_skips_overlays_and_ourselves() {
        let list = vec![
            win(1, 10, 25, 0.0, 0.0, 1440.0, 900.0), // our overlay, high layer
            win(2, 99, 0, 0.0, 0.0, 500.0, 500.0),   // our own normal window
            win(3, 42, 0, 0.0, 0.0, 4.0, 4.0),       // tiny helper
            win(4, 42, 0, 10.0, 10.0, 800.0, 600.0),
            win(5, 7, 0, 0.0, 0.0, 800.0, 600.0),
        ];
        assert_eq!(frontmost(&list, 99).map(|w| w.id), Some(4));
        assert_eq!(frontmost(&[], 1), None);
    }

    #[test]
    fn window_for_prefers_the_hit_then_front() {
        let list = vec![
            win(1, 42, 0, 0.0, 0.0, 100.0, 100.0),
            win(2, 42, 0, 200.0, 0.0, 100.0, 100.0),
            win(3, 42, 3, 200.0, 0.0, 100.0, 100.0),
            win(4, 7, 0, 0.0, 0.0, 1000.0, 1000.0),
        ];
        assert_eq!(
            window_for(&list, 42, GlobalPoint::new(250.0, 50.0)),
            Some(2)
        );
        assert_eq!(
            window_for(&list, 42, GlobalPoint::new(500.0, 500.0)),
            Some(1)
        );
        assert_eq!(window_for(&list, 8, GlobalPoint::new(5.0, 5.0)), None);
    }

    #[test]
    fn h1_own_window_count_counts_every_layer() {
        let list = vec![
            win(1, 10, 25, 0.0, 0.0, 1440.0, 900.0),
            win(2, 10, 0, 0.0, 0.0, 4.0, 4.0),
            win(3, 7, 0, 0.0, 0.0, 800.0, 600.0),
        ];
        assert_eq!(window_count(&list, 10), 2);
        assert_eq!(window_count(&list, 99), 0);
    }

    #[test]
    fn display_lookup() {
        let d = |id, x| DisplayGeometry {
            display_id: id,
            origin_x: x,
            origin_y: 0.0,
            width_pt: 1440.0,
            height_pt: 900.0,
            scale: 2.0,
        };
        let ds = vec![d(1, 0.0), d(2, -1440.0)];
        assert_eq!(
            display_at(&ds, GlobalPoint::new(-1.0, 5.0)).map(|d| d.display_id),
            Some(2)
        );
        assert_eq!(
            display_at(&ds, GlobalPoint::new(1439.9, 899.0)).map(|d| d.display_id),
            Some(1)
        );
        assert_eq!(display_at(&ds, GlobalPoint::new(1440.0, 5.0)), None);
    }
}
