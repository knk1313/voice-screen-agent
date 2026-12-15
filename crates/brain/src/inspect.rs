//! `inspect X Y W H`: a zoomed crop of the frame for the next turn.

use std::io::Cursor;

use bytes::Bytes;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{ImageFormat, load_from_memory_with_format};
use vsa_types::{Frame, Rect};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::fakes::jpeg_frame;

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
