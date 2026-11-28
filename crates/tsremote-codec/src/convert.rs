//! Pixel format conversion and scaling.
//!
//! Captured frames are BGRA; H.264 works on NV12 (a full-resolution luma
//! plane followed by one half-resolution plane of interleaved U and V).
//! The conversion uses the BT.601 limited-range matrix.

/// Bytes of an NV12 image of the given (even) size.
pub fn nv12_len(width: u32, height: u32) -> usize {
    (width as usize * height as usize * 3) / 2
}

/// Size after shrinking by an integer `factor`, rounded down to even numbers.
pub fn shrunk_size(width: u32, height: u32, factor: u32) -> (u32, u32) {
    let factor = factor.max(1);
    ((width / factor) & !1, (height / factor) & !1)
}

/// Smallest integer factor that brings `width` down to at most `max_width`.
pub fn shrink_factor(width: u32, max_width: u32) -> u32 {
    width.div_ceil(max_width.max(2)).max(1)
}

/// Even, aspect-preserving stream size at the requested maximum width.
/// A zero limit retains the original size; smaller screens are never enlarged.
pub fn limited_size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    assert!(
        width >= 2 && height >= 2,
        "NV12 requires at least 2 × 2 pixels"
    );
    if max_width == 0 || max_width >= width {
        return (width & !1, height & !1);
    }
    let limit = if max_width == 0 {
        width
    } else {
        max_width.max(2)
    };
    let output_width = width.min(limit) & !1;
    let output_height =
        ((u64::from(height) * u64::from(output_width) / u64::from(width)) as u32 & !1).max(2);
    (output_width, output_height)
}

/// Converts BGRA to NV12 at the requested width instead of rounding the
/// scaling ratio to an integer. Exact integer reductions keep the box filter;
/// other ratios use bilinear sampling with centered pixel coordinates.
pub fn bgra_to_nv12_limited(
    bgra: &[u8],
    width: u32,
    height: u32,
    max_width: u32,
    out: &mut Vec<u8>,
) -> (u32, u32) {
    bgra_to_nv12_limited_impl(bgra, width, height, max_width, out, true)
}

fn bgra_to_nv12_limited_impl(
    bgra: &[u8],
    width: u32,
    height: u32,
    max_width: u32,
    out: &mut Vec<u8>,
    vectorized: bool,
) -> (u32, u32) {
    let size = limited_size(width, height, max_width);
    if vectorized && std::is_x86_feature_detected!("avx2") {
        assert!(
            bgra.len() >= width as usize * height as usize * 4,
            "BGRA buffer is too small"
        );
        let factor = if max_width == 0 || max_width >= width {
            Some(1)
        } else {
            let factor = shrink_factor(width, size.0);
            (shrunk_size(width, height, factor) == size).then_some(factor)
        };
        // SAFETY: runtime feature detection guards AVX2; geometry and source
        // length are validated above. The implementation clamps every gather.
        unsafe { crate::simd::bgra_to_nv12(bgra, width, height, size.0, size.1, factor, out) };
        return size;
    }
    if max_width == 0 || max_width >= width {
        return bgra_to_nv12(bgra, width, height, 1, out);
    }
    let factor = shrink_factor(width, size.0);
    if shrunk_size(width, height, factor) == size {
        return bgra_to_nv12(bgra, width, height, factor, out);
    }
    assert!(
        bgra.len() >= width as usize * height as usize * 4,
        "BGRA buffer is too small"
    );
    let axis = |source: u32, target: u32| {
        (0..target)
            .map(|position| {
                let coordinate = ((u64::from(position) * 2 + 1) * u64::from(source) * 128
                    / u64::from(target))
                .saturating_sub(128);
                let first = ((coordinate >> 8) as u32).min(source - 1);
                let second = (first + 1).min(source - 1);
                (first as usize, second as usize, (coordinate & 255) as u32)
            })
            .collect::<Vec<_>>()
    };
    let horizontal = axis(width, size.0);
    let vertical = axis(height, size.1);
    let pixel = |x: usize, y: usize| {
        let (left, right, fx) = horizontal[x];
        let (top, bottom, fy) = vertical[y];
        let offsets = [
            (top * width as usize + left) * 4,
            (top * width as usize + right) * 4,
            (bottom * width as usize + left) * 4,
            (bottom * width as usize + right) * 4,
        ];
        let channel = |channel: usize| {
            let upper = u32::from(bgra[offsets[0] + channel]) * (256 - fx)
                + u32::from(bgra[offsets[1] + channel]) * fx;
            let lower = u32::from(bgra[offsets[2] + channel]) * (256 - fx)
                + u32::from(bgra[offsets[3] + channel]) * fx;
            ((upper * (256 - fy) + lower * fy + 32_768) >> 16) as i32
        };
        (channel(2), channel(1), channel(0))
    };
    rgb_to_nv12(size.0, size.1, out, pixel);
    size
}

#[inline]
fn luma(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8
}

/// Converts BGRA to NV12 while shrinking by an integer factor (box filter).
///
/// `out` receives `nv12_len(shrunk_size(..))` bytes. Returns the output size.
/// Rows or columns that do not fill a whole output pixel are cut off.
pub fn bgra_to_nv12(
    bgra: &[u8],
    width: u32,
    height: u32,
    factor: u32,
    out: &mut Vec<u8>,
) -> (u32, u32) {
    let factor = factor.max(1) as usize;
    let (ow, oh) = shrunk_size(width, height, factor as u32);
    let w = width as usize;
    assert!(
        bgra.len() >= w * height as usize * 4,
        "BGRA buffer is too small"
    );
    let area = (factor * factor) as i32;

    // Averaged RGB of one output pixel.
    let pixel = |ox: usize, oy: usize| -> (i32, i32, i32) {
        if factor == 1 {
            let i = (oy * w + ox) * 4;
            return (bgra[i + 2] as i32, bgra[i + 1] as i32, bgra[i] as i32);
        }
        let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
        for dy in 0..factor {
            let row = ((oy * factor + dy) * w + ox * factor) * 4;
            for dx in 0..factor {
                let i = row + dx * 4;
                b += bgra[i] as i32;
                g += bgra[i + 1] as i32;
                r += bgra[i + 2] as i32;
            }
        }
        (r / area, g / area, b / area)
    };

    rgb_to_nv12(ow, oh, out, pixel);
    (ow, oh)
}

fn rgb_to_nv12(
    width: u32,
    height: u32,
    out: &mut Vec<u8>,
    pixel: impl Fn(usize, usize) -> (i32, i32, i32),
) {
    let (ow_us, oh_us) = (width as usize, height as usize);
    out.clear();
    out.resize(nv12_len(width, height), 0);
    let (y_plane, uv_plane) = out.split_at_mut(ow_us * oh_us);
    for oy in (0..oh_us).step_by(2) {
        for ox in (0..ow_us).step_by(2) {
            let (mut sr, mut sg, mut sb) = (0i32, 0i32, 0i32);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (r, g, b) = pixel(ox + dx, oy + dy);
                y_plane[(oy + dy) * ow_us + ox + dx] = luma(r, g, b);
                sr += r;
                sg += g;
                sb += b;
            }
            let (r, g, b) = (sr / 4, sg / 4, sb / 4);
            let uv = (oy / 2) * ow_us + ox;
            uv_plane[uv] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128) as u8;
            uv_plane[uv + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128) as u8;
        }
    }
}

/// Converts NV12 to RGBA (alpha 255).
///
/// The source may be larger than the visible image (decoders pad to
/// multiples of 16): `stride` is the length of a source row and `uv_offset`
/// the position of the UV plane. `out` receives `width * height * 4` bytes.
pub fn nv12_to_rgba(
    nv12: &[u8],
    stride: usize,
    uv_offset: usize,
    width: u32,
    height: u32,
    out: &mut Vec<u8>,
) {
    let (w, h) = (width as usize, height as usize);
    assert!(stride >= w, "stride is smaller than the width");
    assert!(
        nv12.len() >= uv_offset + (h.div_ceil(2) - 1) * stride + w,
        "NV12 buffer is too small"
    );
    if std::is_x86_feature_detected!("avx2") {
        // SAFETY: runtime detection guards AVX2 and both planes were checked.
        unsafe { crate::simd::nv12_to_rgba(nv12, stride, uv_offset, width, height, out) };
        return;
    }
    out.clear();
    out.resize(w * h * 4, 255);
    let clip = |v: i32| v.clamp(0, 255) as u8;
    for y in 0..h {
        let y_row = &nv12[y * stride..y * stride + w];
        let uv_row = &nv12[uv_offset + (y / 2) * stride..];
        let out_row = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let c = 298 * (y_row[x] as i32 - 16);
            let d = uv_row[x & !1] as i32 - 128;
            let e = uv_row[(x & !1) + 1] as i32 - 128;
            let o = x * 4;
            out_row[o] = clip((c + 409 * e + 128) >> 8);
            out_row[o + 1] = clip((c - 100 * d - 208 * e + 128) >> 8);
            out_row[o + 2] = clip((c + 516 * d + 128) >> 8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectorized_resize_matches_scalar_for_native_bilinear_box_and_short_tails() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        for (width, height, max_width) in [
            (34, 22, 0),
            (35, 23, 0),
            (34, 22, 18),
            (36, 24, 12),
            (34, 22, 16),
            (66, 42, 22),
            (66, 42, 2),
        ] {
            let source: Vec<_> = (0..width * height * 4)
                .map(|i| ((i * 13 + i / 7) % 256) as u8)
                .collect();
            let (mut vector, mut scalar) = (Vec::new(), Vec::new());
            let size =
                bgra_to_nv12_limited_impl(&source, width, height, max_width, &mut vector, true);
            assert_eq!(
                size,
                bgra_to_nv12_limited_impl(&source, width, height, max_width, &mut scalar, false)
            );
            assert_eq!(vector, scalar, "{width}x{height}, limit {max_width}");
            let mut rgba = Vec::new();
            nv12_to_rgba(
                &vector,
                size.0 as usize,
                (size.0 * size.1) as usize,
                size.0,
                size.1,
                &mut rgba,
            );
            for y in 0..size.1 as usize {
                for x in 0..size.0 as usize {
                    let w = size.0 as usize;
                    let c = 298 * (i32::from(vector[y * w + x]) - 16);
                    let uv = (size.0 * size.1) as usize + y / 2 * w + (x & !1);
                    let d = i32::from(vector[uv]) - 128;
                    let e = i32::from(vector[uv + 1]) - 128;
                    assert_eq!(
                        &rgba[(y * w + x) * 4..(y * w + x) * 4 + 4],
                        &[
                            ((c + 409 * e + 128) >> 8).clamp(0, 255) as u8,
                            ((c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8,
                            ((c + 516 * d + 128) >> 8).clamp(0, 255) as u8,
                            255
                        ]
                    );
                }
            }
        }
    }

    fn solid(width: u32, height: u32, bgra: [u8; 4]) -> Vec<u8> {
        bgra.iter()
            .copied()
            .cycle()
            .take((width * height * 4) as usize)
            .collect()
    }

    #[test]
    fn sizes() {
        assert_eq!(nv12_len(4, 2), 12);
        assert_eq!(shrunk_size(3840, 2160, 2), (1920, 1080));
        assert_eq!(shrunk_size(1366, 768, 1), (1366, 768));
        assert_eq!(shrunk_size(1367, 769, 1), (1366, 768));
        assert_eq!(shrink_factor(3840, 1920), 2);
        assert_eq!(shrink_factor(1920, 1920), 1);
        assert_eq!(shrink_factor(2560, 1920), 2);
        assert_eq!(shrink_factor(5120, 1920), 3);
    }

    #[test]
    fn requested_widths_preserve_detail_instead_of_rounding_the_scale_to_an_integer() {
        assert_eq!(limited_size(1920, 1080, 1280), (1280, 720));
        assert_eq!(limited_size(2560, 1440, 1920), (1920, 1080));
        assert_eq!(limited_size(3440, 1440, 1920), (1920, 802));
        assert_eq!(limited_size(1920, 1080, 2560), (1920, 1080));
        assert_eq!(limited_size(1921, 1080, 0), (1920, 1080));
        assert_eq!(limited_size(1367, 769, 1920), (1366, 768));
        assert_eq!(limited_size(1920, 1080, 1279), (1278, 718));
        assert_eq!(limited_size(1920, 1080, 1), (2, 2));
    }

    #[test]
    fn non_integer_resizing_preserves_colours_and_the_full_image_extent() {
        let mut source = solid(192, 108, [0, 0, 255, 255]);
        let mut nv12 = Vec::new();
        let mut rgba = Vec::new();
        assert_eq!(
            bgra_to_nv12_limited(&source, 192, 108, 128, &mut nv12),
            (128, 72)
        );
        assert_eq!(nv12.len(), 128 * 72 * 3 / 2);
        nv12_to_rgba(&nv12, 128, 128 * 72, 128, 72, &mut rgba);
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[0] >= 250 && px[1] <= 3 && px[2] <= 3)
        );

        // The last source columns remain in the right edge of a resized
        // picture: this is scaling the whole desktop, not cropping it.
        for row in source.as_chunks_mut::<{ 192 * 4 }>().0 {
            for pixel in row[188 * 4..].as_chunks_mut::<4>().0 {
                pixel.copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        bgra_to_nv12_limited(&source, 192, 108, 128, &mut nv12);
        for row in nv12[..128 * 72].as_chunks::<128>().0 {
            assert_eq!(
                row[127], 235,
                "right edge of the desktop must remain visible"
            );
        }
    }

    #[test]
    fn primary_colours_survive_a_round_trip() {
        for (name, bgra) in [
            ("white", [255, 255, 255, 255]),
            ("black", [0, 0, 0, 255]),
            ("red", [0, 0, 255, 255]),
            ("green", [0, 255, 0, 255]),
            ("blue", [255, 0, 0, 255]),
            ("grey", [128, 128, 128, 255]),
        ] {
            let src = solid(8, 4, bgra);
            let (mut nv12, mut rgba) = (Vec::new(), Vec::new());
            assert_eq!(bgra_to_nv12(&src, 8, 4, 1, &mut nv12), (8, 4));
            nv12_to_rgba(&nv12, 8, 32, 8, 4, &mut rgba);
            for px in rgba.as_chunks::<4>().0 {
                let expected = [bgra[2], bgra[1], bgra[0]];
                for c in 0..3 {
                    assert!(
                        (px[c] as i32 - expected[c] as i32).abs() <= 3,
                        "{name}: got {px:?}, expected {expected:?}"
                    );
                }
                assert_eq!(px[3], 255);
            }
        }
    }

    #[test]
    fn shrinking_averages_blocks() {
        // 4x4 image of 2x2 blocks: white, black / black, white -> 2x2.
        let mut src = Vec::new();
        for y in 0..4 {
            for x in 0..4 {
                let white = (x / 2 + y / 2) % 2 == 0;
                src.extend_from_slice(if white {
                    &[255, 255, 255, 255]
                } else {
                    &[0, 0, 0, 255]
                });
            }
        }
        let mut nv12 = Vec::new();
        assert_eq!(bgra_to_nv12(&src, 4, 4, 2, &mut nv12), (2, 2));
        assert_eq!(
            &nv12[..4],
            &[235, 16, 16, 235],
            "luma of white, black, black, white"
        );
    }

    #[test]
    fn padded_sources_are_cropped() {
        // 4x2 visible image inside a 16x16 coded picture.
        let (stride, coded_h) = (16usize, 16usize);
        let mut nv12 = vec![0u8; stride * coded_h * 3 / 2];
        for y in 0..2 {
            for x in 0..4 {
                nv12[y * stride + x] = 235;
            }
        }
        for i in 0..stride * coded_h / 2 {
            nv12[stride * coded_h + i] = 128;
        }
        let mut rgba = Vec::new();
        nv12_to_rgba(&nv12, stride, stride * coded_h, 4, 2, &mut rgba);
        assert_eq!(rgba.len(), 4 * 2 * 4);
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[0] >= 250 && px[1] >= 250 && px[2] >= 250)
        );
    }
}
