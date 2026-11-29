//! AVX2 colour conversion; byte-for-byte equivalent to the scalar matrices.

use std::arch::x86_64::*;

type Rgb = (__m256i, __m256i, __m256i);

/// Caller checks AVX2 support and all source/destination geometry.
#[target_feature(enable = "avx2")]
pub(super) unsafe fn bgra_to_nv12(
    source: &[u8],
    width: u32,
    height: u32,
    ow: u32,
    oh: u32,
    factor: Option<u32>,
    out: &mut Vec<u8>,
) {
    // SAFETY: AVX2 was checked by the caller. Gather indices are clamped
    // within the source; each vector load/store uses a full local array.
    unsafe {
        let axis = |source: u32, target: u32| {
            (0..target)
                .map(|position| {
                    let coordinate = ((u64::from(position) * 2 + 1) * u64::from(source) * 128
                        / u64::from(target))
                    .saturating_sub(128);
                    let first = ((coordinate >> 8) as u32).min(source - 1);
                    (
                        first as i32,
                        (first + 1).min(source - 1) as i32,
                        (coordinate & 255) as i32,
                    )
                })
                .collect::<Vec<_>>()
        };
        let horizontal = axis(width, ow);
        let vertical = axis(height, oh);
        out.resize((ow * oh * 3 / 2) as usize, 0);
        let (yp, uvp) = out.split_at_mut((ow * oh) as usize);
        let set = _mm256_set1_epi32;
        let zero = _mm256_setzero_si256();
        let channels = |pixels: __m256i| -> Rgb {
            (
                _mm256_and_si256(_mm256_srli_epi32::<16>(pixels), set(255)),
                _mm256_and_si256(_mm256_srli_epi32::<8>(pixels), set(255)),
                _mm256_and_si256(pixels, set(255)),
            )
        };
        let gather = |indices: &[i32; 8]| {
            channels(_mm256_i32gather_epi32::<4>(
                source.as_ptr().cast(),
                _mm256_loadu_si256(indices.as_ptr().cast()),
            ))
        };
        let pack8 = |values: __m256i| {
            let words = _mm_packus_epi32(
                _mm256_castsi256_si128(values),
                _mm256_extracti128_si256::<1>(values),
            );
            let bytes = _mm_packus_epi16(words, _mm_setzero_si128());
            let mut result = [0u8; 8];
            _mm_storel_epi64(result.as_mut_ptr().cast(), bytes);
            result
        };
        let luma = |(r, g, b): Rgb| {
            pack8(_mm256_add_epi32(
                _mm256_srai_epi32::<8>(_mm256_add_epi32(
                    _mm256_add_epi32(
                        _mm256_mullo_epi32(r, set(66)),
                        _mm256_mullo_epi32(g, set(129)),
                    ),
                    _mm256_add_epi32(_mm256_mullo_epi32(b, set(25)), set(128)),
                )),
                set(16),
            ))
        };
        for y in (0..oh as usize).step_by(2) {
            for x in (0..ow as usize).step_by(8) {
                let length = (ow as usize - x).min(8);
                let sample = |row: usize| -> Rgb {
                    if factor == Some(1) && length == 8 {
                        // Original-size frames are contiguous BGRA. Gathering
                        // eight separate indexed pixels here costs much more
                        // than one unaligned vector load on a 4K desktop.
                        return channels(_mm256_loadu_si256(
                            source.as_ptr().add((row * width as usize + x) * 4).cast(),
                        ));
                    }
                    if let Some(factor) = factor {
                        let (mut r, mut g, mut b) = (zero, zero, zero);
                        for dy in 0..factor {
                            for dx in 0..factor {
                                let indices = std::array::from_fn(|lane| {
                                    (((row as u32 * factor + dy) * width)
                                        + ((x + lane).min(ow as usize - 1) as u32 * factor + dx))
                                        as i32
                                });
                                let (rr, gg, bb) = gather(&indices);
                                r = _mm256_add_epi32(r, rr);
                                g = _mm256_add_epi32(g, gg);
                                b = _mm256_add_epi32(b, bb);
                            }
                        }
                        if factor == 1 {
                            return (r, g, b);
                        }
                        // Exact box average, including non-power-of-two ratios.
                        let area = (factor * factor) as f32;
                        let average = |v| {
                            _mm256_cvttps_epi32(_mm256_div_ps(
                                _mm256_cvtepi32_ps(v),
                                _mm256_set1_ps(area),
                            ))
                        };
                        return (average(r), average(g), average(b));
                    }
                    let (top, bottom, fy) = vertical[row];
                    let left: [i32; 8] =
                        std::array::from_fn(|lane| horizontal[(x + lane).min(ow as usize - 1)].0);
                    let right: [i32; 8] =
                        std::array::from_fn(|lane| horizontal[(x + lane).min(ow as usize - 1)].1);
                    let fx: [i32; 8] =
                        std::array::from_fn(|lane| horizontal[(x + lane).min(ow as usize - 1)].2);
                    let indices =
                        |columns: [i32; 8], row: i32| columns.map(|col| row * width as i32 + col);
                    let a = gather(&indices(left, top));
                    let b = gather(&indices(right, top));
                    let c = gather(&indices(left, bottom));
                    let d = gather(&indices(right, bottom));
                    let fx = _mm256_loadu_si256(fx.as_ptr().cast());
                    let ix = _mm256_sub_epi32(set(256), fx);
                    let blend = |a, b, c, d| {
                        let upper =
                            _mm256_add_epi32(_mm256_mullo_epi32(a, ix), _mm256_mullo_epi32(b, fx));
                        let lower =
                            _mm256_add_epi32(_mm256_mullo_epi32(c, ix), _mm256_mullo_epi32(d, fx));
                        _mm256_srli_epi32::<16>(_mm256_add_epi32(
                            _mm256_add_epi32(
                                _mm256_mullo_epi32(upper, set(256 - fy)),
                                _mm256_mullo_epi32(lower, set(fy)),
                            ),
                            set(32768),
                        ))
                    };
                    (
                        blend(a.0, b.0, c.0, d.0),
                        blend(a.1, b.1, c.1, d.1),
                        blend(a.2, b.2, c.2, d.2),
                    )
                };
                let top = sample(y);
                let bottom = sample(y + 1);
                yp[y * ow as usize + x..y * ow as usize + x + length]
                    .copy_from_slice(&luma(top)[..length]);
                yp[(y + 1) * ow as usize + x..(y + 1) * ow as usize + x + length]
                    .copy_from_slice(&luma(bottom)[..length]);
                let average = |a, b| {
                    let sum = _mm256_add_epi32(a, b);
                    let pairs = _mm256_hadd_epi32(sum, sum);
                    _mm256_srli_epi32::<2>(_mm256_permutevar8x32_epi32(
                        pairs,
                        _mm256_setr_epi32(0, 1, 4, 5, 0, 1, 4, 5),
                    ))
                };
                let r = average(top.0, bottom.0);
                let g = average(top.1, bottom.1);
                let b = average(top.2, bottom.2);
                let uv = |rc, gc, bc| {
                    pack8(_mm256_add_epi32(
                        _mm256_srai_epi32::<8>(_mm256_add_epi32(
                            _mm256_add_epi32(
                                _mm256_mullo_epi32(r, set(rc)),
                                _mm256_mullo_epi32(g, set(gc)),
                            ),
                            _mm256_add_epi32(_mm256_mullo_epi32(b, set(bc)), set(128)),
                        )),
                        set(128),
                    ))
                };
                let u = uv(-38, -74, 112);
                let v = uv(112, -94, -18);
                for pair in 0..length / 2 {
                    let offset = y / 2 * ow as usize + x + pair * 2;
                    uvp[offset] = u[pair];
                    uvp[offset + 1] = v[pair];
                }
            }
        }
    }
}

#[target_feature(enable = "avx2")]
pub(super) unsafe fn nv12_to_rgba(
    nv12: &[u8],
    stride: usize,
    uv_offset: usize,
    width: u32,
    height: u32,
    out: &mut Vec<u8>,
) {
    // SAFETY: caller validates planes. Each loop handles eight in-range
    // pixels, with the short tail converted by scalar integer arithmetic.
    unsafe {
        let (w, h) = (width as usize, height as usize);
        out.resize(w * h * 4, 255);
        let set = _mm256_set1_epi32;
        let pack = |v: __m256i| {
            _mm_packus_epi16(
                _mm_packs_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v)),
                _mm_setzero_si128(),
            )
        };
        for y in 0..h {
            let yr = &nv12[y * stride..y * stride + w];
            let uv = &nv12[uv_offset + y / 2 * stride..];
            let target = &mut out[y * w * 4..(y + 1) * w * 4];
            let mut x = 0;
            while x + 8 <= w {
                let luma = _mm256_cvtepu8_epi32(_mm_loadl_epi64(yr.as_ptr().add(x).cast()));
                let u: [i32; 8] = std::array::from_fn(|i| i32::from(uv[(x + i) & !1]) - 128);
                let v: [i32; 8] = std::array::from_fn(|i| i32::from(uv[((x + i) & !1) + 1]) - 128);
                let c = _mm256_mullo_epi32(_mm256_sub_epi32(luma, set(16)), set(298));
                let d = _mm256_loadu_si256(u.as_ptr().cast());
                let e = _mm256_loadu_si256(v.as_ptr().cast());
                let r = pack(_mm256_srai_epi32::<8>(_mm256_add_epi32(
                    _mm256_add_epi32(c, _mm256_mullo_epi32(e, set(409))),
                    set(128),
                )));
                let g = pack(_mm256_srai_epi32::<8>(_mm256_add_epi32(
                    _mm256_sub_epi32(
                        _mm256_sub_epi32(c, _mm256_mullo_epi32(d, set(100))),
                        _mm256_mullo_epi32(e, set(208)),
                    ),
                    set(128),
                )));
                let b = pack(_mm256_srai_epi32::<8>(_mm256_add_epi32(
                    _mm256_add_epi32(c, _mm256_mullo_epi32(d, set(516))),
                    set(128),
                )));
                let rg = _mm_unpacklo_epi8(r, g);
                let ba = _mm_unpacklo_epi8(b, _mm_set1_epi8(-1));
                _mm_storeu_si128(
                    target.as_mut_ptr().add(x * 4).cast(),
                    _mm_unpacklo_epi16(rg, ba),
                );
                _mm_storeu_si128(
                    target.as_mut_ptr().add(x * 4 + 16).cast(),
                    _mm_unpackhi_epi16(rg, ba),
                );
                x += 8;
            }
            for x in x..w {
                let c = 298 * (i32::from(yr[x]) - 16);
                let d = i32::from(uv[x & !1]) - 128;
                let e = i32::from(uv[(x & !1) + 1]) - 128;
                let o = x * 4;
                target[o] = ((c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
                target[o + 1] = ((c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
                target[o + 2] = ((c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
                target[o + 3] = 255;
            }
        }
    }
}
