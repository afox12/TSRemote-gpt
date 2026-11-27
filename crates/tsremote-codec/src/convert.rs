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
    let (w, ow_us, oh_us) = (width as usize, ow as usize, oh as usize);
    assert!(
        bgra.len() >= w * height as usize * 4,
        "BGRA buffer is too small"
    );
    out.clear();
    out.resize(nv12_len(ow, oh), 0);
    let (y_plane, uv_plane) = out.split_at_mut(ow_us * oh_us);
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
    (ow, oh)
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
