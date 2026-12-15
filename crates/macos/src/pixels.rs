//! Pixel layout detection and conversion of 32-bit bitmaps (as Quartz hands
//! them out, rows possibly padded) to tightly packed RGBA8.

/// Byte offsets of the colour channels inside one 4-byte pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelLayout {
    pub r: usize,
    pub g: usize,
    pub b: usize,
}

impl PixelLayout {
    /// B, G, R, A in memory (ScreenCaptureKit's SDR output).
    pub const BGRA: Self = Self { r: 2, g: 1, b: 0 };
    pub const RGBA: Self = Self { r: 0, g: 1, b: 2 };
    pub const ARGB: Self = Self { r: 1, g: 2, b: 3 };
    pub const ABGR: Self = Self { r: 3, g: 2, b: 1 };
}

const ALPHA_INFO_MASK: u32 = 0x1F;
const BYTE_ORDER_MASK: u32 = 0x7000;
const BYTE_ORDER_DEFAULT: u32 = 0;
const BYTE_ORDER_32_LITTLE: u32 = 2 << 12;
const BYTE_ORDER_32_BIG: u32 = 4 << 12;
/// `kCGImagePixelFormatMask`: anything but packed 8-bit channels is refused.
const PIXEL_FORMAT_MASK: u32 = 0xF_0000;
const FLOAT_COMPONENTS: u32 = 1 << 8;

/// The channel layout of a `CGImage` with these properties, or `None` when
/// it is not a plain 8-bit, 4-channel bitmap (convert those another way).
pub fn layout_from_bitmap_info(
    bits_per_pixel: usize,
    bits_per_component: usize,
    bitmap_info: u32,
) -> Option<PixelLayout> {
    if bits_per_pixel != 32
        || bits_per_component != 8
        || bitmap_info & PIXEL_FORMAT_MASK != 0
        || bitmap_info & FLOAT_COMPONENTS != 0
    {
        return None;
    }
    // kCGImageAlpha*: 1 PremultipliedLast, 2 PremultipliedFirst, 3 Last,
    // 4 First, 5 NoneSkipLast, 6 NoneSkipFirst.
    let alpha_first = match bitmap_info & ALPHA_INFO_MASK {
        2 | 4 | 6 => true,
        1 | 3 | 5 => false,
        _ => return None,
    };
    let little = match bitmap_info & BYTE_ORDER_MASK {
        BYTE_ORDER_32_LITTLE => true,
        BYTE_ORDER_DEFAULT | BYTE_ORDER_32_BIG => false,
        _ => return None,
    };
    Some(match (alpha_first, little) {
        (true, true) => PixelLayout::BGRA,
        (false, true) => PixelLayout::ABGR,
        (true, false) => PixelLayout::ARGB,
        (false, false) => PixelLayout::RGBA,
    })
}

/// Copy a 32-bit bitmap with `bytes_per_row` (>= `width * 4`) into packed
/// RGBA8. Alpha is set to 255: a screen grab is opaque, and premultiplied or
/// skipped alpha would only confuse later stages. `None` when the buffer is
/// too short for the stated geometry.
pub fn to_rgba(
    data: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    layout: PixelLayout,
) -> Option<Vec<u8>> {
    let row_bytes = width.checked_mul(4)?;
    if bytes_per_row < row_bytes {
        return None;
    }
    let needed = if height == 0 {
        0
    } else {
        bytes_per_row
            .checked_mul(height - 1)?
            .checked_add(row_bytes)?
    };
    if data.len() < needed {
        return None;
    }
    let mut out = Vec::with_capacity(row_bytes.checked_mul(height)?);
    for y in 0..height {
        let start = y * bytes_per_row;
        let row = data.get(start..start + row_bytes)?;
        for px in row.chunks_exact(4) {
            let (Some(&r), Some(&g), Some(&b)) =
                (px.get(layout.r), px.get(layout.g), px.get(layout.b))
            else {
                return None;
            };
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Some(out)
}

/// BGRA rows (ScreenCaptureKit's default) -> packed RGBA8.
pub fn bgra_to_rgba(
    data: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
) -> Option<Vec<u8>> {
    to_rgba(data, width, height, bytes_per_row, PixelLayout::BGRA)
}

/// Output size whose long edge is at most `max_edge`, keeping the aspect
/// ratio and never upscaling. Sides are at least 1.
pub fn fit_size(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let (w, h) = (width.max(1), height.max(1));
    let long = w.max(h);
    if max_edge == 0 || long <= max_edge {
        return (w, h);
    }
    let s = f64::from(max_edge) / f64::from(long);
    let fw = (f64::from(w) * s).round().max(1.0) as u32;
    let fh = (f64::from(h) * s).round().max(1.0) as u32;
    (fw.min(max_edge), fh.min(max_edge))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_quartz_layouts() {
        // kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little.
        assert_eq!(
            layout_from_bitmap_info(32, 8, 2 | (2 << 12)),
            Some(PixelLayout::BGRA)
        );
        // kCGImageAlphaNoneSkipFirst | 32Little.
        assert_eq!(
            layout_from_bitmap_info(32, 8, 6 | (2 << 12)),
            Some(PixelLayout::BGRA)
        );
        // kCGImageAlphaPremultipliedLast, default order.
        assert_eq!(layout_from_bitmap_info(32, 8, 1), Some(PixelLayout::RGBA));
        assert_eq!(
            layout_from_bitmap_info(32, 8, 4 | (4 << 12)),
            Some(PixelLayout::ARGB)
        );
        assert_eq!(
            layout_from_bitmap_info(32, 8, 5 | (2 << 12)),
            Some(PixelLayout::ABGR)
        );
    }

    #[test]
    fn refuses_other_formats() {
        assert_eq!(layout_from_bitmap_info(24, 8, 0), None);
        assert_eq!(layout_from_bitmap_info(64, 16, 1), None);
        assert_eq!(layout_from_bitmap_info(32, 8, 0), None); // no alpha slot
        assert_eq!(layout_from_bitmap_info(32, 8, 1 | (1 << 12)), None); // 16-bit order
        assert_eq!(layout_from_bitmap_info(32, 8, 1 | (1 << 16)), None); // packed 10-bit
        assert_eq!(layout_from_bitmap_info(32, 8, 1 | (1 << 8)), None); // float
    }

    #[test]
    fn converts_bgra_with_row_padding() {
        // 2x2 image, 12 bytes per row (4 bytes padding, filled with 0xEE).
        let data = [
            1, 2, 3, 9, 4, 5, 6, 9, 0xEE, 0xEE, 0xEE, 0xEE, //
            7, 8, 9, 9, 10, 11, 12, 9, 0xEE, 0xEE, 0xEE, 0xEE,
        ];
        let out = bgra_to_rgba(&data, 2, 2, 12).unwrap();
        assert_eq!(
            out,
            vec![3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]
        );
    }

    #[test]
    fn last_row_may_omit_padding() {
        let data = [1, 2, 3, 0, 0xEE, 0xEE, 0xEE, 0xEE, 4, 5, 6, 0];
        let out = to_rgba(&data, 1, 2, 8, PixelLayout::RGBA).unwrap();
        assert_eq!(out, vec![1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn short_or_inconsistent_buffers_fail() {
        assert_eq!(bgra_to_rgba(&[0; 15], 2, 2, 8), None);
        assert_eq!(bgra_to_rgba(&[0; 64], 4, 2, 8), None); // stride < width*4
        assert_eq!(bgra_to_rgba(&[], 0, 0, 0), Some(vec![]));
    }

    #[test]
    fn other_layouts() {
        let px = [10, 20, 30, 40];
        assert_eq!(
            to_rgba(&px, 1, 1, 4, PixelLayout::ARGB).unwrap(),
            vec![20, 30, 40, 255]
        );
        assert_eq!(
            to_rgba(&px, 1, 1, 4, PixelLayout::ABGR).unwrap(),
            vec![40, 30, 20, 255]
        );
    }

    #[test]
    fn fit_size_caps_the_long_edge() {
        assert_eq!(fit_size(2880, 1800, 1280), (1280, 800));
        assert_eq!(fit_size(1800, 2880, 1280), (800, 1280));
        assert_eq!(fit_size(1000, 500, 1280), (1000, 500));
        assert_eq!(fit_size(5120, 10, 1280), (1280, 3));
        assert_eq!(fit_size(0, 0, 1280), (1, 1));
        assert_eq!(fit_size(3000, 2000, 0), (3000, 2000));
    }
}
