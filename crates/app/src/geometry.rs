//! Where the panel goes: right under the status item, inside the screen.
//! AppKit screen coordinates (origin bottom-left, Y up), in points.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Frame {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

/// Gap between the menu bar and the panel.
pub const GAP: f64 = 4.0;

/// The panel's top-left corner: left-aligned with the status item and just
/// below it, moved left or down as needed to stay in `visible` (the
/// screen's visible frame). Unknown geometry (a zero-sized screen) gives
/// the status item's corner as is.
pub fn panel_top_left(item: Frame, panel_w: f64, panel_h: f64, visible: Frame) -> (f64, f64) {
    let mut x = item.x;
    let mut y = item.y - GAP;
    if visible.w <= 0.0 || visible.h <= 0.0 {
        return (x, y);
    }
    let right = visible.x + visible.w;
    if x + panel_w > right {
        x = right - panel_w;
    }
    if x < visible.x {
        x = visible.x;
    }
    let top = visible.y + visible.h;
    if y > top {
        y = top;
    }
    if y - panel_h < visible.y {
        y = visible.y + panel_h;
    }
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Frame = Frame::new(0.0, 0.0, 1440.0, 875.0);

    #[test]
    fn sits_under_the_item() {
        let item = Frame::new(1000.0, 876.0, 24.0, 24.0);
        assert_eq!(panel_top_left(item, 360.0, 100.0, SCREEN), (1000.0, 872.0));
    }

    #[test]
    fn stays_inside_on_the_right() {
        let item = Frame::new(1420.0, 876.0, 24.0, 24.0);
        assert_eq!(panel_top_left(item, 360.0, 100.0, SCREEN), (1080.0, 872.0));
    }

    #[test]
    fn stays_inside_on_a_second_screen_to_the_left() {
        let left = Frame::new(-1920.0, 0.0, 1920.0, 1055.0);
        let item = Frame::new(-2000.0, 1100.0, 24.0, 24.0);
        assert_eq!(panel_top_left(item, 360.0, 100.0, left), (-1920.0, 1055.0));
    }

    #[test]
    fn a_tiny_screen_keeps_the_panel_on_it() {
        let small = Frame::new(0.0, 0.0, 800.0, 80.0);
        let item = Frame::new(10.0, 81.0, 24.0, 24.0);
        let (_, y) = panel_top_left(item, 360.0, 100.0, small);
        assert_eq!(y, 100.0);
    }

    #[test]
    fn unknown_screen_uses_the_item() {
        let item = Frame::new(5.0, 6.0, 1.0, 1.0);
        assert_eq!(
            panel_top_left(item, 10.0, 10.0, Frame::new(0.0, 0.0, 0.0, 0.0)),
            (5.0, 2.0)
        );
    }
}
