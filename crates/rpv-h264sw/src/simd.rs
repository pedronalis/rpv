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

    /// Unsigned 8 sample load.
    macro_rules! ld8 {
        ($s:expr) => {{
            let s: &[u16] = &$s[..8];
            // SAFETY: `s` holds the 8 samples (16 bytes) read.
            unsafe { _mm_loadu_si128(s.as_ptr().cast()) }
        }};
    }

    macro_rules! st8 {
        ($d:expr, $v:expr) => {{
            let d: &mut [u16] = &mut $d[..8];
            // SAFETY: `d` holds the 8 samples (16 bytes) written.
            unsafe { _mm_storeu_si128(d.as_mut_ptr().cast(), $v) }
        }};
    }

    macro_rules! ld16 {
        ($s:expr) => {{
            let s: &[u16] = &$s[..16];
            // SAFETY: `s` holds the 16 samples (32 bytes) read.
            unsafe { _mm256_loadu_si256(s.as_ptr().cast()) }
        }};
    }

    macro_rules! st16 {
        ($d:expr, $v:expr) => {{
            let d: &mut [u16] = &mut $d[..16];
            // SAFETY: `d` holds the 16 samples (32 bytes) written.
            unsafe { _mm256_storeu_si256(d.as_mut_ptr().cast(), $v) }
        }};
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
        for b in lo..=hi {
            let at = 8 * (b - lo);
            let mut rows = [_mm256_setzero_si256(); 8];
            for (k, v) in rows.iter_mut().enumerate() {
                *v = _mm256_set_m128i(
                    ld8!(window[(k + 8) * stride + at..]),
                    ld8!(window[k * stride + at..]),
                );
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
        for b in lo..=hi {
            let at = 8 * (b - lo);
            let t = transpose!(*<&[__m256i; 8]>::try_from(&c[at..][..8]).unwrap());
            for (k, v) in t.iter().enumerate() {
                st8!(window[k * stride + at..], _mm256_castsi256_si128(*v));
                st8!(
                    window[(k + 8) * stride + at..],
                    _mm256_extracti128_si256::<1>(*v)
                );
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) fn luma_horizontal(plane: &mut [u16], stride: usize, y: usize, x0: usize, e: &Edge) {
        let window = &mut plane[(y - 4) * stride + x0..][..7 * stride + 16];
        let mut r = [_mm256_setzero_si256(); 8];
        for (i, v) in r.iter_mut().enumerate() {
            *v = ld16!(window[i * stride..]);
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
            for (i, v) in r[1..7].iter().enumerate() {
                st16!(window[(i + 1) * stride..], *v);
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
        let mut c = [_mm256_setzero_si256(); 16];
        for b in lo..2 {
            let at = 8 * (b - lo);
            let mut rows = [_mm256_setzero_si256(); 8];
            for (k, v) in rows.iter_mut().enumerate() {
                *v = _mm256_set_m128i(ld8!(cr[k * stride + at..]), ld8!(cb[k * stride + at..]));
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
        for b in lo..2 {
            let at = 8 * (b - lo);
            let t = transpose!(*<&[__m256i; 8]>::try_from(&c[8 * b..][..8]).unwrap());
            for (k, v) in t.iter().enumerate() {
                st8!(cb[k * stride + at..], _mm256_castsi256_si128(*v));
                st8!(cr[k * stride + at..], _mm256_extracti128_si256::<1>(*v));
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
        let mut r = [_mm256_setzero_si256(); 8];
        for (i, v) in r.iter_mut().enumerate() {
            *v = _mm256_set_m128i(ld8!(cr[i * stride..]), ld8!(cb[i * stride..]));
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
            for (i, v) in r[3..5].iter().enumerate() {
                st8!(cb[(i + 3) * stride..], _mm256_castsi256_si128(*v));
                st8!(cr[(i + 3) * stride..], _mm256_extracti128_si256::<1>(*v));
            }
        }
    }
}
