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
            pic.rows(p, ch, (x0 as usize, w + 1), y0, h + 1, &mut rows);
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
            pic.rows(plane, pic.height, (xs as usize, TILE_W), ys, th, &mut rows);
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
                residual::put4(d, pred, dst, stride, max);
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
            let e1 = _mm256_sub_epi32(
                _mm256_sub_epi32(_mm256_sub_epi32($x[5], $x[3]), $x[7]),
                h7,
            );
            let e2 = _mm256_sub_epi32($x[0], $x[4]);
            let e3 = _mm256_sub_epi32(
                _mm256_sub_epi32(_mm256_add_epi32($x[1], $x[7]), $x[3]),
                h3,
            );
            let e4 = _mm256_sub_epi32(h2, $x[6]);
            let e5 = _mm256_add_epi32(
                _mm256_add_epi32(_mm256_sub_epi32($x[7], $x[1]), $x[5]),
                h5,
            );
            let e6 = _mm256_add_epi32($x[2], h6);
            let e7 = _mm256_add_epi32(
                _mm256_add_epi32(_mm256_add_epi32($x[3], $x[5]), $x[1]),
                h1,
            );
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
                        _mm_storel_epi64(d[3 * row..].as_mut_ptr().cast(), _mm_unpackhi_epi64(hi, hi));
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
                    assert_eq!(g, want[y][x], "{W} depth {depth} case {case} at {x},{y} d {d:?}");
                    assert_eq!(i, want[y][x], "{W} in place depth {depth} case {case} at {x},{y}");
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
}
