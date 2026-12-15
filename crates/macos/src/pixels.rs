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

/// [`to_rgba_into`] into a new buffer (tests).
#[cfg(test)]
pub fn to_rgba(
    data: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    layout: PixelLayout,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    to_rgba_into(data, width, height, bytes_per_row, layout, &mut out)?;
    Some(out)
}

/// Copy a 32-bit bitmap with `bytes_per_row` (>= `width * 4`) into packed
/// RGBA8. Alpha is set to 255: a screen grab is opaque, and premultiplied or
/// skipped alpha would only confuse later stages. `None` when the buffer is
/// too short for the stated geometry.
///
/// `out` is resized to exactly
/// `width * height * 4` bytes (reusing its allocation) and every pixel is
/// written in place, so a grabber keeps one allocation for the whole
/// session and never pushes pixel by pixel. On `None` its content is
/// unspecified.
pub fn to_rgba_into(
    data: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    layout: PixelLayout,
    out: &mut Vec<u8>,
) -> Option<()> {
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
    out.resize(row_bytes.checked_mul(height)?, 0);
    if row_bytes == 0 {
        return Some(());
    }
    // One monomorphised loop per common layout keeps the inner loop free of
    // run-time channel offsets.
    match layout {
        PixelLayout::BGRA => convert(data, bytes_per_row, row_bytes, out, |[b, g, r, _]| {
            [r, g, b]
        }),
        PixelLayout::RGBA => convert(data, bytes_per_row, row_bytes, out, |[r, g, b, _]| {
            [r, g, b]
        }),
        PixelLayout::ARGB => convert(data, bytes_per_row, row_bytes, out, |[_, r, g, b]| {
            [r, g, b]
        }),
        PixelLayout::ABGR => convert(data, bytes_per_row, row_bytes, out, |[_, b, g, r]| {
            [r, g, b]
        }),
        other => convert(data, bytes_per_row, row_bytes, out, |px| {
            let at = |i: usize| px.get(i).copied().unwrap_or(0);
            [at(other.r), at(other.g), at(other.b)]
        }),
    }
}

/// Write every destination row of `out` (rows of `row_bytes`) from the
/// matching source row of `data` (rows of `bytes_per_row`), mapping each
/// source pixel to R, G, B and setting alpha to 255. The caller has checked
/// that `data` holds all rows.
fn convert(
    data: &[u8],
    bytes_per_row: usize,
    row_bytes: usize,
    out: &mut [u8],
    rgb: impl Fn([u8; 4]) -> [u8; 3],
) -> Option<()> {
    for (y, dst_row) in out.chunks_exact_mut(row_bytes).enumerate() {
        let start = y.checked_mul(bytes_per_row)?;
        let src_row = data.get(start..start.checked_add(row_bytes)?)?;
        for (dst, src) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
            let (&[s0, s1, s2, s3], [d0, d1, d2, d3]) = (src, dst) else {
                return None;
            };
            let [r, g, b] = rgb([s0, s1, s2, s3]);
            (*d0, *d1, *d2, *d3) = (r, g, b, 255);
        }
    }
    Some(())
}

/// BGRA rows (ScreenCaptureKit's default) -> packed RGBA8.
#[cfg(test)]
pub fn bgra_to_rgba(
    data: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
) -> Option<Vec<u8>> {
    to_rgba(data, width, height, bytes_per_row, PixelLayout::BGRA)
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
    fn h2_to_rgba_into_reuses_the_allocation_and_writes_in_place() {
        let mut out = Vec::with_capacity(1024);
        let ptr = out.as_ptr();
        let data = [1, 2, 3, 4, 5, 6, 7, 8];
        to_rgba_into(&data, 2, 1, 8, PixelLayout::BGRA, &mut out).unwrap();
        assert_eq!(out, vec![3, 2, 1, 255, 7, 6, 5, 255]);
        assert_eq!(out.as_ptr(), ptr, "no new allocation");
        // A smaller frame shrinks the length, keeps the allocation.
        to_rgba_into(&data[..4], 1, 1, 4, PixelLayout::RGBA, &mut out).unwrap();
        assert_eq!(out, vec![1, 2, 3, 255]);
        assert_eq!(out.as_ptr(), ptr);
    }

    #[test]
    fn h2_unusual_layout_goes_through_the_generic_path() {
        let odd = PixelLayout { r: 1, g: 0, b: 3 };
        let mut out = Vec::new();
        to_rgba_into(&[10, 20, 30, 40], 1, 1, 4, odd, &mut out).unwrap();
        assert_eq!(out, vec![20, 10, 40, 255]);
    }

    #[test]
    fn zero_width_gives_an_empty_image() {
        let mut out = vec![1, 2, 3];
        to_rgba_into(&[], 0, 5, 0, PixelLayout::RGBA, &mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn to_rgba_into_replaces_the_buffer_content() {
        let mut out = vec![9; 64];
        to_rgba_into(&[1, 2, 3, 4], 1, 1, 4, PixelLayout::RGBA, &mut out).unwrap();
        assert_eq!(out, vec![1, 2, 3, 255]);
    }
}
