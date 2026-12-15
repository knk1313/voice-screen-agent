//! Size fitting, bilinear downscale and JPEG encoding.

use bytes::Bytes;
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use vsa_types::{CaptureError, RawImage, fit_size};

/// True when the buffer really holds `width * height` RGBA pixels.
pub(crate) fn is_valid(img: &RawImage) -> bool {
    let need = (img.width as usize)
        .checked_mul(img.height as usize)
        .and_then(|n| n.checked_mul(4));
    img.width > 0 && img.height > 0 && need.is_some_and(|n| img.rgba.len() >= n)
}

/// Scale the image so its long edge is at most `max_edge`. Returns the input
/// untouched (no copy) when it already fits or is malformed.
pub fn downscale(img: RawImage, max_edge: u32) -> RawImage {
    match resized(&img, max_edge) {
        Some(out) => out,
        None => img,
    }
}

/// The downscaled copy, or `None` when no scaling is needed or possible.
pub(crate) fn resized(img: &RawImage, max_edge: u32) -> Option<RawImage> {
    let mut out = RawImage::empty();
    resize_into(img, max_edge, &mut out).then_some(out)
}

/// Downscale `img` into `out`, reusing its allocation. Returns false (and
/// leaves `out` alone) when no scaling is needed or possible.
pub(crate) fn resize_into(img: &RawImage, max_edge: u32, out: &mut RawImage) -> bool {
    if !is_valid(img) {
        return false;
    }
    let (nw, nh) = fit_size(img.width, img.height, max_edge);
    if (nw, nh) == (img.width, img.height) {
        return false;
    }
    bilinear(img, nw, nh, out);
    true
}

/// One axis of the bilinear map: for each output index the two source
/// indices and the 8-bit weight of the second.
fn axis_taps(src: usize, dst: usize) -> Vec<(usize, usize, u32)> {
    let last = src.saturating_sub(1);
    (0..dst)
        .map(|i| {
            // Pixel-centre mapping in 16.16 fixed point.
            let pos = (((2 * i + 1) * src) << 16) / (2 * dst);
            let pos = pos.saturating_sub(1 << 15);
            let i0 = (pos >> 16).min(last);
            let i1 = (i0 + 1).min(last);
            let frac = ((pos & 0xFFFF) >> 8) as u32;
            (i0, i1, frac)
        })
        .collect()
}

fn bilinear(img: &RawImage, nw: u32, nh: u32, dst: &mut RawImage) {
    let (sw, sh) = (img.width as usize, img.height as usize);
    let (dw, dh) = (nw as usize, nh as usize);
    let xs = axis_taps(sw, dw);
    let ys = axis_taps(sh, dh);
    let out = &mut dst.rgba;
    out.clear();
    out.resize(dw * dh * 4, 0);
    let stride = sw * 4;
    for (orow, &(y0, y1, fy)) in out.chunks_exact_mut(dw * 4).zip(&ys) {
        let (Some(r0), Some(r1)) = (
            img.rgba.get(y0 * stride..(y0 + 1) * stride),
            img.rgba.get(y1 * stride..(y1 + 1) * stride),
        ) else {
            continue;
        };
        for (opx, &(x0, x1, fx)) in orow.chunks_exact_mut(4).zip(&xs) {
            for (ch, o) in opx.iter_mut().enumerate() {
                let at = |row: &[u8], x: usize| row.get(x * 4 + ch).copied().map_or(0, u32::from);
                let top = at(r0, x0) * (256 - fx) + at(r0, x1) * fx;
                let bot = at(r1, x0) * (256 - fx) + at(r1, x1) * fx;
                *o = ((top * (256 - fy) + bot * fy + (1 << 15)) >> 16) as u8;
            }
        }
    }
    dst.width = nw;
    dst.height = nh;
}

/// Encode as baseline JPEG. Alpha is dropped. `quality` is clamped to 1..=100.
pub fn encode_jpeg(img: &RawImage, quality: u8) -> Result<Bytes, CaptureError> {
    encode_jpeg_with(img, quality, &mut Vec::new())
}

/// [`encode_jpeg`] with a caller-owned RGB scratch buffer, so a long-running
/// loop converts RGBA to RGB without allocating each time.
pub(crate) fn encode_jpeg_with(
    img: &RawImage,
    quality: u8,
    rgb: &mut Vec<u8>,
) -> Result<Bytes, CaptureError> {
    if !is_valid(img) {
        return Err(CaptureError::Failed(
            "image buffer does not match its size".into(),
        ));
    }
    let pixels = img.width as usize * img.height as usize;
    rgb.clear();
    rgb.reserve(pixels * 3);
    for px in img.rgba.chunks_exact(4).take(pixels) {
        rgb.extend_from_slice(px.get(..3).unwrap_or(&[0, 0, 0]));
    }
    let mut out = Vec::with_capacity(pixels / 8 + 1024);
    JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100))
        .encode(rgb, img.width, img.height, ExtendedColorType::Rgb8)
        .map_err(|e| CaptureError::Failed(format!("jpeg encode: {e}")))?;
    Ok(Bytes::from(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, px: [u8; 4]) -> RawImage {
        RawImage {
            width: w,
            height: h,
            rgba: px
                .iter()
                .copied()
                .cycle()
                .take((w * h * 4) as usize)
                .collect(),
        }
    }

    #[test]
    fn downscale_size_and_solid_content() {
        let out = downscale(solid(400, 200, [10, 120, 250, 255]), 100);
        assert_eq!((out.width, out.height), (100, 50));
        assert_eq!(out.rgba.len(), 100 * 50 * 4);
        assert!(out.rgba.chunks_exact(4).all(|p| p == [10, 120, 250, 255]));
    }

    #[test]
    fn downscale_keeps_small_images_and_bad_buffers() {
        let img = solid(50, 20, [1, 2, 3, 255]);
        let out = downscale(img.clone(), 100);
        assert_eq!(out.rgba, img.rgba);
        let bad = RawImage {
            width: 10,
            height: 10,
            rgba: vec![0; 4],
        };
        assert_eq!(downscale(bad, 5).rgba.len(), 4);
    }

    #[test]
    fn downscale_preserves_left_right_halves() {
        let (w, h) = (200u32, 100u32);
        let mut img = solid(w, h, [0, 0, 0, 255]);
        for row in img.rgba.chunks_exact_mut((w * 4) as usize) {
            for px in row[(w as usize / 2) * 4..].chunks_exact_mut(4) {
                px[..3].copy_from_slice(&[255, 255, 255]);
            }
        }
        let out = downscale(img, 50);
        assert_eq!((out.width, out.height), (50, 25));
        let at = |x: usize| out.rgba[(10 * 50 + x) * 4];
        assert_eq!(at(2), 0);
        assert_eq!(at(47), 255);
        assert!(at(25) > 200 || at(24) < 50);
    }

    #[test]
    fn resize_into_reuses_the_destination_allocation() {
        let src = solid(400, 200, [10, 120, 250, 255]);
        let mut out = RawImage::empty();
        assert!(resize_into(&src, 100, &mut out));
        assert_eq!((out.width, out.height), (100, 50));
        let ptr = out.rgba.as_ptr();
        assert!(resize_into(&solid(400, 200, [1, 2, 3, 255]), 100, &mut out));
        assert_eq!(out.rgba.as_ptr(), ptr, "same buffer");
        assert!(out.rgba.chunks_exact(4).all(|p| p == [1, 2, 3, 255]));
        assert!(!resize_into(&src, 1000, &mut out), "no scaling needed");
    }

    #[test]
    fn encode_with_scratch_reuses_the_rgb_buffer() {
        let img = solid(64, 48, [200, 30, 30, 255]);
        let mut rgb = Vec::new();
        let a = encode_jpeg_with(&img, 70, &mut rgb).unwrap();
        let ptr = rgb.as_ptr();
        let b = encode_jpeg_with(&img, 70, &mut rgb).unwrap();
        assert_eq!(rgb.as_ptr(), ptr);
        assert_eq!(a, b);
        assert_eq!(a, encode_jpeg(&img, 70).unwrap());
    }

    #[test]
    fn jpeg_round_trips_to_same_size() {
        let img = solid(64, 48, [200, 30, 30, 255]);
        let jpeg = encode_jpeg(&img, 70).unwrap();
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        let dec = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(dec.dimensions(), (64, 48));
        let p = dec.get_pixel(10, 10);
        assert!(p[0] > 170 && p[1] < 70 && p[2] < 70, "{p:?}");
    }

    #[test]
    fn jpeg_rejects_bad_buffer_and_clamps_quality() {
        let bad = RawImage {
            width: 4,
            height: 4,
            rgba: vec![0; 8],
        };
        assert!(encode_jpeg(&bad, 70).is_err());
        let img = solid(8, 8, [0, 0, 0, 255]);
        assert!(encode_jpeg(&img, 0).is_ok());
        assert!(encode_jpeg(&img, 255).is_ok());
    }
}
