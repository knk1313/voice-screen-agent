//! `inspect X Y W H`: a zoomed crop of the frame for the next turn; and the
//! frame comparisons the dispatcher uses to tell whether the screen a
//! command was judged on is still the screen.

use std::io::Cursor;

use bytes::Bytes;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageFormat, load_from_memory_with_format};
use vsa_types::{Frame, Point, Rect};

/// Longest edge the crop is scaled toward.
const TARGET_EDGE: f64 = 640.0;
/// Never upscale more than this.
const MAX_SCALE: f64 = 4.0;
const QUALITY: u8 = 80;

/// Crop `rect` out of `frame` (clamped to it), upscale up to 4x toward a
/// 640 px long edge, and encode it as a new JPEG frame. Blocking (decode and
/// encode): call it off the async runtime.
pub(crate) fn crop(frame: &Frame, rect: Rect) -> Result<Frame, String> {
    let img = load_from_memory_with_format(&frame.jpeg, ImageFormat::Jpeg)
        .map_err(|e| format!("cannot decode the screenshot: {e}"))?;
    let (w, h) = (
        i64::from(img.width().min(frame.width)),
        i64::from(img.height().min(frame.height)),
    );
    let x0 = i64::from(rect.x).clamp(0, w);
    let y0 = i64::from(rect.y).clamp(0, h);
    let x1 = (i64::from(rect.x) + i64::from(rect.w)).clamp(0, w);
    let y1 = (i64::from(rect.y) + i64::from(rect.h)).clamp(0, h);
    if x1 <= x0 || y1 <= y0 {
        return Err("the region is outside the screenshot".to_owned());
    }
    let to_u32 = |v: i64| u32::try_from(v).map_err(|_| "region too large".to_owned());
    let (cx, cy, cw, ch) = (to_u32(x0)?, to_u32(y0)?, to_u32(x1 - x0)?, to_u32(y1 - y0)?);
    let mut crop = img.crop_imm(cx, cy, cw, ch);
    let scale = MAX_SCALE.min(TARGET_EDGE / f64::from(cw.max(ch).max(1)));
    if scale > 1.0 {
        let nw = (f64::from(cw) * scale) as u32;
        let nh = (f64::from(ch) * scale) as u32;
        crop = crop.resize_exact(nw.max(1), nh.max(1), FilterType::Triangle);
    }
    let rgb = crop.to_rgb8();
    let mut out = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut out, QUALITY)
        .encode_image(&rgb)
        .map_err(|e| format!("cannot encode the crop: {e}"))?;
    Ok(Frame {
        jpeg: Bytes::from(out.into_inner()),
        width: rgb.width(),
        height: rgb.height(),
        t: frame.t,
        seq: frame.seq,
        display: None,
        changed: false,
        diff: 0.0,
        changed_rect: None,
        label: format!("inspect {cx},{cy} {cw}x{ch}"),
    })
}

/// Side of the square compared around a target point, and of the tiles
/// [`changed_area`] compares.
pub(crate) const COMPARE_BOX: i32 = 96;
/// Mean absolute luma difference (0..=255) above which a box counts as
/// changed. JPEG noise between two encodings of the same screen and a
/// blinking caret stay well below it; a new button, dialog or page does not.
const CHANGED_LUMA: f64 = 4.0;

type Luma = image::ImageBuffer<image::Luma<u8>, Vec<u8>>;

/// Both frames decoded to grayscale, or `None` when they cannot be
/// compared pixel for pixel (another size, a JPEG that does not decode):
/// callers count that as changed.
fn decode_pair(before: &Frame, after: &Frame) -> Option<(Luma, Luma)> {
    if (before.width, before.height) != (after.width, after.height) {
        return None;
    }
    let decode = |f: &Frame| {
        load_from_memory_with_format(&f.jpeg, ImageFormat::Jpeg)
            .ok()
            .map(|img| img.to_luma8())
    };
    let (a, b) = (decode(before)?, decode(after)?);
    (a.dimensions() == b.dimensions()).then_some((a, b))
}

/// Whether the box `x0..x1` x `y0..y1` differs by more than
/// [`CHANGED_LUMA`] on average. An empty box counts as changed.
fn box_changed(a: &Luma, b: &Luma, (x0, x1): (u32, u32), (y0, y1): (u32, u32)) -> bool {
    let mut sum = 0.0;
    let mut n = 0.0;
    for y in y0..y1 {
        for x in x0..x1 {
            if let (Some(pa), Some(pb)) = (a.get_pixel_checked(x, y), b.get_pixel_checked(x, y)) {
                sum += f64::from(pa.0[0].abs_diff(pb.0[0]));
                n += 1.0;
            }
        }
    }
    n == 0.0 || sum / n > CHANGED_LUMA
}

/// The same frame: nothing to decode.
fn same_frame(before: &Frame, after: &Frame) -> bool {
    before.seq == after.seq && before.jpeg == after.jpeg
}

/// Whether the screen around any of `points` differs between `before` and
/// `after` (a [`COMPARE_BOX`] square around each, clamped to the frame).
/// Frames of different sizes, and frames that cannot be decoded, count as
/// changed. Blocking (decodes JPEGs): call it off the async runtime.
pub(crate) fn region_changed(before: &Frame, after: &Frame, points: &[Point]) -> bool {
    if same_frame(before, after) {
        return false;
    }
    let Some((a, b)) = decode_pair(before, after) else {
        return true;
    };
    let (w, h) = a.dimensions();
    let half = COMPARE_BOX / 2;
    let clamp = |v: i32, max: u32| u32::try_from(v.max(0)).unwrap_or(0).min(max);
    points.iter().any(|p| {
        let xs = (clamp(p.x - half, w), clamp(p.x + half, w));
        let ys = (clamp(p.y - half, h), clamp(p.y + half, h));
        box_changed(&a, &b, xs, ys)
    })
}

/// The share (0..=1) of the frame's [`COMPARE_BOX`] tiles whose mean luma
/// differs between `before` and `after` by more than the noise threshold.
/// 1.0 for frames of different sizes and frames that cannot be decoded.
/// Blocking (decodes JPEGs): call it off the async runtime.
pub(crate) fn changed_area(before: &Frame, after: &Frame) -> f64 {
    if same_frame(before, after) {
        return 0.0;
    }
    let Some((a, b)) = decode_pair(before, after) else {
        return 1.0;
    };
    let (w, h) = a.dimensions();
    let side = COMPARE_BOX.unsigned_abs();
    let mut tiles = 0u32;
    let mut changed = 0u32;
    for y0 in (0..h).step_by(side as usize) {
        for x0 in (0..w).step_by(side as usize) {
            tiles += 1;
            let xs = (x0, x0.saturating_add(side).min(w));
            let ys = (y0, y0.saturating_add(side).min(h));
            if box_changed(&a, &b, xs, ys) {
                changed += 1;
            }
        }
    }
    if tiles == 0 {
        return 1.0;
    }
    f64::from(changed) / f64::from(tiles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fakes::{corner_jpeg, jpeg_frame, other_jpeg};

    #[test]
    fn the_same_screen_is_unchanged_and_a_new_one_is_changed() {
        let before = jpeg_frame(400, 300, 1);
        let same = jpeg_frame(400, 300, 2);
        let p = [Point::new(200, 150)];
        assert!(!region_changed(&before, &before, &p));
        assert!(!region_changed(&before, &same, &p));
        let other = Frame {
            jpeg: other_jpeg(400, 300),
            ..jpeg_frame(400, 300, 3)
        };
        assert!(region_changed(&before, &other, &p));
        // Points at the edge are clamped; every point counts.
        assert!(region_changed(&before, &other, &[Point::new(0, 0)]));
        assert!(region_changed(&before, &jpeg_frame(200, 150, 4), &p));
        let broken = Frame {
            jpeg: bytes::Bytes::new(),
            ..jpeg_frame(400, 300, 5)
        };
        assert!(region_changed(&before, &broken, &p));
    }

    #[test]
    fn changed_area_is_the_share_of_tiles_that_differ() {
        let before = jpeg_frame(400, 300, 1);
        assert_eq!(changed_area(&before, &before), 0.0);
        assert_eq!(changed_area(&before, &jpeg_frame(400, 300, 2)), 0.0);
        let other = Frame {
            jpeg: other_jpeg(400, 300),
            ..jpeg_frame(400, 300, 3)
        };
        assert_eq!(changed_area(&before, &other), 1.0);
        assert_eq!(changed_area(&before, &jpeg_frame(200, 150, 4)), 1.0);
        let broken = Frame {
            jpeg: bytes::Bytes::new(),
            ..jpeg_frame(400, 300, 5)
        };
        assert_eq!(changed_area(&before, &broken), 1.0);
        // One changed corner tile out of 5 x 4.
        let corner = Frame {
            jpeg: corner_jpeg(400, 300),
            ..jpeg_frame(400, 300, 6)
        };
        let area = changed_area(&before, &corner);
        assert!((area - 1.0 / 20.0).abs() < 1e-9, "{area}");
    }

    #[test]
    fn crops_and_upscales_toward_640() {
        let frame = jpeg_frame(400, 300, 1);
        let out = crop(&frame, Rect::new(10, 20, 100, 50)).expect("crop");
        assert_eq!((out.width, out.height), (400, 200));
        assert_eq!(out.label, "inspect 10,20 100x50");
        assert!(load_from_memory_with_format(&out.jpeg, ImageFormat::Jpeg).is_ok());
    }

    #[test]
    fn clamps_to_the_frame_and_rejects_regions_outside_it() {
        let frame = jpeg_frame(400, 300, 1);
        let out = crop(&frame, Rect::new(-50, 250, 1000, 1000)).expect("crop");
        assert_eq!(out.label, "inspect 0,250 400x50");
        assert!(crop(&frame, Rect::new(500, 10, 10, 10)).is_err());
    }

    #[test]
    fn a_bad_jpeg_is_an_error_not_a_panic() {
        let mut frame = jpeg_frame(40, 30, 1);
        frame.jpeg = Bytes::from_static(b"not a jpeg");
        assert!(crop(&frame, Rect::new(0, 0, 10, 10)).is_err());
    }
}
