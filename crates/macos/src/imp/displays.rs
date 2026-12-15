//! Display list and pointer position (Quartz Display Services).

use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGError, CGEvent,
    CGGetActiveDisplayList, CGMainDisplayID,
};
use vsa_types::frame::DisplayGeometry;
use vsa_types::geometry::GlobalPoint;

const MAX_DISPLAYS: usize = 32;

/// Active display ids, as the system reports them.
fn active_display_ids() -> Vec<CGDirectDisplayID> {
    let mut ids = [0 as CGDirectDisplayID; MAX_DISPLAYS];
    let mut count: u32 = 0;
    // SAFETY: `ids` holds MAX_DISPLAYS entries and the call writes at most
    // that many; `count` is a valid out-pointer.
    let err = unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
    if err != CGError::Success {
        return Vec::new();
    }
    ids.iter()
        .take((count as usize).min(MAX_DISPLAYS))
        .copied()
        .collect()
}

/// Geometry of one display in global points, with its backing scale.
pub(crate) fn geometry(id: CGDirectDisplayID) -> DisplayGeometry {
    let b = CGDisplayBounds(id);
    let mut scale = 1.0;
    if let Some(mode) = CGDisplayCopyDisplayMode(id) {
        let w = CGDisplayMode::width(Some(&mode));
        let pw = CGDisplayMode::pixel_width(Some(&mode));
        if w > 0 && pw > 0 {
            scale = pw as f64 / w as f64;
        }
    }
    DisplayGeometry {
        display_id: id,
        origin_x: b.origin.x,
        origin_y: b.origin.y,
        width_pt: b.size.width,
        height_pt: b.size.height,
        scale,
    }
}

pub fn displays() -> Vec<DisplayGeometry> {
    let main = CGMainDisplayID();
    let mut ids = active_display_ids();
    ids.sort_by_key(|id| *id != main);
    ids.into_iter()
        .map(geometry)
        .filter(|d| d.width_pt > 0.0 && d.height_pt > 0.0)
        .collect()
}

pub fn cursor_position() -> Option<GlobalPoint> {
    let ev = CGEvent::new(None)?;
    let p = CGEvent::location(Some(&ev));
    Some(GlobalPoint::new(p.x, p.y))
}
