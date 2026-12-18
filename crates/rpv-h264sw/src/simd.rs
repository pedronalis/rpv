//! AVX2 kernels of the hot sample loops, chosen at run time: a processor
//! without AVX2, another architecture or `RPV_H264_SIMD=0` (for A/B
//! measurement) takes the portable code, with identical output.
//!
//! This is the only module of the crate with `unsafe` code: calling a
//! function that enables a target feature, and unaligned vector loads and
//! stores on slices checked to hold them.
#![allow(unsafe_code)]

use crate::mc::RefPic;

/// Whether the AVX2 kernels run: the processor has AVX2 and
/// `RPV_H264_SIMD` is not `0`. Read once.
pub fn avx2() -> bool {
    static AVX2: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVX2.get_or_init(|| {
        let enabled = std::env::var_os("RPV_H264_SIMD").is_none_or(|v| v != "0");
        #[cfg(target_arch = "x86_64")]
        return enabled && std::arch::is_x86_feature_detected!("avx2");
        #[cfg(not(target_arch = "x86_64"))]
        return false;
    })
}

/// Hints the processor to load the cache lines of the first and last sample of `s` (a row of a
/// motion compensation window spans at most two lines). Nothing is read.
#[inline(always)]
pub fn prefetch<T>(s: &[T]) {
    #[cfg(target_arch = "x86_64")]
    if let (Some(first), Some(last)) = (s.first(), s.last()) {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        // SAFETY: SSE is part of x86_64; prefetch never faults and both addresses are samples
        // of `s`.
        unsafe {
            _mm_prefetch::<_MM_HINT_T0>((first as *const T).cast());
            _mm_prefetch::<_MM_HINT_T0>((last as *const T).cast());
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = s;
}

/// `crate::mc::luma_block_impl`, with the 16, 8, and 4 sample wide partitions
/// through the AVX2 kernel of `luma`.
#[allow(clippy::too_many_arguments)]
pub fn luma_block(
    pic: &RefPic,
    plane: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    w: usize,
    h: usize,
    out: &mut [u16],
) {
    #[cfg(target_arch = "x86_64")]
    if avx2()
        && h <= 16
        && (((w == 16 || w == 8) && h.is_multiple_of(2)) || (w == 4 && h.is_multiple_of(4)))
    {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        return unsafe { luma::block(pic, plane, x, y, mv, w, h, out) };
    }
    crate::mc::luma_block_impl(pic, plane, x, y, mv, w, h, out)
}

/// `crate::mc::chroma_block_impl`, with the 8, 4, and 2 sample wide partitions through the AVX2
/// kernel of `chroma`.
#[allow(clippy::too_many_arguments)]
pub fn chroma_block(
    pic: &RefPic,
    comp: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    w: usize,
    h: usize,
    out: &mut [u16],
) {
    #[cfg(target_arch = "x86_64")]
    if avx2() && h <= 16 && matches!(w, 8 | 4 | 2) && h >= 2 && h.is_multiple_of(2) {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        return unsafe { chroma::block(pic, comp, x, y, mv, w, h, out) };
    }
    crate::mc::chroma_block_impl(pic, comp, x, y, mv, w, h, out)
}

/// The chroma interpolation (equation 8-270) in 16-bit lanes: two output rows of an 8 wide
/// partition or four of a 4 wide one per 256-bit vector, plus 128-bit handling for `4x2` and `w == 2`.
#[cfg(target_arch = "x86_64")]
mod chroma {
    use crate::mc::{RefPic, TILE, TILE_W};
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld8_u16(s: &[u16]) -> __m128i {
        let s = &s[..8];
        // SAFETY: `s` holds the 8 samples (16 bytes) read.
        unsafe { _mm_loadu_si128(s.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld4_u16(s: &[u16]) -> __m128i {
        let s = &s[..4];
        // SAFETY: `s` holds the 4 samples (8 bytes) read.
        unsafe { _mm_loadl_epi64(s.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld2_u16(s: &[u16]) -> __m128i {
        let v = (i32::from(s[1]) << 16) | i32::from(s[0]);
        _mm_cvtsi32_si128(v)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld8_u8(s: &[u8]) -> __m128i {
        let s = &s[..8];
        // SAFETY: `s` holds the 8 bytes read and widened to 8 u16 lanes.
        _mm_cvtepu8_epi16(unsafe { _mm_loadl_epi64(s.as_ptr().cast()) })
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld4_u8(s: &[u8]) -> __m128i {
        let v = i32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        _mm_cvtepu8_epi16(_mm_cvtsi32_si128(v))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld2_u8(s: &[u8]) -> __m128i {
        let v = i32::from(s[0]) | (i32::from(s[1]) << 8);
        _mm_cvtepu8_epi16(_mm_cvtsi32_si128(v))
    }

    macro_rules! at256 {
        ($w:expr, $rows:expr, $v:expr, $r:expr, $k:expr, $ld8:ident, $ld4:ident) => {
            if $w == 8 {
                _mm256_set_m128i(
                    $ld8(&$rows[2 * $v + 1 + $r][$k..]),
                    $ld8(&$rows[2 * $v + $r][$k..]),
                )
            } else {
                let row = |i: usize| $ld4(&$rows[4 * $v + i + $r][$k..]);
                _mm256_set_m128i(
                    _mm_unpacklo_epi64(row(2), row(3)),
                    _mm_unpacklo_epi64(row(0), row(1)),
                )
            }
        };
    }

    macro_rules! filter256_impl {
        ($W:expr, $rows:expr, $h:expr, $weights:expr, $out:expr, $ld8:ident, $ld4:ident) => {{
            let [wa, wb, wc, wd] = $weights.map(|w| _mm256_set1_epi16(w as i16));
            let round = _mm256_set1_epi16(32);
            for (v, d) in $out[..$W * $h]
                .as_chunks_mut::<16>()
                .0
                .iter_mut()
                .enumerate()
            {
                let s = _mm256_add_epi16(
                    _mm256_add_epi16(
                        _mm256_mullo_epi16(at256!($W, $rows, v, 0, 0, $ld8, $ld4), wa),
                        _mm256_mullo_epi16(at256!($W, $rows, v, 0, 1, $ld8, $ld4), wb),
                    ),
                    _mm256_add_epi16(
                        _mm256_mullo_epi16(at256!($W, $rows, v, 1, 0, $ld8, $ld4), wc),
                        _mm256_mullo_epi16(at256!($W, $rows, v, 1, 1, $ld8, $ld4), wd),
                    ),
                );
                // SAFETY: `d` holds the 16 samples (32 bytes) written.
                unsafe {
                    _mm256_storeu_si256(
                        d.as_mut_ptr().cast(),
                        _mm256_srli_epi16::<6>(_mm256_add_epi16(s, round)),
                    )
                };
            }
        }};
    }

    macro_rules! filter_small_impl {
        ($w:expr, $rows:expr, $h:expr, $weights:expr, $out:expr, $ld4:ident, $ld2:ident) => {{
            let [wa, wb, wc, wd] = $weights.map(|w| _mm_set1_epi16(w as i16));
            let round = _mm_set1_epi16(32);
            if $w == 4 {
                // `h == 2`: 8 output samples fit in a single 128-bit vector.
                let row = |r: usize, k: usize| {
                    _mm_unpacklo_epi64($ld4(&$rows[r][k..]), $ld4(&$rows[r + 1][k..]))
                };
                let s = _mm_add_epi16(
                    _mm_add_epi16(
                        _mm_mullo_epi16(row(0, 0), wa),
                        _mm_mullo_epi16(row(0, 1), wb),
                    ),
                    _mm_add_epi16(
                        _mm_mullo_epi16(row(1, 0), wc),
                        _mm_mullo_epi16(row(1, 1), wd),
                    ),
                );
                let out = &mut $out[..8];
                // SAFETY: `out` holds 8 u16 samples (16 bytes).
                unsafe {
                    _mm_storeu_si128(
                        out.as_mut_ptr().cast(),
                        _mm_srli_epi16::<6>(_mm_add_epi16(s, round)),
                    );
                }
            } else {
                // `w == 2`, `h` even: 2 rows (4 samples) or 4 rows (8 samples) per pass.
                let mut y = 0usize;
                while y + 4 <= $h {
                    let g4 = |r: usize, k: usize| {
                        let lo = _mm_unpacklo_epi32($ld2(&$rows[r][k..]), $ld2(&$rows[r + 1][k..]));
                        let hi =
                            _mm_unpacklo_epi32($ld2(&$rows[r + 2][k..]), $ld2(&$rows[r + 3][k..]));
                        _mm_unpacklo_epi64(lo, hi)
                    };
                    let s = _mm_add_epi16(
                        _mm_add_epi16(_mm_mullo_epi16(g4(y, 0), wa), _mm_mullo_epi16(g4(y, 1), wb)),
                        _mm_add_epi16(
                            _mm_mullo_epi16(g4(y + 1, 0), wc),
                            _mm_mullo_epi16(g4(y + 1, 1), wd),
                        ),
                    );
                    let dst = &mut $out[y * 2..][..8];
                    // SAFETY: `dst` holds 8 u16 samples (16 bytes).
                    unsafe {
                        _mm_storeu_si128(
                            dst.as_mut_ptr().cast(),
                            _mm_srli_epi16::<6>(_mm_add_epi16(s, round)),
                        );
                    }
                    y += 4;
                }
                if y < $h {
                    let g2 = |r: usize, k: usize| {
                        _mm_unpacklo_epi32($ld2(&$rows[r][k..]), $ld2(&$rows[r + 1][k..]))
                    };
                    let s = _mm_add_epi16(
                        _mm_add_epi16(_mm_mullo_epi16(g2(y, 0), wa), _mm_mullo_epi16(g2(y, 1), wb)),
                        _mm_add_epi16(
                            _mm_mullo_epi16(g2(y + 1, 0), wc),
                            _mm_mullo_epi16(g2(y + 1, 1), wd),
                        ),
                    );
                    let dst = &mut $out[y * 2..][..4];
                    // SAFETY: `dst` holds 4 u16 samples (8 bytes).
                    unsafe {
                        _mm_storel_epi64(
                            dst.as_mut_ptr().cast(),
                            _mm_srli_epi16::<6>(_mm_add_epi16(s, round)),
                        );
                    }
                }
            }
        }};
    }

    #[target_feature(enable = "avx2")]
    fn dispatch_u16(w: usize, rows: &[&[u16]; TILE], h: usize, weights: [i32; 4], out: &mut [u16]) {
        match (w, h) {
            (8, _) => filter256_impl!(8, rows, h, weights, out, ld8_u16, ld4_u16),
            (4, h) if h.is_multiple_of(4) => {
                filter256_impl!(4, rows, h, weights, out, ld8_u16, ld4_u16)
            }
            (4 | 2, _) => filter_small_impl!(w, rows, h, weights, out, ld4_u16, ld2_u16),
            _ => unreachable!(),
        }
    }

    #[target_feature(enable = "avx2")]
    fn dispatch_u8(w: usize, rows: &[&[u8]; TILE], h: usize, weights: [i32; 4], out: &mut [u16]) {
        match (w, h) {
            (8, _) => filter256_impl!(8, rows, h, weights, out, ld8_u8, ld4_u8),
            (4, h) if h.is_multiple_of(4) => {
                filter256_impl!(4, rows, h, weights, out, ld8_u8, ld4_u8)
            }
            (4 | 2, _) => filter_small_impl!(w, rows, h, weights, out, ld4_u8, ld2_u8),
            _ => unreachable!(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[target_feature(enable = "avx2")]
    pub(super) fn block(
        pic: &RefPic,
        comp: usize,
        x: i32,
        y: i32,
        mv: [i32; 2],
        w: usize,
        h: usize,
        out: &mut [u16],
    ) {
        let (cw, ch) = (pic.chroma_width, pic.chroma_height);
        let (x0, y0, weights) = pic.chroma_source(x, y, mv);
        let p = 1 + comp;
        if x0 >= 0 && x0 as usize + w < cw {
            if pic.is_u8() {
                let mut rows: [&[u8]; TILE] = [&[]; TILE];
                pic.rows_u8(p, ch, (x0 as usize, w + 1), y0, h + 1, &mut rows);
                dispatch_u8(w, &rows, h, weights, out);
                return;
            }
            let mut rows: [&[u16]; TILE] = [&[]; TILE];
            pic.rows_u16(p, ch, (x0 as usize, w + 1), y0, h + 1, &mut rows);
            dispatch_u16(w, &rows, h, weights, out);
        } else {
            let mut tile = [[0u16; TILE_W]; TILE];
            pic.window(p, (cw, ch), x0, y0, w + 1, h + 1, &mut tile);
            let mut rows: [&[u16]; TILE] = [&[]; TILE];
            for (r, s) in rows.iter_mut().zip(&tile) {
                *r = s;
            }
            dispatch_u16(w, &rows, h, weights, out);
        }
    }
}

/// The luma interpolation of Table 8-12 in sixteen 16-bit lanes: one output row of a 16 wide
/// partition, two rows of an 8 wide one, or four rows of a 4 wide one per vector.
#[cfg(target_arch = "x86_64")]
mod luma {
    use crate::mc::{RefPic, TILE, TILE_W};
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld16_u16(s: &[u16]) -> __m256i {
        let s = &s[..16];
        // SAFETY: `s` holds the 16 samples (32 bytes) read.
        unsafe { _mm256_loadu_si256(s.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld8_u16_128(s: &[u16]) -> __m128i {
        let s = &s[..8];
        // SAFETY: `s` holds the 8 samples (16 bytes) read.
        unsafe { _mm_loadu_si128(s.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld4_u16_128(s: &[u16]) -> __m128i {
        let s = &s[..4];
        // SAFETY: `s` holds the 4 samples (8 bytes) read.
        unsafe { _mm_loadl_epi64(s.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld8x2_u16(lo: &[u16], hi: &[u16]) -> __m256i {
        let (lo, hi) = (&lo[..8], &hi[..8]);
        // SAFETY: each slice holds the 8 samples (16 bytes) read from it.
        unsafe { _mm256_loadu2_m128i(hi.as_ptr().cast(), lo.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld4x4_u16(r0: &[u16], r1: &[u16], r2: &[u16], r3: &[u16]) -> __m256i {
        _mm256_set_m128i(
            _mm_unpacklo_epi64(ld4_u16_128(r2), ld4_u16_128(r3)),
            _mm_unpacklo_epi64(ld4_u16_128(r0), ld4_u16_128(r1)),
        )
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld16_u8(s: &[u8]) -> __m256i {
        let s = &s[..16];
        // SAFETY: `s` holds 16 bytes read and widened to 16 u16 lanes.
        _mm256_cvtepu8_epi16(unsafe { _mm_loadu_si128(s.as_ptr().cast()) })
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld8_u8_128(s: &[u8]) -> __m128i {
        let s = &s[..8];
        // SAFETY: `s` holds 8 bytes read and widened to 8 u16 lanes.
        _mm_cvtepu8_epi16(unsafe { _mm_loadl_epi64(s.as_ptr().cast()) })
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld4_u8_128(s: &[u8]) -> __m128i {
        let v = i32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        _mm_cvtepu8_epi16(_mm_cvtsi32_si128(v))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld8x2_u8(lo: &[u8], hi: &[u8]) -> __m256i {
        let (lo, hi) = (&lo[..8], &hi[..8]);
        // SAFETY: each slice holds 8 bytes read and packed for zero-extension to 16 u16 lanes.
        let packed = unsafe {
            _mm_unpacklo_epi64(
                _mm_loadl_epi64(lo.as_ptr().cast()),
                _mm_loadl_epi64(hi.as_ptr().cast()),
            )
        };
        _mm256_cvtepu8_epi16(packed)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld4x4_u8(r0: &[u8], r1: &[u8], r2: &[u8], r3: &[u8]) -> __m256i {
        let b0 = i32::from_le_bytes([r0[0], r0[1], r0[2], r0[3]]);
        let b1 = i32::from_le_bytes([r1[0], r1[1], r1[2], r1[3]]);
        let b2 = i32::from_le_bytes([r2[0], r2[1], r2[2], r2[3]]);
        let b3 = i32::from_le_bytes([r3[0], r3[1], r3[2], r3[3]]);
        _mm256_cvtepu8_epi16(_mm_setr_epi32(b0, b1, b2, b3))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn st16(d: &mut [u16], v: __m256i) {
        let d = &mut d[..16];
        // SAFETY: `d` holds the 16 samples (32 bytes) written.
        unsafe { _mm256_storeu_si256(d.as_mut_ptr().cast(), v) }
    }

    macro_rules! at_src {
        ($w:expr, $rows:expr, $v:expr, $r:expr, $k:expr, $ld16:ident, $ld8x2:ident, $ld4x4:ident) => {
            if $w == 16 {
                $ld16(&$rows[$v + $r][$k..])
            } else if $w == 8 {
                $ld8x2(&$rows[2 * $v + $r][$k..], &$rows[2 * $v + 1 + $r][$k..])
            } else {
                $ld4x4(
                    &$rows[4 * $v + $r][$k..],
                    &$rows[4 * $v + 1 + $r][$k..],
                    &$rows[4 * $v + 2 + $r][$k..],
                    &$rows[4 * $v + 3 + $r][$k..],
                )
            }
        };
    }

    /// `a - 5b + 20c + 20d - 5e + f`, wrapping.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn tap(a: __m256i, b: __m256i, c: __m256i, d: __m256i, e: __m256i, f: __m256i) -> __m256i {
        let cd = _mm256_mullo_epi16(_mm256_add_epi16(c, d), _mm256_set1_epi16(20));
        let be = _mm256_mullo_epi16(_mm256_add_epi16(b, e), _mm256_set1_epi16(5));
        _mm256_sub_epi16(_mm256_add_epi16(_mm256_add_epi16(a, f), cd), be)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn tap128(a: __m128i, b: __m128i, c: __m128i, d: __m128i, e: __m128i, f: __m128i) -> __m128i {
        let cd = _mm_mullo_epi16(_mm_add_epi16(c, d), _mm_set1_epi16(20));
        let be = _mm_mullo_epi16(_mm_add_epi16(b, e), _mm_set1_epi16(5));
        _mm_sub_epi16(_mm_add_epi16(_mm_add_epi16(a, f), cd), be)
    }

    macro_rules! hpass_src {
        ($w:expr, $rows:expr, $v:expr, $r:expr, $ld16:ident, $ld8x2:ident, $ld4x4:ident) => {
            tap(
                at_src!($w, $rows, $v, $r, 0, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, $r, 1, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, $r, 2, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, $r, 3, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, $r, 4, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, $r, 5, $ld16, $ld8x2, $ld4x4),
            )
        };
    }

    macro_rules! vpass_src {
        ($w:expr, $rows:expr, $v:expr, $k:expr, $ld16:ident, $ld8x2:ident, $ld4x4:ident) => {
            tap(
                at_src!($w, $rows, $v, 0, $k, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, 1, $k, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, 2, $k, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, 3, $k, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, 4, $k, $ld16, $ld8x2, $ld4x4),
                at_src!($w, $rows, $v, 5, $k, $ld16, $ld8x2, $ld4x4),
            )
        };
    }

    /// Clip1((raw + 16) >> 5) of a wrapped sum: raw + 10240 is non-negative and below 2^16, and
    /// 10240 = 320 << 5.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn half(raw: __m256i, max: __m256i) -> __m256i {
        let s = _mm256_srli_epi16::<5>(_mm256_add_epi16(raw, _mm256_set1_epi16(10240 + 16)));
        let s = _mm256_sub_epi16(s, _mm256_set1_epi16(320));
        _mm256_min_epi16(_mm256_max_epi16(s, _mm256_setzero_si256()), max)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn avg(a: __m256i, b: __m256i) -> __m256i {
        _mm256_avg_epu16(a, b)
    }

    /// Offset of the stored horizontal sums, which brings [-10230, 42966] into i16.
    const BIAS: i16 = 16384;

    /// Clip1((j1 + 512) >> 10) of the vertical six-tap over biased horizontal sums
    /// (equation 8-247), in 32-bit lanes.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn jpass<const W: usize>(sums: &[&[u16]], v: usize, max: __m256i) -> __m256i {
        let (s0, s1, s2) = (
            at_src!(W, sums, v, 0, 0, ld16_u16, ld8x2_u16, ld4x4_u16),
            at_src!(W, sums, v, 1, 0, ld16_u16, ld8x2_u16, ld4x4_u16),
            at_src!(W, sums, v, 2, 0, ld16_u16, ld8x2_u16, ld4x4_u16),
        );
        let (s3, s4, s5) = (
            at_src!(W, sums, v, 3, 0, ld16_u16, ld8x2_u16, ld4x4_u16),
            at_src!(W, sums, v, 4, 0, ld16_u16, ld8x2_u16, ld4x4_u16),
            at_src!(W, sums, v, 5, 0, ld16_u16, ld8x2_u16, ld4x4_u16),
        );
        let c01 = _mm256_set1_epi32((-5i32 << 16) | 1);
        let c23 = _mm256_set1_epi32((20 << 16) | 20);
        let c45 = _mm256_set1_epi32((1 << 16) | (-5i32 & 0xffff));
        let round = _mm256_set1_epi32(32 * i32::from(BIAS) + 512);
        macro_rules! sum {
            ($unpack:ident) => {{
                let t = _mm256_add_epi32(
                    _mm256_madd_epi16($unpack(s0, s1), c01),
                    _mm256_add_epi32(
                        _mm256_madd_epi16($unpack(s2, s3), c23),
                        _mm256_madd_epi16($unpack(s4, s5), c45),
                    ),
                );
                _mm256_srai_epi32::<10>(_mm256_add_epi32(t, round))
            }};
        }
        let (lo, hi) = (sum!(_mm256_unpacklo_epi16), sum!(_mm256_unpackhi_epi16));
        let j = _mm256_packs_epi32(lo, hi);
        _mm256_min_epi16(_mm256_max_epi16(j, _mm256_setzero_si256()), max)
    }

    macro_rules! luma_filter_kernel {
        ($W:expr, $rows:expr, $h:expr, $fx:expr, $fy:expr, $max:expr, $out:expr,
         $ld16:ident, $ld8x2:ident, $ld4x4:ident, $ld8_128:ident, $ld4_128:ident) => {{
            let n = $W * $h / 16;
            let max = _mm256_set1_epi16($max as i16);
            let (qx, qy) = (2 + usize::from($fx == 3), 2 + usize::from($fy == 3));
            let out = &mut $out[..16 * n];
            let fx2 = $fx == 2;
            if (fx2 || $fy == 2) && $fx != 0 && $fy != 0 {
                // Horizontal sums of only the partition's W columns per row, keeping window width at tw.
                let mut sums = [[0u16; 16]; TILE];
                let bias256 = _mm256_set1_epi16(BIAS);
                let bias128 = _mm_set1_epi16(BIAS);
                for (i, s) in sums.iter_mut().enumerate().take($h + 5) {
                    if $W == 16 {
                        let raw = hpass_src!(16, $rows, i, 0, $ld16, $ld8x2, $ld4x4);
                        st16(s, _mm256_sub_epi16(raw, bias256));
                    } else if $W == 8 {
                        let raw = tap128(
                            $ld8_128(&$rows[i][0..]),
                            $ld8_128(&$rows[i][1..]),
                            $ld8_128(&$rows[i][2..]),
                            $ld8_128(&$rows[i][3..]),
                            $ld8_128(&$rows[i][4..]),
                            $ld8_128(&$rows[i][5..]),
                        );
                        let biased = _mm_sub_epi16(raw, bias128);
                        // SAFETY: `s` holds 16 u16 samples; storing 8 u16 at the front is in-bounds.
                        unsafe { _mm_storeu_si128(s.as_mut_ptr().cast(), biased) };
                    } else {
                        let raw = tap128(
                            $ld4_128(&$rows[i][0..]),
                            $ld4_128(&$rows[i][1..]),
                            $ld4_128(&$rows[i][2..]),
                            $ld4_128(&$rows[i][3..]),
                            $ld4_128(&$rows[i][4..]),
                            $ld4_128(&$rows[i][5..]),
                        );
                        let biased = _mm_sub_epi16(raw, bias128);
                        // SAFETY: `s` holds 16 u16 samples; storing 4 u16 at the front is in-bounds.
                        unsafe { _mm_storel_epi64(s.as_mut_ptr().cast(), biased) };
                    }
                }
                let mut srows: [&[u16]; TILE] = [&[]; TILE];
                for (r, s) in srows.iter_mut().zip(&sums) {
                    *r = s;
                }
                for v in 0..n {
                    let j = jpass::<$W>(&srows, v, max);
                    let d = if fx2 && $fy == 2 {
                        j
                    } else if fx2 {
                        let b = _mm256_add_epi16(
                            at_src!($W, &srows, v, qy, 0, ld16_u16, ld8x2_u16, ld4x4_u16),
                            bias256,
                        );
                        avg(half(b, max), j)
                    } else {
                        avg(
                            half(vpass_src!($W, $rows, v, qx, $ld16, $ld8x2, $ld4x4), max),
                            j,
                        )
                    };
                    st16(&mut out[16 * v..], d);
                }
                return;
            }
            for v in 0..n {
                let d = match ($fx, $fy) {
                    (0, 0) => at_src!($W, $rows, v, 0, 0, $ld16, $ld8x2, $ld4x4),
                    (_, 0) => {
                        let b = half(hpass_src!($W, $rows, v, 0, $ld16, $ld8x2, $ld4x4), max);
                        if fx2 {
                            b
                        } else {
                            avg(b, at_src!($W, $rows, v, 0, qx, $ld16, $ld8x2, $ld4x4))
                        }
                    }
                    (0, _) => {
                        let b = half(vpass_src!($W, $rows, v, 0, $ld16, $ld8x2, $ld4x4), max);
                        if $fy == 2 {
                            b
                        } else {
                            avg(b, at_src!($W, $rows, v, qy, 0, $ld16, $ld8x2, $ld4x4))
                        }
                    }
                    _ => avg(
                        half(hpass_src!($W, $rows, v, qy, $ld16, $ld8x2, $ld4x4), max),
                        half(vpass_src!($W, $rows, v, qx, $ld16, $ld8x2, $ld4x4), max),
                    ),
                };
                st16(&mut out[16 * v..], d);
            }
        }};
    }

    #[target_feature(enable = "avx2")]
    fn filter_u16<const W: usize>(
        rows: &[&[u16]; TILE],
        h: usize,
        fx: i32,
        fy: i32,
        max: i32,
        out: &mut [u16],
    ) {
        luma_filter_kernel!(
            W,
            rows,
            h,
            fx,
            fy,
            max,
            out,
            ld16_u16,
            ld8x2_u16,
            ld4x4_u16,
            ld8_u16_128,
            ld4_u16_128
        );
    }

    #[target_feature(enable = "avx2")]
    fn filter_u8<const W: usize>(
        rows: &[&[u8]; TILE],
        h: usize,
        fx: i32,
        fy: i32,
        max: i32,
        out: &mut [u16],
    ) {
        luma_filter_kernel!(
            W, rows, h, fx, fy, max, out, ld16_u8, ld8x2_u8, ld4x4_u8, ld8_u8_128, ld4_u8_128
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[target_feature(enable = "avx2")]
    pub(super) fn block(
        pic: &RefPic,
        plane: usize,
        x: i32,
        y: i32,
        mv: [i32; 2],
        w: usize,
        h: usize,
        out: &mut [u16],
    ) {
        let (x0, y0) = (x + (mv[0] >> 2), y + (mv[1] >> 2));
        let (fx, fy) = (mv[0] & 3, mv[1] & 3);
        let (left, top) = (if fx == 0 { 0 } else { 2 }, if fy == 0 { 0 } else { 2 });
        let (tw, th) = (
            w + if fx == 0 { 0 } else { 5 },
            h + if fy == 0 { 0 } else { 5 },
        );
        let (xs, ys) = (x0 - left, y0 - top);
        if xs >= 0 && xs as usize + tw <= pic.width {
            if pic.is_u8() {
                let mut rows: [&[u8]; TILE] = [&[]; TILE];
                pic.rows_u8(plane, pic.height, (xs as usize, tw), ys, th, &mut rows);
                match w {
                    16 => filter_u8::<16>(&rows, h, fx, fy, pic.sample_max(), out),
                    8 => filter_u8::<8>(&rows, h, fx, fy, pic.sample_max(), out),
                    _ => filter_u8::<4>(&rows, h, fx, fy, pic.sample_max(), out),
                }
                return;
            }
            let mut rows: [&[u16]; TILE] = [&[]; TILE];
            pic.rows_u16(plane, pic.height, (xs as usize, tw), ys, th, &mut rows);
            match w {
                16 => filter_u16::<16>(&rows, h, fx, fy, pic.sample_max(), out),
                8 => filter_u16::<8>(&rows, h, fx, fy, pic.sample_max(), out),
                _ => filter_u16::<4>(&rows, h, fx, fy, pic.sample_max(), out),
            }
        } else {
            let mut tile = [[0u16; TILE_W]; TILE];
            pic.window(plane, (pic.width, pic.height), xs, ys, tw, th, &mut tile);
            let mut rows: [&[u16]; TILE] = [&[]; TILE];
            for (r, s) in rows.iter_mut().zip(&tile) {
                *r = s;
            }
            match w {
                16 => filter_u16::<16>(&rows, h, fx, fy, pic.sample_max(), out),
                8 => filter_u16::<8>(&rows, h, fx, fy, pic.sample_max(), out),
                _ => filter_u16::<4>(&rows, h, fx, fy, pic.sample_max(), out),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Residual reconstruction and prediction mixing.
// ---------------------------------------------------------------------------

/// The inverse transform of the scaled `W`x`W` coefficients `d` (clause 8.5.12.2), added to
/// the prediction and clipped to `[0, max]` (clause 8.5.14), into the first `W` samples of
/// `W` rows of `dst`, `stride` samples apart. The prediction is `pred` when given, otherwise
/// the samples already in `dst`.
pub fn put_idct<const W: usize>(
    d: &[[i32; W]; W],
    pred: Option<&[[u16; W]; W]>,
    dst: &mut [u16],
    stride: usize,
    max: i32,
) {
    #[cfg(target_arch = "x86_64")]
    if avx2() && (W == 4 || W == 8) {
        let (d, pred) = (d.as_flattened(), pred.map(|p| p.as_flattened()));
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe {
            if W == 4 {
                if max == 255 && d.iter().all(|&c| (-2600..=2600).contains(&c)) {
                    residual::put4_i16(d, pred, dst, stride);
                } else {
                    residual::put4(d, pred, dst, stride, max);
                }
            } else {
                residual::put8(d, pred, dst, stride, max);
            }
        }
        return;
    }
    let r = crate::transform::inverse(d);
    for (y, r) in r.iter().enumerate() {
        let row = &mut dst[y * stride..][..W];
        for (x, (s, &r)) in row.iter_mut().zip(r).enumerate() {
            let p = pred.map_or(*s, |p| p[y][x]);
            *s = (i32::from(p) + r).clamp(0, max) as u16;
        }
    }
}

/// The 4x4 and 8x8 inverse transforms in 32-bit lanes, with the prediction add and clip. Both
/// are exact in i32: scaled coefficients lie in `(-2^17, 2^17)` for 10-bit samples, and each
/// 1-D pass multiplies the magnitude by at most 3.5 (4x4) or 9.125 (8x8), so no term reaches
/// 2^26. Helpers are macros so that everything inlines into the two kernels.
#[cfg(target_arch = "x86_64")]
mod residual {
    use std::arch::x86_64::*;

    /// Transposes four rows of four i32 in place.
    macro_rules! transpose4 {
        ($a:ident, $b:ident, $c:ident, $d:ident) => {{
            let t0 = _mm_unpacklo_epi32($a, $b);
            let t1 = _mm_unpacklo_epi32($c, $d);
            let t2 = _mm_unpackhi_epi32($a, $b);
            let t3 = _mm_unpackhi_epi32($c, $d);
            $a = _mm_unpacklo_epi64(t0, t1);
            $b = _mm_unpackhi_epi64(t0, t1);
            $c = _mm_unpacklo_epi64(t2, t3);
            $d = _mm_unpackhi_epi64(t2, t3);
        }};
    }

    /// The 4-point butterfly of `transform::idct_4x4` in place.
    macro_rules! butterfly4 {
        ($a:ident, $b:ident, $c:ident, $d:ident) => {{
            let e0 = _mm_add_epi32($a, $c);
            let e1 = _mm_sub_epi32($a, $c);
            let e2 = _mm_sub_epi32(_mm_srai_epi32::<1>($b), $d);
            let e3 = _mm_add_epi32($b, _mm_srai_epi32::<1>($d));
            $a = _mm_add_epi32(e0, e3);
            $b = _mm_add_epi32(e1, e2);
            $c = _mm_sub_epi32(e1, e2);
            $d = _mm_sub_epi32(e0, e3);
        }};
    }

    /// Adds residual row `r` (four i32) to prediction row `y`, clips and stores it.
    macro_rules! put_row4 {
        ($pred:expr, $dst:expr, $stride:expr, $y:expr, $r:expr, $zero:expr, $max:expr) => {{
            let r = _mm_srai_epi32::<6>(_mm_add_epi32($r, _mm_set1_epi32(32)));
            let at = $y * $stride;
            let p = match $pred {
                Some(p) => &p[4 * $y..][..4],
                None => &$dst[at..][..4],
            };
            // SAFETY: `p` holds the 4 samples (8 bytes) read.
            let p = _mm_cvtepu16_epi32(unsafe { _mm_loadl_epi64(p.as_ptr().cast()) });
            let s = _mm_min_epi32(_mm_max_epi32(_mm_add_epi32(p, r), $zero), $max);
            let out = &mut $dst[at..][..4];
            // SAFETY: `out` holds the 4 samples (8 bytes) written.
            unsafe { _mm_storel_epi64(out.as_mut_ptr().cast(), _mm_packus_epi32(s, s)) };
        }};
    }

    /// Transposes four rows of four i16 (in low 64 bits) in place.
    macro_rules! transpose4_i16 {
        ($a:ident, $b:ident, $c:ident, $d:ident) => {{
            let t0 = _mm_unpacklo_epi16($a, $b);
            let t1 = _mm_unpacklo_epi16($c, $d);
            let u0 = _mm_unpacklo_epi32(t0, t1);
            let u1 = _mm_unpackhi_epi32(t0, t1);
            $a = u0;
            $b = _mm_srli_si128::<8>(u0);
            $c = u1;
            $d = _mm_srli_si128::<8>(u1);
        }};
    }

    /// The 4-point butterfly of `transform::idct_4x4` in i16 lanes in place.
    macro_rules! butterfly4_i16 {
        ($a:ident, $b:ident, $c:ident, $d:ident) => {{
            let e0 = _mm_add_epi16($a, $c);
            let e1 = _mm_sub_epi16($a, $c);
            let e2 = _mm_sub_epi16(_mm_srai_epi16::<1>($b), $d);
            let e3 = _mm_add_epi16($b, _mm_srai_epi16::<1>($d));
            $a = _mm_add_epi16(e0, e3);
            $b = _mm_add_epi16(e1, e2);
            $c = _mm_sub_epi16(e1, e2);
            $d = _mm_sub_epi16(e0, e3);
        }};
    }

    /// Adds 16-bit residual row `r` (four i16 in low 64 bits) to 8-bit prediction row `y`, clips to `[0, 255]` and stores it.
    macro_rules! put_row4_i16 {
        ($pred:expr, $dst:expr, $stride:expr, $y:expr, $r:expr, $round:expr, $zero:expr, $max:expr) => {{
            let r = _mm_srai_epi16::<6>(_mm_add_epi16($r, $round));
            let at = $y * $stride;
            let p = match $pred {
                Some(p) => &p[4 * $y..][..4],
                None => &$dst[at..][..4],
            };
            // SAFETY: `p` holds the 4 samples (8 bytes) read.
            let p = unsafe { _mm_loadl_epi64(p.as_ptr().cast()) };
            let s = _mm_min_epi16(_mm_max_epi16(_mm_add_epi16(p, r), $zero), $max);
            let out = &mut $dst[at..][..4];
            // SAFETY: `out` holds the 4 samples (8 bytes) written.
            unsafe { _mm_storel_epi64(out.as_mut_ptr().cast(), s) };
        }};
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn put4_i16(d: &[i32], pred: Option<&[u16]>, dst: &mut [u16], stride: usize) {
        let d = &d[..16];
        // SAFETY: `d` holds the 16 coefficients (64 bytes) in `[-2600, 2600]`, fitting exact i16 passes.
        let (mut a, mut b, mut c, mut e) = unsafe {
            let r0 = _mm_loadu_si128(d.as_ptr().cast());
            let r1 = _mm_loadu_si128(d[4..].as_ptr().cast());
            let r2 = _mm_loadu_si128(d[8..].as_ptr().cast());
            let r3 = _mm_loadu_si128(d[12..].as_ptr().cast());
            (
                _mm_packs_epi32(r0, r0),
                _mm_packs_epi32(r1, r1),
                _mm_packs_epi32(r2, r2),
                _mm_packs_epi32(r3, r3),
            )
        };
        transpose4_i16!(a, b, c, e);
        butterfly4_i16!(a, b, c, e);
        transpose4_i16!(a, b, c, e);
        butterfly4_i16!(a, b, c, e);
        let (round, zero, max) = (_mm_set1_epi16(32), _mm_setzero_si128(), _mm_set1_epi16(255));
        put_row4_i16!(pred, dst, stride, 0, a, round, zero, max);
        put_row4_i16!(pred, dst, stride, 1, b, round, zero, max);
        put_row4_i16!(pred, dst, stride, 2, c, round, zero, max);
        put_row4_i16!(pred, dst, stride, 3, e, round, zero, max);
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn put4(d: &[i32], pred: Option<&[u16]>, dst: &mut [u16], stride: usize, max: i32) {
        let d = &d[..16];
        // SAFETY: `d` holds the 16 coefficients (64 bytes) read.
        let (mut a, mut b, mut c, mut e) = unsafe {
            (
                _mm_loadu_si128(d.as_ptr().cast()),
                _mm_loadu_si128(d[4..].as_ptr().cast()),
                _mm_loadu_si128(d[8..].as_ptr().cast()),
                _mm_loadu_si128(d[12..].as_ptr().cast()),
            )
        };
        // Each pass runs down columns: transpose before the row pass and the column pass.
        transpose4!(a, b, c, e);
        butterfly4!(a, b, c, e);
        transpose4!(a, b, c, e);
        butterfly4!(a, b, c, e);
        let (zero, max) = (_mm_setzero_si128(), _mm_set1_epi32(max));
        put_row4!(pred, dst, stride, 0, a, zero, max);
        put_row4!(pred, dst, stride, 1, b, zero, max);
        put_row4!(pred, dst, stride, 2, c, zero, max);
        put_row4!(pred, dst, stride, 3, e, zero, max);
    }

    /// Transposes eight rows of eight i32 in place.
    macro_rules! transpose8 {
        ($r:ident) => {{
            let t0 = _mm256_unpacklo_epi32($r[0], $r[1]);
            let t1 = _mm256_unpackhi_epi32($r[0], $r[1]);
            let t2 = _mm256_unpacklo_epi32($r[2], $r[3]);
            let t3 = _mm256_unpackhi_epi32($r[2], $r[3]);
            let t4 = _mm256_unpacklo_epi32($r[4], $r[5]);
            let t5 = _mm256_unpackhi_epi32($r[4], $r[5]);
            let t6 = _mm256_unpacklo_epi32($r[6], $r[7]);
            let t7 = _mm256_unpackhi_epi32($r[6], $r[7]);
            let u0 = _mm256_unpacklo_epi64(t0, t2);
            let u1 = _mm256_unpackhi_epi64(t0, t2);
            let u2 = _mm256_unpacklo_epi64(t1, t3);
            let u3 = _mm256_unpackhi_epi64(t1, t3);
            let u4 = _mm256_unpacklo_epi64(t4, t6);
            let u5 = _mm256_unpackhi_epi64(t4, t6);
            let u6 = _mm256_unpacklo_epi64(t5, t7);
            let u7 = _mm256_unpackhi_epi64(t5, t7);
            $r = [
                _mm256_permute2x128_si256::<0x20>(u0, u4),
                _mm256_permute2x128_si256::<0x20>(u1, u5),
                _mm256_permute2x128_si256::<0x20>(u2, u6),
                _mm256_permute2x128_si256::<0x20>(u3, u7),
                _mm256_permute2x128_si256::<0x31>(u0, u4),
                _mm256_permute2x128_si256::<0x31>(u1, u5),
                _mm256_permute2x128_si256::<0x31>(u2, u6),
                _mm256_permute2x128_si256::<0x31>(u3, u7),
            ];
        }};
    }

    /// The 8-point butterfly of `transform::idct_8x8` (equations 8-358..8-389) in place.
    macro_rules! butterfly8 {
        ($x:ident) => {{
            let h1 = _mm256_srai_epi32::<1>($x[1]);
            let h2 = _mm256_srai_epi32::<1>($x[2]);
            let h3 = _mm256_srai_epi32::<1>($x[3]);
            let h5 = _mm256_srai_epi32::<1>($x[5]);
            let h6 = _mm256_srai_epi32::<1>($x[6]);
            let h7 = _mm256_srai_epi32::<1>($x[7]);
            let e0 = _mm256_add_epi32($x[0], $x[4]);
            let e1 = _mm256_sub_epi32(_mm256_sub_epi32(_mm256_sub_epi32($x[5], $x[3]), $x[7]), h7);
            let e2 = _mm256_sub_epi32($x[0], $x[4]);
            let e3 = _mm256_sub_epi32(_mm256_sub_epi32(_mm256_add_epi32($x[1], $x[7]), $x[3]), h3);
            let e4 = _mm256_sub_epi32(h2, $x[6]);
            let e5 = _mm256_add_epi32(_mm256_add_epi32(_mm256_sub_epi32($x[7], $x[1]), $x[5]), h5);
            let e6 = _mm256_add_epi32($x[2], h6);
            let e7 = _mm256_add_epi32(_mm256_add_epi32(_mm256_add_epi32($x[3], $x[5]), $x[1]), h1);
            let f0 = _mm256_add_epi32(e0, e6);
            let f1 = _mm256_add_epi32(e1, _mm256_srai_epi32::<2>(e7));
            let f2 = _mm256_add_epi32(e2, e4);
            let f3 = _mm256_add_epi32(e3, _mm256_srai_epi32::<2>(e5));
            let f4 = _mm256_sub_epi32(e2, e4);
            let f5 = _mm256_sub_epi32(_mm256_srai_epi32::<2>(e3), e5);
            let f6 = _mm256_sub_epi32(e0, e6);
            let f7 = _mm256_sub_epi32(e7, _mm256_srai_epi32::<2>(e1));
            $x = [
                _mm256_add_epi32(f0, f7),
                _mm256_add_epi32(f2, f5),
                _mm256_add_epi32(f4, f3),
                _mm256_add_epi32(f6, f1),
                _mm256_sub_epi32(f6, f1),
                _mm256_sub_epi32(f4, f3),
                _mm256_sub_epi32(f2, f5),
                _mm256_sub_epi32(f0, f7),
            ];
        }};
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn put8(d: &[i32], pred: Option<&[u16]>, dst: &mut [u16], stride: usize, max: i32) {
        let d = &d[..64];
        let mut x = [_mm256_setzero_si256(); 8];
        for (y, v) in x.iter_mut().enumerate() {
            // SAFETY: `d` holds the 64 coefficients (256 bytes), eight per row read.
            *v = unsafe { _mm256_loadu_si256(d[8 * y..].as_ptr().cast()) };
        }
        // Rows first, then columns, as in the scalar transform; each pass runs down columns.
        transpose8!(x);
        butterfly8!(x);
        transpose8!(x);
        butterfly8!(x);
        let (zero, max) = (_mm256_setzero_si256(), _mm256_set1_epi32(max));
        let round = _mm256_set1_epi32(32);
        for (y, &o) in x.iter().enumerate() {
            let r = _mm256_srai_epi32::<6>(_mm256_add_epi32(o, round));
            let at = y * stride;
            let p = match pred {
                Some(p) => &p[8 * y..][..8],
                None => &dst[at..][..8],
            };
            // SAFETY: `p` holds the 8 samples (16 bytes) read.
            let p = _mm256_cvtepu16_epi32(unsafe { _mm_loadu_si128(p.as_ptr().cast()) });
            let s = _mm256_min_epi32(_mm256_max_epi32(_mm256_add_epi32(p, r), zero), max);
            let s = _mm_packus_epi32(_mm256_castsi256_si128(s), _mm256_extracti128_si256::<1>(s));
            let out = &mut dst[at..][..8];
            // SAFETY: `out` holds the 8 samples (16 bytes) written.
            unsafe { _mm_storeu_si128(out.as_mut_ptr().cast(), s) };
        }
    }
}

/// Whether the mixing kernels take a block of `W` wide predictions of `n` samples: whole
/// vectors of sixteen samples, at least four per row.
#[cfg(target_arch = "x86_64")]
fn mixes<const W: usize>(n: usize) -> bool {
    avx2() && W >= 4 && n.is_multiple_of(16)
}

/// Equation 8-301 over the `W` wide predictions of both lists:
/// `Clip((a * w0 + b * w1 + round) >> (log2 + 1))`, `round` folding in both offsets. Weights
/// lie in `[-128, 128]` and samples have at most 10 bits. False when the AVX2 kernel does not take
/// this block or processor: the caller runs the portable loop.
pub fn bi_weight<const W: usize>(
    l0: &[u16],
    l1: &[u16],
    weights: (i32, i32, i32, i32),
    max: i32,
    dst: &mut [u16],
    row: usize,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if l0.len() == l1.len() && mixes::<W>(l0.len()) {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { mix::bi_weight::<W>(l0, l1, weights, max, dst, row) };
        return true;
    }
    let _ = (l0, l1, weights, max, dst, row);
    false
}

/// Equations 8-299 and 8-300 over one `W` wide prediction `s`:
/// `Clip(((s * w + 2^(log2 - 1)) >> log2) + o)`, or `Clip(s * w + o)` when `log2` is 0.
/// False as in [`bi_weight`].
pub fn weight<const W: usize>(
    s: &[u16],
    weight: (i32, i32, i32),
    max: i32,
    dst: &mut [u16],
    row: usize,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if mixes::<W>(s.len()) {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { mix::weight::<W>(s, weight, max, dst, row) };
        return true;
    }
    let _ = (s, weight, max, dst, row);
    false
}

/// Weighted mixing of the list predictions in sixteen 16-bit lanes: one row of a
/// 16 wide block, two of an 8 wide one or four of a 4 wide one per vector. Helpers are macros
/// so that everything inlines into the two kernels.
#[cfg(target_arch = "x86_64")]
mod mix {
    use std::arch::x86_64::*;

    /// Vector `v` of a prediction packed `W` wide.
    macro_rules! load {
        ($s:expr, $v:expr) => {{
            let s = &$s[16 * $v..][..16];
            // SAFETY: `s` holds the 16 samples (32 bytes) read.
            unsafe { _mm256_loadu_si256(s.as_ptr().cast()) }
        }};
    }

    /// Stores vector `v`, rows `16 / W * v..` of the block, into `dst`.
    macro_rules! store {
        ($w:expr, $dst:expr, $row:expr, $v:expr, $x:expr) => {{
            let (x, row) = ($x, $row);
            let at = 16 / $w * $v * row;
            if $w == 16 {
                let d = &mut $dst[at..][..16];
                // SAFETY: `d` holds the 16 samples (32 bytes) written.
                unsafe { _mm256_storeu_si256(d.as_mut_ptr().cast(), x) }
            } else {
                let (lo, hi) = (_mm256_castsi256_si128(x), _mm256_extracti128_si256::<1>(x));
                if $w == 8 {
                    let d = &mut $dst[at..][..row + 8];
                    // SAFETY: `d` holds both rows of 8 samples (16 bytes each) written.
                    unsafe {
                        _mm_storeu_si128(d.as_mut_ptr().cast(), lo);
                        _mm_storeu_si128(d[row..].as_mut_ptr().cast(), hi);
                    }
                } else {
                    let d = &mut $dst[at..][..3 * row + 4];
                    // SAFETY: `d` holds the four rows of 4 samples (8 bytes each) written.
                    unsafe {
                        _mm_storel_epi64(d.as_mut_ptr().cast(), lo);
                        _mm_storel_epi64(d[row..].as_mut_ptr().cast(), _mm_unpackhi_epi64(lo, lo));
                        _mm_storel_epi64(d[2 * row..].as_mut_ptr().cast(), hi);
                        _mm_storel_epi64(
                            d[3 * row..].as_mut_ptr().cast(),
                            _mm_unpackhi_epi64(hi, hi),
                        );
                    }
                }
            }
        }};
    }

    /// The i32 results of the low and high unpack halves as sixteen samples in their original
    /// order, clipped to `[0, max]`. The signed saturation of the pack keeps the order of
    /// every value, so clipping after it is exact.
    macro_rules! clip {
        ($lo:expr, $hi:expr, $max:expr) => {{
            let s = _mm256_packs_epi32($lo, $hi);
            _mm256_min_epi16(_mm256_max_epi16(s, _mm256_setzero_si256()), $max)
        }};
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn bi_weight<const W: usize>(
        l0: &[u16],
        l1: &[u16],
        (w0, w1, round, log2): (i32, i32, i32, i32),
        max: i32,
        dst: &mut [u16],
        row: usize,
    ) {
        // Pairs (a, b) of the unpack times (w0, w1): a * w0 + b * w1 in each i32 lane.
        let w = _mm256_set1_epi32((w1 << 16) | (w0 & 0xffff));
        let round = _mm256_set1_epi32(round);
        let shift = _mm_cvtsi32_si128(log2 + 1);
        let max = _mm256_set1_epi16(max as i16);
        macro_rules! part {
            ($p:expr) => {
                _mm256_sra_epi32(_mm256_add_epi32(_mm256_madd_epi16($p, w), round), shift)
            };
        }
        for v in 0..l0.len() / 16 {
            let (a, b) = (load!(l0, v), load!(l1, v));
            let lo = part!(_mm256_unpacklo_epi16(a, b));
            let hi = part!(_mm256_unpackhi_epi16(a, b));
            store!(W, dst, row, v, clip!(lo, hi, max));
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn weight<const W: usize>(
        s: &[u16],
        (w, o, log2): (i32, i32, i32),
        max: i32,
        dst: &mut [u16],
        row: usize,
    ) {
        // Pairs (s, 1) of the unpack times (w, 2^(log2 - 1)): the product and its rounding.
        let rounding = if log2 > 0 { 1 << (log2 - 1) } else { 0 };
        let w = _mm256_set1_epi32((rounding << 16) | (w & 0xffff));
        let (one, o) = (_mm256_set1_epi16(1), _mm256_set1_epi32(o));
        let shift = _mm_cvtsi32_si128(log2);
        let max = _mm256_set1_epi16(max as i16);
        macro_rules! part {
            ($p:expr) => {
                _mm256_add_epi32(_mm256_sra_epi32(_mm256_madd_epi16($p, w), shift), o)
            };
        }
        for v in 0..s.len() / 16 {
            let x = load!(s, v);
            let lo = part!(_mm256_unpacklo_epi16(x, one));
            let hi = part!(_mm256_unpackhi_epi16(x, one));
            store!(W, dst, row, v, clip!(lo, hi, max));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(mut seed: u64) -> impl FnMut() -> u64 {
        move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        }
    }

    /// The portable reconstruction: scalar transform, add, clip.
    fn reference<const W: usize>(
        d: &[[i32; W]; W],
        pred: &[[u16; W]; W],
        max: i32,
    ) -> [[u16; W]; W] {
        let r = crate::transform::inverse(d);
        std::array::from_fn(|y| {
            std::array::from_fn(|x| (i32::from(pred[y][x]) + r[y][x]).clamp(0, max) as u16)
        })
    }

    fn check_idct<const W: usize>(rand: &mut impl FnMut() -> u64, depth: u32, case: usize) {
        let limit = 1i64 << (7 + depth);
        let max = (1i32 << depth) - 1;
        // Scaled coefficients anywhere in (-limit, limit): extremes, zero, small, random.
        let coef = |rand: &mut dyn FnMut() -> u64| -> i32 {
            (match (case + rand() as usize) % 6 {
                0 => -limit,
                1 => limit - 1,
                2 => 0,
                3 => (rand() % 64) as i64 - 32,
                _ => (rand() % (2 * limit as u64)) as i64 - limit,
            }) as i32
        };
        let d: [[i32; W]; W] = std::array::from_fn(|_| std::array::from_fn(|_| coef(rand)));
        let pred: [[u16; W]; W] = std::array::from_fn(|_| {
            std::array::from_fn(|_| match case % 3 {
                0 => 0,
                1 => max as u16,
                _ => (rand() % (max as u64 + 1)) as u16,
            })
        });
        let want = reference(&d, &pred, max);
        // Luma and chroma plane strides of 4:2:0 and 4:4:4 pictures, and the macroblock buffers.
        for stride in [W, 16, 8 + W, 1920 + 64, 960 + 32] {
            let mut given = vec![0xaaaau16; stride * W + W];
            let mut inplace = given.clone();
            for y in 0..W {
                inplace[y * stride..][..W].copy_from_slice(&pred[y]);
            }
            put_idct(&d, Some(&pred), &mut given, stride, max);
            put_idct(&d, None, &mut inplace, stride, max);
            for (k, (&g, &i)) in given.iter().zip(&inplace).enumerate() {
                let (x, y) = (k % stride, k / stride);
                if x < W && y < W {
                    assert_eq!(
                        g, want[y][x],
                        "{W} depth {depth} case {case} at {x},{y} d {d:?}"
                    );
                    assert_eq!(
                        i, want[y][x],
                        "{W} in place depth {depth} case {case} at {x},{y}"
                    );
                } else {
                    assert_eq!(g, 0xaaaa, "{W} wrote outside the block at {x},{y}");
                }
            }
        }
    }

    /// `put_idct` (AVX2 where the processor has it) against the scalar transform, add and clip:
    /// 4x4 and 8x8, 8 and 10 bit, coefficients at the range ends and random, predictions
    /// all 0, all maximum and random, from a separate buffer and in place.
    #[test]
    fn put_idct_matches_the_scalar_reconstruction() {
        eprintln!("avx2 kernels: {}", avx2());
        let mut rand = rng(0x2545_f491_4f6c_dd1d);
        let mut cases = 0;
        for depth in [8, 10] {
            for case in 0..3000 {
                check_idct::<4>(&mut rand, depth, case);
                check_idct::<8>(&mut rand, depth, case);
                cases += 2;
            }
        }
        assert_eq!(cases, 12_000);
    }

    #[test]
    fn put4_i16_boundary_matches_scalar() {
        let mut rand = rng(0x9e37_79b9_7f4a_7c15);
        for case in 0..400 {
            let mut d = [[0i32; 4]; 4];
            for r in &mut d {
                for c in r.iter_mut() {
                    *c = match case % 5 {
                        0 => -2600,
                        1 => 2600,
                        2 => -2601,
                        3 => 2601,
                        _ => (rand() % 5203) as i32 - 2601,
                    };
                }
            }
            if case % 5 <= 3 {
                d[case % 4][(case / 4) % 4] = if case % 2 == 0 { 2600 } else { -2600 };
                if case % 5 == 2 {
                    d[3][3] = -2601;
                } else if case % 5 == 3 {
                    d[0][0] = 2601;
                }
            }
            let pred: [[u16; 4]; 4] =
                std::array::from_fn(|_| std::array::from_fn(|_| (rand() % 256) as u16));
            let want = reference(&d, &pred, 255);
            let mut dst = vec![0x5555u16; 16 * 4];
            put_idct(&d, Some(&pred), &mut dst, 16, 255);
            for y in 0..4 {
                assert_eq!(&dst[y * 16..][..4], &want[y], "case {case} row {y}");
            }
        }
    }

    #[test]
    fn intra_kernels_match_scalar_reference() {
        let mut rand = rng(0x517c_c1b7_2722_0a95);
        for depth in [8u32, 10] {
            let max = (1i32 << depth) - 1;
            for _ in 0..64 {
                let top16: [u16; 16] = std::array::from_fn(|_| (rand() % (max as u64 + 1)) as u16);
                let left16: [u16; 16] = std::array::from_fn(|_| (rand() % (max as u64 + 1)) as u16);
                let tl = (rand() % (max as u64 + 1)) as u16;
                assert_eq!(
                    intra_16x16_sum(&top16),
                    top16.iter().map(|&v| u32::from(v)).sum::<u32>()
                );
                let mut got16 = [[0u16; 16]; 16];
                let mut want16 = [[0u16; 16]; 16];
                intra_16x16_plane(&top16, &left16, tl, max, &mut got16);
                intra_16x16_plane_scalar(&top16, &left16, tl, max, &mut want16);
                assert_eq!(got16, want16);

                let top8: [u16; 8] = std::array::from_fn(|_| (rand() % (max as u64 + 1)) as u16);
                for height in [8usize, 16] {
                    let mut gotc = [[0u16; 8]; 16];
                    let mut wantc = [[0u16; 8]; 16];
                    intra_chroma_plane(&top8, &left16, tl, height, max, &mut gotc);
                    intra_chroma_plane_scalar(&top8, &left16, tl, height, max, &mut wantc);
                    assert_eq!(&gotc[..height], &wantc[..height]);
                }

                let tr8: [u16; 8] = std::array::from_fn(|_| (rand() % (max as u64 + 1)) as u16);
                let lf8: [u16; 8] = std::array::from_fn(|_| (rand() % (max as u64 + 1)) as u16);
                for mode in 3..=8u8 {
                    let mut got8 = [[0u16; 8]; 8];
                    let mut want8 = [[0u16; 8]; 8];
                    intra_8x8_predict(mode, &top8, &tr8, &lf8, tl, max, &mut got8);
                    intra_8x8_scalar(mode, &top8, &tr8, &lf8, tl, max, &mut want8);
                    assert_eq!(got8, want8, "mode {mode} depth {depth}");
                }
            }
        }
    }

    #[test]
    fn mc_small_blocks_match_scalar_u8_and_u16() {
        let mut rand = rng(0xa076_1d64_78bd_642f);
        let (w_pic, h_pic, stride) = (64usize, 48usize, 64usize);
        let c_stride = stride / 2;
        for depth in [8u32, 10] {
            let luma_u16: Vec<u16> = (0..stride * h_pic)
                .map(|_| (rand() % (1u64 << depth)) as u16)
                .collect();
            let cb_u16: Vec<u16> = (0..c_stride * (h_pic / 2))
                .map(|_| (rand() % (1u64 << depth)) as u16)
                .collect();
            let cr_u16: Vec<u16> = (0..c_stride * (h_pic / 2))
                .map(|_| (rand() % (1u64 << depth)) as u16)
                .collect();
            let pic_u16 = crate::mc::RefPic {
                planes: crate::mc::Planes::Flat {
                    luma: &luma_u16,
                    cb: &cb_u16,
                    cr: &cr_u16,
                },
                stride,
                chroma_stride: c_stride,
                width: w_pic,
                height: h_pic,
                chroma_width: w_pic / 2,
                chroma_height: h_pic / 2,
                depth,
            };
            let mut sps = crate::tests::test_sps();
            sps.depth_luma = depth as u8;
            sps.depth_chroma = depth as u8;
            sps.width_mbs = 4;
            sps.height_map_units = 3;
            sps.width = w_pic as u32;
            sps.height = h_pic as u32;
            let decoded_u8 = (depth == 8)
                .then(|| crate::Decoded::from_planes(&sps, &luma_u16, &cb_u16, &cr_u16));
            let pic_u8 = decoded_u8.as_ref().map(|d| crate::mc::RefPic {
                planes: crate::mc::Planes::Banded(d),
                stride,
                chroma_stride: c_stride,
                width: w_pic,
                height: h_pic,
                chroma_width: w_pic / 2,
                chroma_height: h_pic / 2,
                depth,
            });
            for pic in std::iter::once(&pic_u16).chain(pic_u8.as_ref()) {
                for fy in 0..4i32 {
                    for fx in 0..4i32 {
                        let mv = [fx, fy];
                        let mut simd_luma = [0u16; 4 * 4];
                        let mut scalar_luma = [0u16; 4 * 4];
                        luma_block(pic, 0, 16, 16, mv, 4, 4, &mut simd_luma);
                        crate::mc::luma_block_impl(pic, 0, 16, 16, mv, 4, 4, &mut scalar_luma);
                        assert_eq!(simd_luma, scalar_luma, "luma 4x4 mv {mv:?}");
                    }
                }
                for my in 0..8i32 {
                    for mx in 0..8i32 {
                        let mv = [mx, my];
                        for (w, h) in [(4usize, 2usize), (2, 4), (2, 2)] {
                            let mut simd_c = vec![0u16; w * h];
                            let mut scalar_c = vec![0u16; w * h];
                            chroma_block(pic, 0, 16, 16, mv, w, h, &mut simd_c);
                            crate::mc::chroma_block_impl(pic, 0, 16, 16, mv, w, h, &mut scalar_c);
                            assert_eq!(simd_c, scalar_c, "chroma {w}x{h} mv {mv:?}");
                        }
                    }
                }
            }
        }
    }
}

/// One edge of the deblocking filter as the kernels take it: alpha, beta and the largest sample,
/// tC0 per segment of the edge (negative where the segment is not filtered, 0 where bS is 4) and
/// whether bS is 4.
#[derive(Clone, Copy, Debug)]
pub struct Edge {
    pub alpha: i16,
    pub beta: i16,
    pub max: i16,
    pub tc0: [i16; 4],
    pub strong: bool,
}

impl Edge {
    /// An edge that changes nothing.
    pub const OFF: Edge = Edge {
        alpha: 0,
        beta: 0,
        // The weak filter clips every lane to `max`, filtered or not: no clip for samples kept.
        max: i16::MAX,
        tc0: [-1; 4],
        strong: false,
    };
}

/// The vertical luma-style edges of one macroblock (left, then internal at 4, 8 and 12), with one
/// transposition of the rows they touch; `None` edges are not filtered. False when AVX2 is off.
pub fn deblock_luma_vertical(
    plane: &mut [u16],
    stride: usize,
    x0: usize,
    y0: usize,
    edges: &[Option<Edge>; 4],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { deblock::luma_vertical(plane, stride, x0, y0, edges) };
        return true;
    }
    let _ = (plane, stride, x0, y0, edges);
    false
}

/// One horizontal luma-style edge at row `y`, sixteen columns from `x0`. False when AVX2 is off.
pub fn deblock_luma_horizontal(
    plane: &mut [u16],
    stride: usize,
    y: usize,
    x0: usize,
    edge: &Edge,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { deblock::luma_horizontal(plane, stride, y, x0, edge) };
        return true;
    }
    let _ = (plane, stride, y, x0, edge);
    false
}

/// The two vertical 4:2:0 chroma edges of one macroblock (left at `cx`, internal at `cx + 4`) in
/// Cb and Cr at once, one edge per component (`[cb, cr]`, `None` when neither filters it). False
/// when AVX2 is off.
pub fn deblock_chroma420_vertical(
    planes: [&mut [u16]; 2],
    stride: usize,
    cx: usize,
    cy: usize,
    edges: &[Option<[Edge; 2]>; 2],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { deblock::chroma_vertical(planes, stride, cx, cy, edges) };
        return true;
    }
    let _ = (planes, stride, cx, cy, edges);
    false
}

/// One horizontal 4:2:0 chroma edge at row `y`, eight columns from `cx`, in Cb and Cr at once.
/// False when AVX2 is off.
pub fn deblock_chroma420_horizontal(
    planes: [&mut [u16]; 2],
    stride: usize,
    y: usize,
    cx: usize,
    edge: &[Edge; 2],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { deblock::chroma_horizontal(planes, stride, y, cx, edge) };
        return true;
    }
    let _ = (planes, stride, y, cx, edge);
    false
}

/// The deblocking filters of clauses 8.7.2.3 and 8.7.2.4 in sixteen 16-bit lanes, one position of
/// an edge per lane, as `crate::deblock::filter_positions`: samples have at most 10 bits, so no
/// term passes 2^13. The kernel and the transposition are macros so that each entry point is one
/// function without calls.
#[cfg(target_arch = "x86_64")]
mod deblock {
    use super::Edge;
    use std::arch::x86_64::*;

    /// Loads 8 samples via a pre-validated base pointer.
    macro_rules! ld8_ptr {
        ($p:expr) => {
            _mm_loadu_si128(($p).cast())
        };
    }

    /// Stores 8 samples via a pre-validated base pointer.
    macro_rules! st8_ptr {
        ($p:expr, $v:expr) => {
            _mm_storeu_si128(($p).cast(), $v)
        };
    }

    /// Loads 16 samples via a pre-validated base pointer.
    macro_rules! ld16_ptr {
        ($p:expr) => {
            _mm256_loadu_si256(($p).cast())
        };
    }

    /// Stores 16 samples via a pre-validated base pointer.
    macro_rules! st16_ptr {
        ($p:expr, $v:expr) => {
            _mm256_storeu_si256(($p).cast(), $v)
        };
    }

    /// 8x8 transposition of 16-bit samples within each 128-bit lane: vector k of the result holds
    /// sample k of every input vector.
    macro_rules! transpose {
        ($a:expr) => {{
            let a: [__m256i; 8] = $a;
            let t0 = _mm256_unpacklo_epi16(a[0], a[1]);
            let t1 = _mm256_unpackhi_epi16(a[0], a[1]);
            let t2 = _mm256_unpacklo_epi16(a[2], a[3]);
            let t3 = _mm256_unpackhi_epi16(a[2], a[3]);
            let t4 = _mm256_unpacklo_epi16(a[4], a[5]);
            let t5 = _mm256_unpackhi_epi16(a[4], a[5]);
            let t6 = _mm256_unpacklo_epi16(a[6], a[7]);
            let t7 = _mm256_unpackhi_epi16(a[6], a[7]);
            let u0 = _mm256_unpacklo_epi32(t0, t2);
            let u1 = _mm256_unpackhi_epi32(t0, t2);
            let u2 = _mm256_unpacklo_epi32(t1, t3);
            let u3 = _mm256_unpackhi_epi32(t1, t3);
            let u4 = _mm256_unpacklo_epi32(t4, t6);
            let u5 = _mm256_unpackhi_epi32(t4, t6);
            let u6 = _mm256_unpacklo_epi32(t5, t7);
            let u7 = _mm256_unpackhi_epi32(t5, t7);
            [
                _mm256_unpacklo_epi64(u0, u4),
                _mm256_unpackhi_epi64(u0, u4),
                _mm256_unpacklo_epi64(u1, u5),
                _mm256_unpackhi_epi64(u1, u5),
                _mm256_unpacklo_epi64(u2, u6),
                _mm256_unpackhi_epi64(u2, u6),
                _mm256_unpacklo_epi64(u3, u7),
                _mm256_unpackhi_epi64(u3, u7),
            ]
        }};
    }

    /// Lanes of `lo` in the low half and of `hi` in the high half, each value of `tc0` over
    /// `per` lanes.
    macro_rules! lanes {
        ($lo:expr, $hi:expr) => {{
            let (lo, hi): ([i16; 8], [i16; 8]) = ($lo, $hi);
            _mm256_setr_epi16(
                lo[0], lo[1], lo[2], lo[3], lo[4], lo[5], lo[6], lo[7], hi[0], hi[1], hi[2], hi[3],
                hi[4], hi[5], hi[6], hi[7],
            )
        }};
    }

    macro_rules! absd {
        ($a:expr, $b:expr) => {
            _mm256_abs_epi16(_mm256_sub_epi16($a, $b))
        };
    }
    macro_rules! below {
        ($v:expr, $limit:expr) => {
            _mm256_cmpgt_epi16($limit, $v)
        };
    }
    macro_rules! pick {
        ($mask:expr, $a:expr, $b:expr) => {
            _mm256_blendv_epi8($b, $a, $mask)
        };
    }
    macro_rules! add {
        ($a:expr, $b:expr) => {
            _mm256_add_epi16($a, $b)
        };
    }
    macro_rules! bound {
        ($v:expr, $t:expr) => {
            _mm256_min_epi16(
                _mm256_max_epi16($v, _mm256_sub_epi16(_mm256_setzero_si256(), $t)),
                $t,
            )
        };
    }

    /// Filters the edge between rows `$r[3]` and `$r[4]` of eight vectors p3..p0, q0..q3, in
    /// place; evaluates to whether any lane passed equation 8-460.
    macro_rules! filter {
        ($r:expr, $alpha:expr, $beta:expr, $tc0:expr, $max:expr, $strong:expr, $chroma:expr) => {{
            let r: &mut [__m256i] = &mut $r[..8];
            let (alpha, beta, tc0, max): (__m256i, __m256i, __m256i, __m256i) =
                ($alpha, $beta, $tc0, $max);
            let (strong, chroma): (bool, bool) = ($strong, $chroma);
            let [p3, p2, p1, p0, q0, q1, q2, q3] = [r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]];
            let zero = _mm256_setzero_si256();
            let on = _mm256_and_si256(
                _mm256_and_si256(
                    _mm256_cmpgt_epi16(tc0, _mm256_set1_epi16(-1)),
                    below!(absd!(p0, q0), alpha),
                ),
                _mm256_and_si256(below!(absd!(p1, p0), beta), below!(absd!(q1, q0), beta)),
            );
            let any = _mm256_testz_si256(on, on) == 0;
            if any {
                let c2 = _mm256_set1_epi16(2);
                let c4 = _mm256_set1_epi16(4);
                if strong {
                    // Clause 8.7.2.4.
                    let short_p =
                        _mm256_srai_epi16::<2>(add!(add!(add!(p1, p1), add!(p0, q1)), c2));
                    let short_q =
                        _mm256_srai_epi16::<2>(add!(add!(add!(q1, q1), add!(q0, p1)), c2));
                    if chroma {
                        r[3] = pick!(on, short_p, p0);
                        r[4] = pick!(on, short_q, q0);
                    } else {
                        let near = below!(absd!(p0, q0), add!(_mm256_srai_epi16::<2>(alpha), c2));
                        let ap = _mm256_and_si256(near, below!(absd!(p2, p0), beta));
                        let aq = _mm256_and_si256(near, below!(absd!(q2, q0), beta));
                        let s = add!(p0, q0);
                        let s2 = add!(s, s);
                        let long_p = _mm256_srai_epi16::<3>(add!(
                            add!(add!(p2, add!(p1, p1)), add!(s2, q1)),
                            c4
                        ));
                        let long_q = _mm256_srai_epi16::<3>(add!(
                            add!(add!(q2, add!(q1, q1)), add!(s2, p1)),
                            c4
                        ));
                        let (onp, onq) = (_mm256_and_si256(on, ap), _mm256_and_si256(on, aq));
                        r[3] = pick!(on, pick!(ap, long_p, short_p), p0);
                        r[2] = pick!(
                            onp,
                            _mm256_srai_epi16::<2>(add!(add!(p2, p1), add!(s, c2))),
                            p1
                        );
                        let p2_3 = add!(add!(p2, p2), p2);
                        r[1] = pick!(
                            onp,
                            _mm256_srai_epi16::<3>(add!(
                                add!(add!(p3, p3), p2_3),
                                add!(add!(p1, s), c4)
                            )),
                            p2
                        );
                        r[4] = pick!(on, pick!(aq, long_q, short_q), q0);
                        r[5] = pick!(
                            onq,
                            _mm256_srai_epi16::<2>(add!(add!(q2, q1), add!(s, c2))),
                            q1
                        );
                        let q2_3 = add!(add!(q2, q2), q2);
                        r[6] = pick!(
                            onq,
                            _mm256_srai_epi16::<3>(add!(
                                add!(add!(q3, q3), q2_3),
                                add!(add!(q1, s), c4)
                            )),
                            q2
                        );
                    }
                } else {
                    // Clause 8.7.2.3.
                    let tc = if chroma {
                        add!(tc0, _mm256_set1_epi16(1))
                    } else {
                        let middle = _mm256_avg_epu16(p0, q0);
                        let ap = below!(absd!(p2, p0), beta);
                        let aq = below!(absd!(q2, q0), beta);
                        let dp = bound!(
                            _mm256_srai_epi16::<1>(_mm256_sub_epi16(
                                add!(p2, middle),
                                add!(p1, p1)
                            )),
                            tc0
                        );
                        let dq = bound!(
                            _mm256_srai_epi16::<1>(_mm256_sub_epi16(
                                add!(q2, middle),
                                add!(q1, q1)
                            )),
                            tc0
                        );
                        r[2] = add!(p1, _mm256_and_si256(dp, _mm256_and_si256(ap, on)));
                        r[5] = add!(q1, _mm256_and_si256(dq, _mm256_and_si256(aq, on)));
                        _mm256_sub_epi16(_mm256_sub_epi16(tc0, ap), aq)
                    };
                    let delta = _mm256_srai_epi16::<3>(add!(
                        add!(
                            _mm256_slli_epi16::<2>(_mm256_sub_epi16(q0, p0)),
                            _mm256_sub_epi16(p1, q1)
                        ),
                        c4
                    ));
                    let d = _mm256_and_si256(bound!(delta, tc), on);
                    r[3] = _mm256_min_epi16(_mm256_max_epi16(add!(p0, d), zero), max);
                    r[4] = _mm256_min_epi16(_mm256_max_epi16(_mm256_sub_epi16(q0, d), zero), max);
                }
            }
            any
        }};
    }

    /// tC0 of each lane when lane k is position k of a 16 position edge.
    macro_rules! tc16 {
        ($e:expr) => {{
            let t: [i16; 4] = $e.tc0;
            lanes!(
                [t[0], t[0], t[0], t[0], t[1], t[1], t[1], t[1]],
                [t[2], t[2], t[2], t[2], t[3], t[3], t[3], t[3]]
            )
        }};
    }

    /// tC0 of each lane when each half holds the 8 positions of one component's edge.
    macro_rules! tc8 {
        ($lo:expr, $hi:expr) => {{
            let (l, h): ([i16; 4], [i16; 4]) = ($lo.tc0, $hi.tc0);
            lanes!(
                [l[0], l[0], l[1], l[1], l[2], l[2], l[3], l[3]],
                [h[0], h[0], h[1], h[1], h[2], h[2], h[3], h[3]]
            )
        }};
    }

    /// A per-half value of two edges.
    macro_rules! halves {
        ($lo:expr, $hi:expr) => {
            _mm256_set_m128i(_mm_set1_epi16($hi), _mm_set1_epi16($lo))
        };
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn luma_vertical(
        plane: &mut [u16],
        stride: usize,
        x0: usize,
        y0: usize,
        edges: &[Option<Edge>; 4],
    ) {
        // Edge i covers columns x0 + 4i - 4 ..= x0 + 4i + 3: from column x0 - 8, blocks of eight
        // (4i + 4) / 8 ..= (4i + 11) / 8.
        let mut lo = 3;
        let mut hi = 0;
        for (i, e) in edges.iter().enumerate() {
            if e.is_some() {
                lo = lo.min((4 * i + 4) / 8);
                hi = hi.max((4 * i + 11) / 8);
            }
        }
        if lo > hi {
            return;
        }
        let base = (x0 + 8 * lo) - 8;
        // Only blocks lo..=hi are written and read; a zeroed array costs a memset call.
        let mut blocks = [const { std::mem::MaybeUninit::<__m256i>::uninit() }; 24];
        let window = &mut plane[y0 * stride + base..][..15 * stride + 8 * (hi - lo + 1)];
        let wptr = window.as_ptr();
        for b in lo..=hi {
            let at = 8 * (b - lo);
            let mut rows = [_mm256_setzero_si256(); 8];
            for (k, v) in rows.iter_mut().enumerate() {
                // SAFETY: `(k + 8) * stride + at + 8 <= window.len()` for `k < 8` and `b <= hi`.
                *v = unsafe {
                    _mm256_set_m128i(
                        ld8_ptr!(wptr.add((k + 8) * stride + at)),
                        ld8_ptr!(wptr.add(k * stride + at)),
                    )
                };
            }
            let t = transpose!(rows);
            for (slot, v) in blocks[8 * b..][..8].iter_mut().zip(t.iter()) {
                slot.write(*v);
            }
        }
        // SAFETY: the loop above wrote blocks lo..=hi, exactly the vectors of this slice.
        let c: &mut [__m256i] = unsafe {
            std::slice::from_raw_parts_mut(
                blocks.as_mut_ptr().add(8 * lo).cast(),
                8 * (hi - lo + 1),
            )
        };
        let mut changed = false;
        for (i, e) in edges.iter().enumerate() {
            let Some(e) = e else { continue };
            // An edge present lies inside blocks lo..=hi: 8 * lo <= 4 * i + 4.
            changed |= filter!(
                c[4 * i + 4 - 8 * lo..],
                _mm256_set1_epi16(e.alpha),
                _mm256_set1_epi16(e.beta),
                tc16!(e),
                _mm256_set1_epi16(e.max),
                e.strong,
                false
            );
        }
        if !changed {
            return;
        }
        let wptr = window.as_mut_ptr();
        for b in lo..=hi {
            let at = 8 * (b - lo);
            // SAFETY: `c.len() == 8 * (hi - lo + 1)` and `at = 8 * (b - lo)`, so `at + 8 <= c.len()`.
            let block = unsafe { &*c.as_ptr().add(at).cast::<[__m256i; 8]>() };
            let t = transpose!(*block);
            for (k, v) in t.iter().enumerate() {
                // SAFETY: `window` covers all 16 rows and `8 * (hi - lo + 1)` columns.
                unsafe {
                    st8_ptr!(wptr.add(k * stride + at), _mm256_castsi256_si128(*v));
                    st8_ptr!(
                        wptr.add((k + 8) * stride + at),
                        _mm256_extracti128_si256::<1>(*v)
                    );
                }
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn luma_horizontal(plane: &mut [u16], stride: usize, y: usize, x0: usize, e: &Edge) {
        let window = &mut plane[(y - 4) * stride + x0..][..7 * stride + 16];
        let wptr = window.as_ptr();
        let mut r = [_mm256_setzero_si256(); 8];
        for (i, v) in r.iter_mut().enumerate() {
            // SAFETY: `window.len() == 7 * stride + 16` covers 8 rows of 16 samples.
            *v = unsafe { ld16_ptr!(wptr.add(i * stride)) };
        }
        let any = filter!(
            r,
            _mm256_set1_epi16(e.alpha),
            _mm256_set1_epi16(e.beta),
            tc16!(e),
            _mm256_set1_epi16(e.max),
            e.strong,
            false
        );
        if any {
            let wptr = window.as_mut_ptr();
            for (i, v) in r[1..7].iter().enumerate() {
                // SAFETY: `i + 1 < 7` stays inside `window` (`7 * stride + 16`).
                unsafe { st16_ptr!(wptr.add((i + 1) * stride), *v) };
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn chroma_vertical(
        planes: [&mut [u16]; 2],
        stride: usize,
        cx: usize,
        cy: usize,
        edges: &[Option<[Edge; 2]>; 2],
    ) {
        // Edge 0 covers columns cx - 4 ..= cx + 3, edge 1 cx ..= cx + 7.
        let lo = if edges[0].is_some() { 0 } else { 1 };
        if edges[1].is_none() && lo == 1 {
            return;
        }
        let base = cx + 8 * lo - 8;
        let [cb, cr] = planes;
        let cb = &mut cb[cy * stride + base..][..7 * stride + 8 * (2 - lo)];
        let cr = &mut cr[cy * stride + base..][..7 * stride + 8 * (2 - lo)];
        let (cb_ptr, cr_ptr) = (cb.as_ptr(), cr.as_ptr());
        let mut c = [_mm256_setzero_si256(); 16];
        for b in lo..2 {
            let at = 8 * (b - lo);
            let mut rows = [_mm256_setzero_si256(); 8];
            for (k, v) in rows.iter_mut().enumerate() {
                // SAFETY: `cb`/`cr` slices cover 8 rows (`0..=7`) by `8 * (2 - lo)` columns.
                *v = unsafe {
                    _mm256_set_m128i(
                        ld8_ptr!(cr_ptr.add(k * stride + at)),
                        ld8_ptr!(cb_ptr.add(k * stride + at)),
                    )
                };
            }
            let t = transpose!(rows);
            c[8 * b..][..8].copy_from_slice(&t);
        }
        let mut changed = false;
        for (i, e) in edges.iter().enumerate() {
            let Some([b, r]) = e else { continue };
            changed |= filter!(
                c[4 * i + 4..],
                halves!(b.alpha, r.alpha),
                halves!(b.beta, r.beta),
                tc8!(b, r),
                halves!(b.max, r.max),
                b.strong || r.strong,
                true
            );
        }
        if !changed {
            return;
        }
        let (cb_ptr, cr_ptr) = (cb.as_mut_ptr(), cr.as_mut_ptr());
        for b in lo..2 {
            let at = 8 * (b - lo);
            // SAFETY: `c.len() == 16` and `b < 2`, so `8 * b + 8 <= 16`.
            let block = unsafe { &*c.as_ptr().add(8 * b).cast::<[__m256i; 8]>() };
            let t = transpose!(*block);
            for (k, v) in t.iter().enumerate() {
                // SAFETY: `cb`/`cr` slices cover all 8 rows and `8 * (2 - lo)` columns.
                unsafe {
                    st8_ptr!(cb_ptr.add(k * stride + at), _mm256_castsi256_si128(*v));
                    st8_ptr!(
                        cr_ptr.add(k * stride + at),
                        _mm256_extracti128_si256::<1>(*v)
                    );
                }
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn chroma_horizontal(
        planes: [&mut [u16]; 2],
        stride: usize,
        y: usize,
        cx: usize,
        edge: &[Edge; 2],
    ) {
        let [cb, cr] = planes;
        let cb = &mut cb[(y - 4) * stride + cx..][..7 * stride + 8];
        let cr = &mut cr[(y - 4) * stride + cx..][..7 * stride + 8];
        let (cb_ptr, cr_ptr) = (cb.as_ptr(), cr.as_ptr());
        let mut r = [_mm256_setzero_si256(); 8];
        for (i, v) in r.iter_mut().enumerate() {
            // SAFETY: `cb`/`cr` slices have length `7 * stride + 8`, covering 8 rows of 8 samples.
            *v = unsafe {
                _mm256_set_m128i(
                    ld8_ptr!(cr_ptr.add(i * stride)),
                    ld8_ptr!(cb_ptr.add(i * stride)),
                )
            };
        }
        let [b, rr] = edge;
        let any = filter!(
            r,
            halves!(b.alpha, rr.alpha),
            halves!(b.beta, rr.beta),
            tc8!(b, rr),
            halves!(b.max, rr.max),
            b.strong || rr.strong,
            true
        );
        if any {
            let (cb_ptr, cr_ptr) = (cb.as_mut_ptr(), cr.as_mut_ptr());
            for (i, v) in r[3..5].iter().enumerate() {
                // SAFETY: `i + 3 < 5` stays well inside `7 * stride + 8`.
                unsafe {
                    st8_ptr!(cb_ptr.add((i + 3) * stride), _mm256_castsi256_si128(*v));
                    st8_ptr!(
                        cr_ptr.add((i + 3) * stride),
                        _mm256_extracti128_si256::<1>(*v)
                    );
                }
            }
        }
    }
}

/// Sums 16 reference samples for Intra_16x16 DC prediction.
pub fn intra_16x16_sum(slice: &[u16]) -> u32 {
    let slice = &slice[..16];
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: avx2() confirmed that this processor executes AVX2 and `slice` has 16 elements.
        return unsafe { intra::sum16(slice) };
    }
    slice.iter().map(|&v| u32::from(v)).sum()
}

/// Intra_16x16 Plane prediction (clause 8.3.3.4).
pub fn intra_16x16_plane(
    top: &[u16; 16],
    left: &[u16; 16],
    topleft: u16,
    max: i32,
    out: &mut [[u16; 16]; 16],
) {
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { intra::plane_16x16(top, left, topleft, max, out) };
        return;
    }
    intra_16x16_plane_scalar(top, left, topleft, max, out);
}

fn intra_16x16_plane_scalar(
    top: &[u16; 16],
    left: &[u16; 16],
    topleft: u16,
    max: i32,
    out: &mut [[u16; 16]; 16],
) {
    let a = 16 * (i32::from(left[15]) + i32::from(top[15]));
    let mut h = 8 * (i32::from(top[15]) - i32::from(topleft));
    let mut v = 8 * (i32::from(left[15]) - i32::from(topleft));
    for i in 0..7 {
        let w = i as i32 + 1;
        h += w * (i32::from(top[8 + i]) - i32::from(top[6 - i]));
        v += w * (i32::from(left[8 + i]) - i32::from(left[6 - i]));
    }
    let b = (5 * h + 32) >> 6;
    let c = (5 * v + 32) >> 6;
    for (y, row) in out.iter_mut().enumerate() {
        let base = a + c * (y as i32 - 7) + 16;
        for (x, slot) in row.iter_mut().enumerate() {
            *slot = ((base + b * (x as i32 - 7)) >> 5).clamp(0, max) as u16;
        }
    }
}

/// Intra Chroma Plane prediction (clause 8.3.4.4, `height` is 8 or 16).
pub fn intra_chroma_plane(
    top: &[u16; 8],
    left: &[u16; 16],
    topleft: u16,
    height: usize,
    max: i32,
    out: &mut [[u16; 8]; 16],
) {
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { intra::plane_chroma(top, left, topleft, height, max, out) };
        return;
    }
    intra_chroma_plane_scalar(top, left, topleft, height, max, out);
}

fn intra_chroma_plane_scalar(
    top: &[u16; 8],
    left: &[u16; 16],
    topleft: u16,
    height: usize,
    max: i32,
    out: &mut [[u16; 8]; 16],
) {
    let half = (height / 2) as i32;
    let a = 16 * (i32::from(left[height - 1]) + i32::from(top[7]));
    let mut h = 4 * (i32::from(top[7]) - i32::from(topleft));
    for i in 0..3 {
        h += (i as i32 + 1) * (i32::from(top[4 + i]) - i32::from(top[2 - i]));
    }
    let mut v = half * (i32::from(left[height - 1]) - i32::from(topleft));
    for i in 0..(half as usize - 1) {
        v += (i as i32 + 1)
            * (i32::from(left[half as usize + i]) - i32::from(left[half as usize - 2 - i]));
    }
    let b = (34 * h + 32) >> 6;
    let c = ((if height == 16 { 5 } else { 34 }) * v + 32) >> 6;
    for (y, row) in out.iter_mut().take(height).enumerate() {
        let base = a + c * (y as i32 - half + 1) + 16;
        for (x, slot) in row.iter_mut().enumerate() {
            *slot = ((base + b * (x as i32 - 3)) >> 5).clamp(0, max) as u16;
        }
    }
}

/// Intra_8x8 directional prediction for modes `3..=8` from pre-filtered neighbours.
pub fn intra_8x8_predict(
    mode: u8,
    tf: &[u16; 8],
    tr: &[u16; 8],
    lf: &[u16; 8],
    tl: u16,
    max: i32,
    out: &mut [[u16; 8]; 8],
) {
    #[cfg(target_arch = "x86_64")]
    if avx2() {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        unsafe { intra::predict_8x8(mode, tf, tr, lf, tl, max, out) };
        return;
    }
    intra_8x8_scalar(mode, tf, tr, lf, tl, max, out);
}

fn intra_8x8_scalar(
    mode: u8,
    tf: &[u16; 8],
    tr: &[u16; 8],
    lf: &[u16; 8],
    tl: u16,
    max: i32,
    out: &mut [[u16; 8]; 8],
) {
    let t = |k: isize| -> u32 {
        if k < 0 {
            u32::from(tl)
        } else if k < 8 {
            u32::from(tf[k as usize])
        } else {
            u32::from(tr[(k - 8) as usize])
        }
    };
    let l = |k: isize| -> u32 {
        if k < 0 {
            u32::from(tl)
        } else {
            u32::from(lf[k as usize])
        }
    };
    for (y, row) in out.iter_mut().enumerate() {
        for (x, slot) in row.iter_mut().enumerate() {
            let value = match mode {
                3 => {
                    if x == 7 && y == 7 {
                        (t(14) + 3 * t(15) + 2) >> 2
                    } else {
                        let k = (x + y) as isize;
                        (t(k) + 2 * t(k + 1) + t(k + 2) + 2) >> 2
                    }
                }
                4 => {
                    if x > y {
                        let k = (x - y) as isize;
                        (t(k - 2) + 2 * t(k - 1) + t(k) + 2) >> 2
                    } else if x < y {
                        let k = (y - x) as isize;
                        (l(k) + 2 * l(k - 1) + l(k - 2) + 2) >> 2
                    } else {
                        (t(0) + 2 * u32::from(tl) + l(0) + 2) >> 2
                    }
                }
                5 => {
                    let z = 2 * x as isize - y as isize;
                    let k = x as isize - (y >> 1) as isize;
                    if z % 2 == 0 && z >= 0 {
                        (t(k - 1) + t(k) + 1) >> 1
                    } else if z % 2 != 0 && z > 0 {
                        (t(k - 2) + 2 * t(k - 1) + t(k) + 2) >> 2
                    } else if z == -1 {
                        (l(0) + 2 * u32::from(tl) + t(0) + 2) >> 2
                    } else {
                        let ly = y as isize - 2 * x as isize;
                        (l(ly - 1) + 2 * l(ly - 2) + l(ly - 3) + 2) >> 2
                    }
                }
                6 => {
                    let z = 2 * y as isize - x as isize;
                    let k = y as isize - (x >> 1) as isize;
                    if z % 2 == 0 && z >= 0 {
                        (l(k - 1) + l(k) + 1) >> 1
                    } else if z % 2 != 0 && z > 0 {
                        (l(k - 2) + 2 * l(k - 1) + l(k) + 2) >> 2
                    } else if z == -1 {
                        (l(0) + 2 * u32::from(tl) + t(0) + 2) >> 2
                    } else {
                        let tx = x as isize - 2 * y as isize;
                        (t(tx - 1) + 2 * t(tx - 2) + t(tx - 3) + 2) >> 2
                    }
                }
                7 => {
                    let k = (x + (y >> 1)) as isize;
                    if y % 2 == 0 {
                        (t(k) + t(k + 1) + 1) >> 1
                    } else {
                        (t(k) + 2 * t(k + 1) + t(k + 2) + 2) >> 2
                    }
                }
                _ => {
                    let z = x + 2 * y;
                    let k = (y + (x >> 1)) as isize;
                    if z % 2 == 0 && z <= 12 {
                        (l(k) + l(k + 1) + 1) >> 1
                    } else if z % 2 == 1 && z <= 11 {
                        (l(k) + 2 * l(k + 1) + l(k + 2) + 2) >> 2
                    } else if z == 13 {
                        (l(6) + 3 * l(7) + 2) >> 2
                    } else {
                        l(7)
                    }
                }
            };
            *slot = value.clamp(0, max as u32) as u16;
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod intra {
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    pub(super) fn sum16(slice: &[u16]) -> u32 {
        let slice = &slice[..16];
        // SAFETY: `slice` holds 16 `u16` elements (32 bytes).
        let v = unsafe { _mm256_loadu_si256(slice.as_ptr().cast()) };
        let pairs = _mm256_madd_epi16(v, _mm256_set1_epi16(1));
        let sum128 = _mm_add_epi32(
            _mm256_castsi256_si128(pairs),
            _mm256_extracti128_si256::<1>(pairs),
        );
        let sum64 = _mm_hadd_epi32(sum128, sum128);
        let sum32 = _mm_hadd_epi32(sum64, sum64);
        _mm_cvtsi128_si32(sum32) as u32
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn plane_16x16(
        top: &[u16; 16],
        left: &[u16; 16],
        topleft: u16,
        max: i32,
        out: &mut [[u16; 16]; 16],
    ) {
        let a = 16 * (i32::from(left[15]) + i32::from(top[15]));
        let mut h = 8 * (i32::from(top[15]) - i32::from(topleft));
        let mut v = 8 * (i32::from(left[15]) - i32::from(topleft));
        for i in 0..7 {
            let w = i as i32 + 1;
            h += w * (i32::from(top[8 + i]) - i32::from(top[6 - i]));
            v += w * (i32::from(left[8 + i]) - i32::from(left[6 - i]));
        }
        let b = (5 * h + 32) >> 6;
        let c = (5 * v + 32) >> 6;
        let zero = _mm256_setzero_si256();
        let vmax = _mm256_set1_epi32(max);
        let vc = _mm256_set1_epi32(c);
        let base = _mm256_set1_epi32(a + 16 - 7 * c);
        let vb = _mm256_set1_epi32(b);
        let mut v_lo = _mm256_add_epi32(
            base,
            _mm256_mullo_epi32(vb, _mm256_setr_epi32(-7, -6, -5, -4, -3, -2, -1, 0)),
        );
        let mut v_hi = _mm256_add_epi32(v_lo, _mm256_set1_epi32(8 * b));
        for row in out.iter_mut() {
            let lo = _mm256_min_epi32(_mm256_max_epi32(_mm256_srai_epi32::<5>(v_lo), zero), vmax);
            let hi = _mm256_min_epi32(_mm256_max_epi32(_mm256_srai_epi32::<5>(v_hi), zero), vmax);
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(lo, hi));
            // SAFETY: `row` is a 16-element `[u16; 16]` (32 bytes).
            unsafe { _mm256_storeu_si256(row.as_mut_ptr().cast(), packed) };
            v_lo = _mm256_add_epi32(v_lo, vc);
            v_hi = _mm256_add_epi32(v_hi, vc);
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn plane_chroma(
        top: &[u16; 8],
        left: &[u16; 16],
        topleft: u16,
        height: usize,
        max: i32,
        out: &mut [[u16; 8]; 16],
    ) {
        let half = (height / 2) as i32;
        let a = 16 * (i32::from(left[height - 1]) + i32::from(top[7]));
        let mut h = 4 * (i32::from(top[7]) - i32::from(topleft));
        for i in 0..3 {
            h += (i as i32 + 1) * (i32::from(top[4 + i]) - i32::from(top[2 - i]));
        }
        let mut v = half * (i32::from(left[height - 1]) - i32::from(topleft));
        for i in 0..(half as usize - 1) {
            v += (i as i32 + 1)
                * (i32::from(left[half as usize + i]) - i32::from(left[half as usize - 2 - i]));
        }
        let b = (34 * h + 32) >> 6;
        let c = ((if height == 16 { 5 } else { 34 }) * v + 32) >> 6;
        let zero = _mm256_setzero_si256();
        let vmax = _mm256_set1_epi32(max);
        let vc = _mm256_set1_epi32(c);
        let base = _mm256_set1_epi32(a + 16 + (1 - half) * c);
        let mut v_row = _mm256_add_epi32(
            base,
            _mm256_mullo_epi32(
                _mm256_set1_epi32(b),
                _mm256_setr_epi32(-3, -2, -1, 0, 1, 2, 3, 4),
            ),
        );
        for row in out.iter_mut().take(height) {
            let p = _mm256_min_epi32(_mm256_max_epi32(_mm256_srai_epi32::<5>(v_row), zero), vmax);
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(p, p));
            // SAFETY: `row` is an 8-element `[u16; 8]` (16 bytes).
            unsafe { _mm_storeu_si128(row.as_mut_ptr().cast(), _mm256_castsi256_si128(packed)) };
            v_row = _mm256_add_epi32(v_row, vc);
        }
    }

    /// `(a + b + 1) >> 1` for `u16` values `<= 16383`.
    macro_rules! avg2 {
        ($a:expr, $b:expr, $vmax:expr) => {{
            let s = _mm_add_epi16(_mm_add_epi16($a, $b), _mm_set1_epi16(1));
            _mm_min_epu16(_mm_srli_epi16::<1>(s), $vmax)
        }};
    }

    /// `(a + 2*b + c + 2) >> 2` for `u16` values `<= 16383`.
    macro_rules! tap3 {
        ($a:expr, $b:expr, $c:expr, $vmax:expr) => {{
            let b2 = _mm_slli_epi16::<1>($b);
            let s = _mm_add_epi16(_mm_add_epi16($a, $c), _mm_add_epi16(b2, _mm_set1_epi16(2)));
            _mm_min_epu16(_mm_srli_epi16::<2>(s), $vmax)
        }};
    }

    /// Computes Intra_8x8 Vertical-Right (mode 5) into 8 128-bit row vectors.
    #[target_feature(enable = "avx2")]
    fn vr_rows(tf: &[u16; 8], lf: &[u16; 8], tl: u16, vmax: __m128i) -> [__m128i; 8] {
        // st = [tl, tf[0..8]] (9 elements), st_p = [lf[0], tl, tf[0..8]] (10 elements).
        let st = [tl, tf[0], tf[1], tf[2], tf[3], tf[4], tf[5], tf[6], tf[7]];
        let st_p = [
            lf[0], tl, tf[0], tf[1], tf[2], tf[3], tf[4], tf[5], tf[6], tf[7],
        ];
        let sl = [
            tl, lf[0], lf[1], lf[2], lf[3], lf[4], lf[5], lf[6], lf[7], 0,
        ];
        // SAFETY: local stack arrays have exact lengths >= index + 8 for each 16-byte load.
        unsafe {
            let te = avg2!(
                _mm_loadu_si128(st.as_ptr().cast()),
                _mm_loadu_si128(st[1..].as_ptr().cast()),
                vmax
            );
            let to = tap3!(
                _mm_loadu_si128(st_p.as_ptr().cast()),
                _mm_loadu_si128(st_p[1..].as_ptr().cast()),
                _mm_loadu_si128(st_p[2..].as_ptr().cast()),
                vmax
            );
            // Left vertical-right taps [f(tl,l0,l1), f(l0,l1,l2), ..., f(l4,l5,l6)] (6 values used).
            let lf_vec = tap3!(
                _mm_loadu_si128(sl.as_ptr().cast()),
                _mm_loadu_si128(sl[1..].as_ptr().cast()),
                _mm_loadu_si128(sl[2..].as_ptr().cast()),
                vmax
            );
            let mut l6 = [0u16; 8];
            _mm_storeu_si128(l6.as_mut_ptr().cast(), lf_vec);
            let mut even_buf = [0u16; 11];
            let mut odd_buf = [0u16; 11];
            even_buf[0] = l6[4];
            even_buf[1] = l6[2];
            even_buf[2] = l6[0];
            _mm_storeu_si128(even_buf[3..].as_mut_ptr().cast(), te);
            odd_buf[0] = l6[5];
            odd_buf[1] = l6[3];
            odd_buf[2] = l6[1];
            _mm_storeu_si128(odd_buf[3..].as_mut_ptr().cast(), to);
            [
                _mm_loadu_si128(even_buf[3..].as_ptr().cast()),
                _mm_loadu_si128(odd_buf[3..].as_ptr().cast()),
                _mm_loadu_si128(even_buf[2..].as_ptr().cast()),
                _mm_loadu_si128(odd_buf[2..].as_ptr().cast()),
                _mm_loadu_si128(even_buf[1..].as_ptr().cast()),
                _mm_loadu_si128(odd_buf[1..].as_ptr().cast()),
                _mm_loadu_si128(even_buf.as_ptr().cast()),
                _mm_loadu_si128(odd_buf.as_ptr().cast()),
            ]
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn predict_8x8(
        mode: u8,
        tf: &[u16; 8],
        tr: &[u16; 8],
        lf: &[u16; 8],
        tl: u16,
        max: i32,
        out: &mut [[u16; 8]; 8],
    ) {
        let vmax = _mm_set1_epi16(max as i16);
        match mode {
            3 => {
                // t = [tf[0..8], tr[0..8], tr[7]] (17 elements).
                let t = [
                    tf[0], tf[1], tf[2], tf[3], tf[4], tf[5], tf[6], tf[7], tr[0], tr[1], tr[2],
                    tr[3], tr[4], tr[5], tr[6], tr[7], tr[7],
                ];
                let mut f = [0u16; 16];
                // SAFETY: `t` has 17 elements and `f` has 16 elements.
                unsafe {
                    let lo = tap3!(
                        _mm_loadu_si128(t.as_ptr().cast()),
                        _mm_loadu_si128(t[1..].as_ptr().cast()),
                        _mm_loadu_si128(t[2..].as_ptr().cast()),
                        vmax
                    );
                    let hi = tap3!(
                        _mm_loadu_si128(t[7..].as_ptr().cast()),
                        _mm_loadu_si128(t[8..].as_ptr().cast()),
                        _mm_loadu_si128(t[9..].as_ptr().cast()),
                        vmax
                    );
                    _mm_storeu_si128(f.as_mut_ptr().cast(), lo);
                    _mm_storeu_si128(f[7..].as_mut_ptr().cast(), hi);
                    for (y, row) in out.iter_mut().enumerate() {
                        let v = _mm_loadu_si128(f[y..].as_ptr().cast());
                        _mm_storeu_si128(row.as_mut_ptr().cast(), v);
                    }
                }
            }
            4 => {
                // s = [lf[7..=0], tl, tf[0..8]] (17 elements).
                let s = [
                    lf[7], lf[6], lf[5], lf[4], lf[3], lf[2], lf[1], lf[0], tl, tf[0], tf[1],
                    tf[2], tf[3], tf[4], tf[5], tf[6], tf[7],
                ];
                let mut d = [0u16; 16];
                // SAFETY: `s` has 17 elements and `d` has 16 elements.
                unsafe {
                    let lo = tap3!(
                        _mm_loadu_si128(s.as_ptr().cast()),
                        _mm_loadu_si128(s[1..].as_ptr().cast()),
                        _mm_loadu_si128(s[2..].as_ptr().cast()),
                        vmax
                    );
                    let hi = tap3!(
                        _mm_loadu_si128(s[7..].as_ptr().cast()),
                        _mm_loadu_si128(s[8..].as_ptr().cast()),
                        _mm_loadu_si128(s[9..].as_ptr().cast()),
                        vmax
                    );
                    _mm_storeu_si128(d.as_mut_ptr().cast(), lo);
                    _mm_storeu_si128(d[7..].as_mut_ptr().cast(), hi);
                    for (y, row) in out.iter_mut().enumerate() {
                        let v = _mm_loadu_si128(d[7 - y..].as_ptr().cast());
                        _mm_storeu_si128(row.as_mut_ptr().cast(), v);
                    }
                }
            }
            5 => {
                let rows = vr_rows(tf, lf, tl, vmax);
                for (row, v) in out.iter_mut().zip(rows) {
                    // SAFETY: `row` is `[u16; 8]` (16 bytes).
                    unsafe { _mm_storeu_si128(row.as_mut_ptr().cast(), v) };
                }
            }
            6 => {
                let r = vr_rows(lf, tf, tl, vmax);
                // SAFETY: HD is exact transpose of VR with `tf` and `lf` swapped.
                unsafe {
                    let t0 = _mm_unpacklo_epi16(r[0], r[1]);
                    let t1 = _mm_unpackhi_epi16(r[0], r[1]);
                    let t2 = _mm_unpacklo_epi16(r[2], r[3]);
                    let t3 = _mm_unpackhi_epi16(r[2], r[3]);
                    let t4 = _mm_unpacklo_epi16(r[4], r[5]);
                    let t5 = _mm_unpackhi_epi16(r[4], r[5]);
                    let t6 = _mm_unpacklo_epi16(r[6], r[7]);
                    let t7 = _mm_unpackhi_epi16(r[6], r[7]);
                    let u0 = _mm_unpacklo_epi32(t0, t2);
                    let u1 = _mm_unpackhi_epi32(t0, t2);
                    let u2 = _mm_unpacklo_epi32(t1, t3);
                    let u3 = _mm_unpackhi_epi32(t1, t3);
                    let u4 = _mm_unpacklo_epi32(t4, t6);
                    let u5 = _mm_unpackhi_epi32(t4, t6);
                    let u6 = _mm_unpacklo_epi32(t5, t7);
                    let u7 = _mm_unpackhi_epi32(t5, t7);
                    let tr_rows = [
                        _mm_unpacklo_epi64(u0, u4),
                        _mm_unpackhi_epi64(u0, u4),
                        _mm_unpacklo_epi64(u1, u5),
                        _mm_unpackhi_epi64(u1, u5),
                        _mm_unpacklo_epi64(u2, u6),
                        _mm_unpackhi_epi64(u2, u6),
                        _mm_unpacklo_epi64(u3, u7),
                        _mm_unpackhi_epi64(u3, u7),
                    ];
                    for (row, v) in out.iter_mut().zip(tr_rows) {
                        _mm_storeu_si128(row.as_mut_ptr().cast(), v);
                    }
                }
            }
            7 => {
                let t = [
                    tf[0], tf[1], tf[2], tf[3], tf[4], tf[5], tf[6], tf[7], tr[0], tr[1], tr[2],
                    tr[3], tr[4], tr[5], tr[6], tr[7],
                ];
                let mut evens = [0u16; 12];
                let mut odds = [0u16; 12];
                // SAFETY: `t` has 16 elements and `evens`/`odds` have 12 elements.
                unsafe {
                    let e_lo = avg2!(
                        _mm_loadu_si128(t.as_ptr().cast()),
                        _mm_loadu_si128(t[1..].as_ptr().cast()),
                        vmax
                    );
                    let e_hi = avg2!(
                        _mm_loadu_si128(t[3..].as_ptr().cast()),
                        _mm_loadu_si128(t[4..].as_ptr().cast()),
                        vmax
                    );
                    let o_lo = tap3!(
                        _mm_loadu_si128(t.as_ptr().cast()),
                        _mm_loadu_si128(t[1..].as_ptr().cast()),
                        _mm_loadu_si128(t[2..].as_ptr().cast()),
                        vmax
                    );
                    let o_hi = tap3!(
                        _mm_loadu_si128(t[3..].as_ptr().cast()),
                        _mm_loadu_si128(t[4..].as_ptr().cast()),
                        _mm_loadu_si128(t[5..].as_ptr().cast()),
                        vmax
                    );
                    _mm_storeu_si128(evens.as_mut_ptr().cast(), e_lo);
                    _mm_storeu_si128(evens[3..].as_mut_ptr().cast(), e_hi);
                    _mm_storeu_si128(odds.as_mut_ptr().cast(), o_lo);
                    _mm_storeu_si128(odds[3..].as_mut_ptr().cast(), o_hi);
                    for (y, row) in out.iter_mut().enumerate() {
                        let src = if y % 2 == 0 {
                            evens[y / 2..].as_ptr()
                        } else {
                            odds[y / 2..].as_ptr()
                        };
                        _mm_storeu_si128(row.as_mut_ptr().cast(), _mm_loadu_si128(src.cast()));
                    }
                }
            }
            _ => {
                let l7 = lf[7];
                let lp = [lf[0], lf[1], lf[2], lf[3], lf[4], lf[5], lf[6], l7, l7, l7];
                let mut hu = [0u16; 24];
                // SAFETY: `lp` has 10 elements (sufficient for `lp[2..10]`) and `hu` has 24 elements.
                unsafe {
                    let a = _mm_loadu_si128(lp.as_ptr().cast());
                    let b = _mm_loadu_si128(lp[1..].as_ptr().cast());
                    let c = _mm_loadu_si128(lp[2..].as_ptr().cast());
                    let evens = avg2!(a, b, vmax);
                    let odds = tap3!(a, b, c, vmax);
                    let lo = _mm_unpacklo_epi16(evens, odds);
                    let hi = _mm_unpackhi_epi16(evens, odds);
                    let tail = _mm_min_epu16(_mm_set1_epi16(l7 as i16), vmax);
                    _mm_storeu_si128(hu.as_mut_ptr().cast(), lo);
                    _mm_storeu_si128(hu[8..].as_mut_ptr().cast(), hi);
                    _mm_storeu_si128(hu[16..].as_mut_ptr().cast(), tail);
                    for (y, row) in out.iter_mut().enumerate() {
                        let v = _mm_loadu_si128(hu[2 * y..].as_ptr().cast());
                        _mm_storeu_si128(row.as_mut_ptr().cast(), v);
                    }
                }
            }
        }
    }
}
