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

/// `crate::mc::luma_block_impl`, with the 16 and 8 sample wide partitions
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
    if avx2() && (w == 16 || w == 8) && h <= 16 && h.is_multiple_of(2) {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        return unsafe { luma::block(pic, plane, x, y, mv, w, h, out) };
    }
    crate::mc::luma_block_impl(pic, plane, x, y, mv, w, h, out)
}

/// `crate::mc::chroma_block_impl`, with the 8 and 4 sample wide partitions through the AVX2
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
    if avx2() && h <= 16 && ((w == 8 && h.is_multiple_of(2)) || (w == 4 && h.is_multiple_of(4))) {
        // SAFETY: avx2() confirmed that this processor executes AVX2.
        return unsafe { chroma::block(pic, comp, x, y, mv, w, h, out) };
    }
    crate::mc::chroma_block_impl(pic, comp, x, y, mv, w, h, out)
}

/// The chroma interpolation (equation 8-270) in sixteen 16-bit lanes: two output rows of an 8
/// wide partition, or four of a 4 wide one, per vector. The weights sum to 64 and samples have
/// at most 10 bits, so the weighted sum and its rounding fit 16 bits unsigned.
#[cfg(target_arch = "x86_64")]
mod chroma {
    use crate::mc::{RefPic, TILE, TILE_W};
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld8(s: &[u16]) -> __m128i {
        let s = &s[..8];
        // SAFETY: `s` holds the 8 samples (16 bytes) read.
        unsafe { _mm_loadu_si128(s.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld4(s: &[u16]) -> __m128i {
        let s = &s[..4];
        // SAFETY: `s` holds the 4 samples (8 bytes) read.
        unsafe { _mm_loadl_epi64(s.as_ptr().cast()) }
    }

    /// Output vector `v` of window row offset `r` from column `k`.
    macro_rules! at {
        ($w:expr, $rows:expr, $v:expr, $r:expr, $k:expr) => {
            if $w == 8 {
                _mm256_set_m128i(
                    ld8(&$rows[2 * $v + 1 + $r][$k..]),
                    ld8(&$rows[2 * $v + $r][$k..]),
                )
            } else {
                let row = |i: usize| ld4(&$rows[4 * $v + i + $r][$k..]);
                _mm256_set_m128i(
                    _mm_unpacklo_epi64(row(2), row(3)),
                    _mm_unpacklo_epi64(row(0), row(1)),
                )
            }
        };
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
        // Rows of w + 1 samples from column x0: the picture's own rows when it has them,
        // otherwise the edge-replicated window.
        let scratch;
        let mut rows: [&[u16]; TILE] = [&[]; TILE];
        if x0 >= 0 && x0 as usize + w < cw {
            let x0 = x0 as usize;
            for (i, r) in rows.iter_mut().enumerate().take(h + 1) {
                let y = (y0 + i as i32).clamp(0, ch as i32 - 1) as usize;
                *r = &pic.row(p, y)[x0..=x0 + w];
            }
        } else {
            let mut tile = [[0u16; TILE_W]; TILE];
            pic.window(p, (cw, ch), x0, y0, w + 1, h + 1, &mut tile);
            scratch = tile;
            for (r, s) in rows.iter_mut().zip(&scratch) {
                *r = s;
            }
        }
        if w == 8 {
            filter::<8>(&rows, h, weights, out);
        } else {
            filter::<4>(&rows, h, weights, out);
        }
    }

    #[target_feature(enable = "avx2")]
    fn filter<const W: usize>(rows: &[&[u16]; TILE], h: usize, weights: [i32; 4], out: &mut [u16]) {
        let [wa, wb, wc, wd] = weights.map(|w| _mm256_set1_epi16(w as i16));
        let round = _mm256_set1_epi16(32);
        for (v, d) in out[..W * h].as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let s = _mm256_add_epi16(
                _mm256_add_epi16(
                    _mm256_mullo_epi16(at!(W, rows, v, 0, 0), wa),
                    _mm256_mullo_epi16(at!(W, rows, v, 0, 1), wb),
                ),
                _mm256_add_epi16(
                    _mm256_mullo_epi16(at!(W, rows, v, 1, 0), wc),
                    _mm256_mullo_epi16(at!(W, rows, v, 1, 1), wd),
                ),
            );
            // SAFETY: `d` holds the 16 samples (32 bytes) written.
            unsafe {
                _mm256_storeu_si256(
                    d.as_mut_ptr().cast(),
                    _mm256_srli_epi16::<6>(_mm256_add_epi16(s, round)),
                )
            }
        }
    }
}

/// The luma interpolation of Table 8-12 in sixteen 16-bit lanes: one output row of a 16 wide
/// partition, or two rows of an 8 wide one, per vector. The six-tap sums wrap in 16 bits, which
/// is exact once offset: for samples of at most 10 bits a sum lies in [-10230, 42966].
#[cfg(target_arch = "x86_64")]
mod luma {
    use crate::mc::{RefPic, TILE, TILE_W};
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld16(s: &[u16]) -> __m256i {
        let s = &s[..16];
        // SAFETY: `s` holds the 16 samples (32 bytes) read.
        unsafe { _mm256_loadu_si256(s.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn ld8x2(lo: &[u16], hi: &[u16]) -> __m256i {
        let (lo, hi) = (&lo[..8], &hi[..8]);
        // SAFETY: each slice holds the 8 samples (16 bytes) read from it.
        unsafe { _mm256_loadu2_m128i(hi.as_ptr().cast(), lo.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    fn st16(d: &mut [u16], v: __m256i) {
        let d = &mut d[..16];
        // SAFETY: `d` holds the 16 samples (32 bytes) written.
        unsafe { _mm256_storeu_si256(d.as_mut_ptr().cast(), v) }
    }

    /// Output vector `v` of window row offset `r` from column `k`; a macro so that it always
    /// inlines (`#[inline(always)]` does not combine with `#[target_feature]`).
    macro_rules! at {
        ($w:expr, $rows:expr, $v:expr, $r:expr, $k:expr) => {
            if $w == 16 {
                ld16(&$rows[$v + $r][$k..])
            } else {
                ld8x2(&$rows[2 * $v + $r][$k..], &$rows[2 * $v + 1 + $r][$k..])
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

    /// The six-tap along window row offset `r`, from column 0.
    macro_rules! hpass {
        ($w:expr, $rows:expr, $v:expr, $r:expr) => {
            tap(
                at!($w, $rows, $v, $r, 0),
                at!($w, $rows, $v, $r, 1),
                at!($w, $rows, $v, $r, 2),
                at!($w, $rows, $v, $r, 3),
                at!($w, $rows, $v, $r, 4),
                at!($w, $rows, $v, $r, 5),
            )
        };
    }

    /// The six-tap down column `k`, from window row offset 0.
    macro_rules! vpass {
        ($w:expr, $rows:expr, $v:expr, $k:expr) => {
            tap(
                at!($w, $rows, $v, 0, $k),
                at!($w, $rows, $v, 1, $k),
                at!($w, $rows, $v, 2, $k),
                at!($w, $rows, $v, 3, $k),
                at!($w, $rows, $v, 4, $k),
                at!($w, $rows, $v, 5, $k),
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
            at!(W, sums, v, 0, 0),
            at!(W, sums, v, 1, 0),
            at!(W, sums, v, 2, 0),
        );
        let (s3, s4, s5) = (
            at!(W, sums, v, 3, 0),
            at!(W, sums, v, 4, 0),
            at!(W, sums, v, 5, 0),
        );
        // Pairs of i16 coefficients, the first in the low half.
        let c01 = _mm256_set1_epi32((-5i32 << 16) | 1);
        let c23 = _mm256_set1_epi32((20 << 16) | 20);
        let c45 = _mm256_set1_epi32((1 << 16) | (-5i32 & 0xffff));
        // The taps sum to 32: the bias adds 32 * BIAS, and the rounding 512.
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
        // Both unpack and pack work within 128-bit lanes, so the sample order comes back.
        let j = _mm256_packs_epi32(lo, hi);
        _mm256_min_epi16(_mm256_max_epi16(j, _mm256_setzero_si256()), max)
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
        // Rows of TILE_W samples from column xs: the picture's own rows when it has them,
        // otherwise the edge-replicated window.
        let scratch;
        let mut rows: [&[u16]; TILE] = [&[]; TILE];
        if xs >= 0 && xs as usize + TILE_W <= pic.width {
            let xs = xs as usize;
            for (i, r) in rows.iter_mut().enumerate().take(th) {
                let y = (ys + i as i32).clamp(0, pic.height as i32 - 1) as usize;
                *r = &pic.row(plane, y)[xs..xs + TILE_W];
            }
        } else {
            let mut tile = [[0u16; TILE_W]; TILE];
            pic.window(plane, (pic.width, pic.height), xs, ys, tw, th, &mut tile);
            scratch = tile;
            for (r, s) in rows.iter_mut().zip(&scratch) {
                *r = s;
            }
        }
        if w == 16 {
            filter::<16>(&rows, h, fx, fy, pic.sample_max(), out);
        } else {
            filter::<8>(&rows, h, fx, fy, pic.sample_max(), out);
        }
    }

    #[target_feature(enable = "avx2")]
    fn filter<const W: usize>(
        rows: &[&[u16]; TILE],
        h: usize,
        fx: i32,
        fy: i32,
        max: i32,
        out: &mut [u16],
    ) {
        let n = W * h / 16;
        let max = _mm256_set1_epi16(max as i16);
        let (qx, qy) = (2 + usize::from(fx == 3), 2 + usize::from(fy == 3));
        let out = &mut out[..16 * n];
        let fx2 = fx == 2;
        if (fx2 || fy == 2) && fx != 0 && fy != 0 {
            // Horizontal sums of every window row, biased into i16, for the centre sample j.
            let mut sums = [[0u16; 16]; TILE];
            for (i, s) in sums.iter_mut().enumerate().take(h + 5) {
                let raw = hpass!(16, rows, i, 0);
                st16(s, _mm256_sub_epi16(raw, _mm256_set1_epi16(BIAS)));
            }
            let mut srows: [&[u16]; TILE] = [&[]; TILE];
            for (r, s) in srows.iter_mut().zip(&sums) {
                *r = s;
            }
            for v in 0..n {
                let j = jpass::<W>(&srows, v, max);
                let d = if fx2 && fy == 2 {
                    j
                } else if fx2 {
                    let b = _mm256_add_epi16(at!(W, &srows, v, qy, 0), _mm256_set1_epi16(BIAS));
                    avg(half(b, max), j)
                } else {
                    avg(half(vpass!(W, rows, v, qx), max), j)
                };
                st16(&mut out[16 * v..], d);
            }
            return;
        }
        for v in 0..n {
            let d = match (fx, fy) {
                (0, 0) => at!(W, rows, v, 0, 0),
                (_, 0) => {
                    let b = half(hpass!(W, rows, v, 0), max);
                    if fx2 {
                        b
                    } else {
                        avg(b, at!(W, rows, v, 0, qx))
                    }
                }
                (0, _) => {
                    let b = half(vpass!(W, rows, v, 0), max);
                    if fy == 2 {
                        b
                    } else {
                        avg(b, at!(W, rows, v, qy, 0))
                    }
                }
                _ => avg(
                    half(hpass!(W, rows, v, qy), max),
                    half(vpass!(W, rows, v, qx), max),
                ),
            };
            st16(&mut out[16 * v..], d);
        }
    }
}
