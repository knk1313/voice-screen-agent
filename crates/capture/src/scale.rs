//! サイズ調整、バイリニア縮小、JPEG エンコード。

use bytes::Bytes;
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use vsa_types::{CaptureError, RawImage, fit_size};

/// 1枚の画像がモデルに渡すときの画像トークン数。28x28 px のパッチ1つが1トークン
/// (Anthropic の vision の文書)。長辺が上限を超える画像は、モデルの側で縮小される。
pub fn visual_tokens(width: u32, height: u32) -> u32 {
    width.div_ceil(28) * height.div_ceil(28)
}

/// バッファが本当に `width * height` 個の RGBA ピクセルを持つときに true を返す。
pub(crate) fn is_valid(img: &RawImage) -> bool {
    let need = (img.width as usize)
        .checked_mul(img.height as usize)
        .and_then(|n| n.checked_mul(4));
    img.width > 0 && img.height > 0 && need.is_some_and(|n| img.rgba.len() >= n)
}

/// 長辺が `max_edge` 以下になるように画像を縮小する。すでに収まっている場合や
/// 不正な画像の場合は、入力をそのまま(コピーせず)返す。
pub fn downscale(img: RawImage, max_edge: u32) -> RawImage {
    match resized(&img, max_edge) {
        Some(out) => out,
        None => img,
    }
}

/// 縮小したコピーを返す。縮小が不要または不可能なときは `None`。
pub(crate) fn resized(img: &RawImage, max_edge: u32) -> Option<RawImage> {
    let mut out = RawImage::empty();
    resize_into(img, max_edge, &mut out).then_some(out)
}

/// `img` を `out` に縮小し、`out` の確保済みメモリを再利用する。縮小が不要または
/// 不可能なときは `out` に触れず false を返す。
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

/// バイリニア写像の1軸分。出力の各インデックスについて、参照元の2つのインデックスと、
/// 2つ目に掛ける8ビットの重みを持つ。
fn axis_taps(src: usize, dst: usize) -> Vec<(usize, usize, u32)> {
    let last = src.saturating_sub(1);
    (0..dst)
        .map(|i| {
            // ピクセル中心の対応づけを16.16固定小数点で行う。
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
        for (opx, &(x0, x1, fx)) in orow.as_chunks_mut::<4>().0.iter_mut().zip(&xs) {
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

/// ベースライン JPEG にエンコードする。アルファは捨てる。`quality` は 1..=100 に丸める。
pub fn encode_jpeg(img: &RawImage, quality: u8) -> Result<Bytes, CaptureError> {
    encode_jpeg_with(img, quality, &mut Vec::new())
}

/// [`encode_jpeg`] に、呼び出し側が持つ RGB 作業バッファを渡す版。長時間動くループが
/// 毎回確保せずに RGBA から RGB へ変換できる。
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
    for &[r, g, b, _] in img.rgba.as_chunks::<4>().0.iter().take(pixels) {
        rgb.extend_from_slice(&[r, g, b]);
    }
    let mut out = Vec::with_capacity(pixels / 8 + 1024);
    JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100))
        .encode(rgb, img.width, img.height, ExtendedColorType::Rgb8)
        .map_err(|e| CaptureError::Failed(format!("jpeg encode: {e}")))?;
    Ok(Bytes::from(out))
}

#[cfg(test)]
mod tests {
    #[test]
    fn visual_tokens_count_28_px_patches() {
        assert_eq!(super::visual_tokens(1000, 1000), 1296);
        assert_eq!(super::visual_tokens(1092, 1092), 1521);
        assert_eq!(super::visual_tokens(200, 200), 64);
        assert_eq!(super::visual_tokens(1, 1), 1);
        assert_eq!(super::visual_tokens(1120, 727), 1040);
        assert_eq!(super::visual_tokens(1008, 655), 864);
        assert_eq!(super::visual_tokens(0, 100), 0);
    }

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
        assert!(
            out.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [10, 120, 250, 255])
        );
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
            for px in row[(w as usize / 2) * 4..].as_chunks_mut::<4>().0 {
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
        assert!(
            out.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [1, 2, 3, 255])
        );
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
