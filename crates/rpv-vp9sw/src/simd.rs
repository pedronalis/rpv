#![allow(unsafe_code)]
//! Runtime-dispatched AVX2 kernels for `rpv-vp9sw`.
//!
//! Every kernel matches the portable scalar implementation bit for bit and can be
//! disabled at runtime with `RPV_VP9_SIMD=0`.

use std::sync::OnceLock;

/// Returns whether AVX2 kernels are enabled for this process.
#[inline]
pub fn avx2_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("RPV_VP9_SIMD").is_some_and(|v| v == "0") {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!("avx2")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    })
}

#[inline]
fn round2_i32(x: i32, n: u32) -> i32 {
    (x + (1 << (n - 1))) >> n
}

#[cfg(test)]
#[inline]
fn round2_i64(x: i64, n: u32) -> i32 {
    ((x + (1i64 << (n - 1))) >> n) as i32
}

/// Horizontal 8-tap subpel filter storing `i32` intermediate samples.
///
/// Requires `src.len() >= dst.len() + 7`.
#[inline]
pub(crate) fn mc_filter_h(src: &[u16], dst: &mut [i32], filter: &[i16; 8], max: i32) {
    assert!(src.len() >= dst.len() + 7);
    #[cfg(target_arch = "x86_64")]
    if dst.len() >= 8 && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `src.len() >= dst.len() + 7`.
        unsafe {
            mc_filter_h_i32_avx2(src, dst, filter, max);
        }
        return;
    }
    mc_filter_h_scalar(src, dst, filter, max);
}

fn mc_filter_h_scalar(src: &[u16], dst: &mut [i32], filter: &[i16; 8], max: i32) {
    for c in 0..dst.len() {
        let s = &src[c..c + 8];
        let mut sum = 0i32;
        for t in 0..8 {
            sum += i32::from(filter[t]) * i32::from(s[t]);
        }
        dst[c] = round2_i32(sum, 7).clamp(0, max);
    }
}

/// Horizontal 8-tap subpel filter storing clamped `u16` output samples directly.
///
/// Requires `src.len() >= dst.len() + 7`.
#[inline]
pub(crate) fn mc_filter_h_u16(src: &[u16], dst: &mut [u16], filter: &[i16; 8], max: i32) {
    assert!(src.len() >= dst.len() + 7);
    #[cfg(target_arch = "x86_64")]
    if dst.len() >= 8 && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `src.len() >= dst.len() + 7`.
        unsafe {
            mc_filter_h_u16_avx2(src, dst, filter, max);
        }
        return;
    }
    mc_filter_h_u16_scalar(src, dst, filter, max);
}

fn mc_filter_h_u16_scalar(src: &[u16], dst: &mut [u16], filter: &[i16; 8], max: i32) {
    for c in 0..dst.len() {
        let s = &src[c..c + 8];
        let mut sum = 0i32;
        for t in 0..8 {
            sum += i32::from(filter[t]) * i32::from(s[t]);
        }
        dst[c] = round2_i32(sum, 7).clamp(0, max) as u16;
    }
}

/// Vertical 8-tap subpel filter reading `i32` scratch rows of stride `w`.
///
/// Requires `scratch.len() >= (h + 7) * w` and `out.len() >= h * w`.
#[inline]
pub(crate) fn mc_filter_v(
    scratch: &[i32],
    w: usize,
    h: usize,
    fy: &[i16; 8],
    out: &mut [u16],
    max: i32,
) {
    assert!(scratch.len() >= (h + 7) * w);
    assert!(out.len() >= h * w);
    #[cfg(target_arch = "x86_64")]
    if w >= 8 && avx2_enabled() {
        // SAFETY: AVX2 availability verified and slice lengths asserted above.
        unsafe {
            mc_filter_v_avx2(scratch, w, h, fy, out, max);
        }
        return;
    }
    mc_filter_v_scalar(scratch, w, h, fy, out, max);
}

fn mc_filter_v_scalar(
    scratch: &[i32],
    w: usize,
    h: usize,
    fy: &[i16; 8],
    out: &mut [u16],
    max: i32,
) {
    let mut acc = [0i32; 64];
    for r in 0..h {
        acc[..w].fill(0);
        for (t, &fv) in fy.iter().enumerate() {
            let fv = i32::from(fv);
            if fv == 0 {
                continue;
            }
            let rt = &scratch[(r + t) * w..(r + t) * w + w];
            for c in 0..w {
                acc[c] += fv * rt[c];
            }
        }
        for c in 0..w {
            out[r * w + c] = round2_i32(acc[c], 7).clamp(0, max) as u16;
        }
    }
}

/// Compound inter averaging: `dst[i] = (dst[i] + other[i] + 1) >> 1`.
#[inline]
pub(crate) fn average(dst: &mut [u16], other: &[u16], len: usize) {
    assert!(dst.len() >= len && other.len() >= len);
    #[cfg(target_arch = "x86_64")]
    if len >= 16 && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `dst`/`other` lengths asserted.
        unsafe {
            average_avx2(&mut dst[..len], &other[..len]);
        }
        return;
    }
    for i in 0..len {
        dst[i] = ((i32::from(dst[i]) + i32::from(other[i]) + 1) >> 1) as u16;
    }
}

/// Adds a constant 2D DC-only transform output to an `n0 x n0` block.
#[inline]
pub(crate) fn add_block_dc(dst: &mut [u16], stride: usize, n0: usize, dc_val: i32, max: i32) {
    let interior = n0 > 0 && dst.len() >= (n0 - 1) * stride + n0;
    #[cfg(target_arch = "x86_64")]
    if interior && n0 >= 8 && (-16384..=16384).contains(&dc_val) && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `dst.len() >= (n0 - 1) * stride + n0`.
        unsafe {
            add_block_dc_avx2(dst, stride, n0, dc_val as i16, max as i16);
        }
        return;
    }
    if interior {
        for row in 0..n0 {
            let line = &mut dst[row * stride..row * stride + n0];
            for d in line.iter_mut() {
                *d = (i32::from(*d) + dc_val).clamp(0, max) as u16;
            }
        }
    } else {
        for row in 0..n0 {
            for col in 0..n0 {
                let p = row * stride + col;
                if p < dst.len() {
                    dst[p] = (i32::from(dst[p]) + dc_val).clamp(0, max) as u16;
                }
            }
        }
    }
}

/// Adds an `n0 x n0` `i32` residual buffer onto `u16` frame samples, clamped to `[0, max]`.
#[inline]
pub(crate) fn add_residual(dst: &mut [u16], stride: usize, tmp: &[i32], n0: usize, max: i32) {
    let interior = n0 > 0 && dst.len() >= (n0 - 1) * stride + n0 && tmp.len() >= n0 * n0;
    #[cfg(target_arch = "x86_64")]
    if interior && n0 >= 8 && avx2_enabled() {
        // SAFETY: AVX2 availability verified and buffer bounds checked above.
        unsafe {
            add_residual_avx2(dst, stride, tmp, n0, max);
        }
        return;
    }
    if interior {
        for row in 0..n0 {
            let line = &mut dst[row * stride..row * stride + n0];
            let src = &tmp[row * n0..row * n0 + n0];
            for (d, &c) in line.iter_mut().zip(src) {
                *d = (i32::from(*d) + c).clamp(0, max) as u16;
            }
        }
    } else {
        for row in 0..n0 {
            for col in 0..n0 {
                let p = row * stride + col;
                if p < dst.len() {
                    dst[p] = (i32::from(dst[p]) + tmp[row * n0 + col]).clamp(0, max) as u16;
                }
            }
        }
    }
}

/// Runs `n0 / 8` 8-column batches of 1D inverse transform followed by right shift (`shift > 0`).
///
/// `kind`: `0 = DCT`, `1 = ADST`. Only called for `n0 in [8, 16, 32]`.
#[inline]
pub(crate) fn col_inv_shift(buf: &mut [i32], n: u32, kind: u8, shift: Option<u32>) -> bool {
    let n0 = 1usize << n;
    assert!(matches!(n0, 8 | 16 | 32));
    assert!(buf.len() >= n0 * n0);
    #[cfg(target_arch = "x86_64")]
    if n0 >= 8 && (kind == 0 || matches!(n, 3 | 4)) && buf.len() >= n0 * n0 && avx2_enabled() {
        // SAFETY: AVX2 availability, transform kind/size, and `buf.len() >= n0 * n0` are verified.
        unsafe {
            col_inv_shift_avx2(&mut buf[..n0 * n0], n, kind, shift);
        }
        return true;
    }
    false
}

/// Packs 16-bit plane samples (8-bit `0..=255` or LE 16-bit) into packed output plane bytes.
#[inline]
pub(crate) fn pack_plane_row(src: &[u16], dst: &mut [u8], bytes: usize) {
    rpv_core::simd::pack_plane_row_with_simd(src, dst, bytes, avx2_enabled());
}

/// Returns `true` if AVX2 handled the horizontal loop-filter batch.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn filter_h_batch(
    plane: &mut [u16],
    stride: usize,
    idx: &[usize; 16],
    px: usize,
    count: usize,
    size: u8,
    shift: u8,
    limit: i32,
    blimit: i32,
    thresh: i32,
    max: i32,
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if count >= 8 && px + count <= stride && avx2_enabled() {
        let max_row = idx.iter().copied().max().unwrap_or(0);
        let needed = max_row
            .checked_mul(stride)
            .and_then(|off| off.checked_add(px))
            .and_then(|off| off.checked_add(count));
        if needed.is_some_and(|n| plane.len() >= n) {
            // SAFETY: AVX2 availability verified and `plane.len()` covers `max_row * stride + px + count`.
            unsafe {
                filter_h_batch_avx2(
                    plane, stride, idx, px, count, size, shift, limit, blimit, thresh, max,
                );
            }
            return true;
        }
    }
    false
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn pack_pair(f: &[i16; 8], idx: usize) -> __m256i {
        let v = (f[idx] as u16 as u32) | ((f[idx + 1] as u16 as u32) << 16);
        _mm256_set1_epi32(v as i32)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn load_pair_256(a: *const u16, b: *const u16) -> __m256i {
        // SAFETY: Caller guarantees `a` and `b` are valid for 8 `u16` reads under AVX2.
        unsafe {
            let va = _mm_loadu_si128(a as *const __m128i);
            let vb = _mm_loadu_si128(b as *const __m128i);
            let lo = _mm_unpacklo_epi16(va, vb);
            let hi = _mm_unpackhi_epi16(va, vb);
            _mm256_set_m128i(hi, lo)
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn mc_filter_h_i32_avx2(
        src: &[u16],
        dst: &mut [i32],
        filter: &[i16; 8],
        max: i32,
    ) {
        let len = dst.len();
        let sp = src.as_ptr();
        let dp = dst.as_mut_ptr();
        let mut c = 0usize;
        // SAFETY: Caller verified AVX2, `src.len() >= len + 7`, and `dst.len() == len`.
        unsafe {
            let f01 = pack_pair(filter, 0);
            let f23 = pack_pair(filter, 2);
            let f45 = pack_pair(filter, 4);
            let f67 = pack_pair(filter, 6);
            let bias = _mm256_set1_epi32(64);
            let zero = _mm256_setzero_si256();
            let vmax = _mm256_set1_epi32(max);
            while c + 8 <= len {
                let p01 = load_pair_256(sp.add(c), sp.add(c + 1));
                let p23 = load_pair_256(sp.add(c + 2), sp.add(c + 3));
                let p45 = load_pair_256(sp.add(c + 4), sp.add(c + 5));
                let p67 = load_pair_256(sp.add(c + 6), sp.add(c + 7));
                let s01 = _mm256_madd_epi16(p01, f01);
                let s23 = _mm256_madd_epi16(p23, f23);
                let s45 = _mm256_madd_epi16(p45, f45);
                let s67 = _mm256_madd_epi16(p67, f67);
                let sum = _mm256_add_epi32(_mm256_add_epi32(s01, s23), _mm256_add_epi32(s45, s67));
                let shifted = _mm256_srai_epi32::<7>(_mm256_add_epi32(sum, bias));
                let clamped = _mm256_min_epi32(_mm256_max_epi32(shifted, zero), vmax);
                _mm256_storeu_si256(dp.add(c) as *mut __m256i, clamped);
                c += 8;
            }
        }
        if c < len {
            super::mc_filter_h_scalar(&src[c..], &mut dst[c..], filter, max);
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn mc_filter_h_u16_avx2(
        src: &[u16],
        dst: &mut [u16],
        filter: &[i16; 8],
        max: i32,
    ) {
        let len = dst.len();
        let sp = src.as_ptr();
        let dp = dst.as_mut_ptr();
        let mut c = 0usize;
        // SAFETY: Caller verified AVX2, `src.len() >= len + 7`, and `dst.len() == len`.
        unsafe {
            let f01 = pack_pair(filter, 0);
            let f23 = pack_pair(filter, 2);
            let f45 = pack_pair(filter, 4);
            let f67 = pack_pair(filter, 6);
            let bias = _mm256_set1_epi32(64);
            let zero = _mm256_setzero_si256();
            let vmax = _mm256_set1_epi32(max);
            while c + 8 <= len {
                let p01 = load_pair_256(sp.add(c), sp.add(c + 1));
                let p23 = load_pair_256(sp.add(c + 2), sp.add(c + 3));
                let p45 = load_pair_256(sp.add(c + 4), sp.add(c + 5));
                let p67 = load_pair_256(sp.add(c + 6), sp.add(c + 7));
                let s01 = _mm256_madd_epi16(p01, f01);
                let s23 = _mm256_madd_epi16(p23, f23);
                let s45 = _mm256_madd_epi16(p45, f45);
                let s67 = _mm256_madd_epi16(p67, f67);
                let sum = _mm256_add_epi32(_mm256_add_epi32(s01, s23), _mm256_add_epi32(s45, s67));
                let shifted = _mm256_srai_epi32::<7>(_mm256_add_epi32(sum, bias));
                let clamped = _mm256_min_epi32(_mm256_max_epi32(shifted, zero), vmax);
                let lo = _mm256_castsi256_si128(clamped);
                let hi = _mm256_extracti128_si256::<1>(clamped);
                let packed = _mm_packus_epi32(lo, hi);
                _mm_storeu_si128(dp.add(c) as *mut __m128i, packed);
                c += 8;
            }
        }
        if c < len {
            super::mc_filter_h_u16_scalar(&src[c..], &mut dst[c..], filter, max);
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn mc_filter_v_avx2(
        scratch: &[i32],
        w: usize,
        h: usize,
        fy: &[i16; 8],
        out: &mut [u16],
        max: i32,
    ) {
        let mut active_taps = [0usize; 8];
        let mut n_taps = 0usize;
        // SAFETY: Caller verified AVX2, `scratch.len() >= (h + 7) * w`, and `out.len() >= h * w`.
        unsafe {
            let mut active_vals = [_mm256_setzero_si256(); 8];
            for (t, &fv) in fy.iter().enumerate() {
                if fv != 0 {
                    active_taps[n_taps] = t;
                    active_vals[n_taps] = _mm256_set1_epi32(i32::from(fv));
                    n_taps += 1;
                }
            }
            let bias = _mm256_set1_epi32(64);
            let zero = _mm256_setzero_si256();
            let vmax = _mm256_set1_epi32(max);
            let sp = scratch.as_ptr();
            let op = out.as_mut_ptr();
            for r in 0..h {
                let mut c = 0usize;
                while c + 8 <= w {
                    let mut acc = bias;
                    for k in 0..n_taps {
                        let v = _mm256_loadu_si256(
                            sp.add((r + active_taps[k]) * w + c) as *const __m256i
                        );
                        acc = _mm256_add_epi32(acc, _mm256_mullo_epi32(v, active_vals[k]));
                    }
                    let shifted = _mm256_srai_epi32::<7>(acc);
                    let clamped = _mm256_min_epi32(_mm256_max_epi32(shifted, zero), vmax);
                    let lo = _mm256_castsi256_si128(clamped);
                    let hi = _mm256_extracti128_si256::<1>(clamped);
                    _mm_storeu_si128(op.add(r * w + c) as *mut __m128i, _mm_packus_epi32(lo, hi));
                    c += 8;
                }
                if c < w {
                    for cc in c..w {
                        let mut sum = 0i32;
                        for (t, &fv) in fy.iter().enumerate() {
                            if fv != 0 {
                                sum += i32::from(fv) * scratch[(r + t) * w + cc];
                            }
                        }
                        out[r * w + cc] = ((sum + 64) >> 7).clamp(0, max) as u16;
                    }
                }
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn average_avx2(dst: &mut [u16], other: &[u16]) {
        let len = dst.len();
        let dp = dst.as_mut_ptr();
        let op = other.as_ptr();
        let mut i = 0usize;
        // SAFETY: Caller verified AVX2 and `dst.len() == other.len()`.
        unsafe {
            while i + 16 <= len {
                let a = _mm256_loadu_si256(dp.add(i) as *const __m256i);
                let b = _mm256_loadu_si256(op.add(i) as *const __m256i);
                _mm256_storeu_si256(dp.add(i) as *mut __m256i, _mm256_avg_epu16(a, b));
                i += 16;
            }
        }
        while i < len {
            dst[i] = ((i32::from(dst[i]) + i32::from(other[i]) + 1) >> 1) as u16;
            i += 1;
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn add_block_dc_avx2(
        dst: &mut [u16],
        stride: usize,
        n0: usize,
        dc_val: i16,
        max: i16,
    ) {
        let dp = dst.as_mut_ptr();
        // SAFETY: Caller verified AVX2 and `dst` covers `n0` rows of `n0` elements at `stride`.
        unsafe {
            if n0 >= 16 {
                let vdc = _mm256_set1_epi16(dc_val);
                let zero = _mm256_setzero_si256();
                let vmax = _mm256_set1_epi16(max);
                for row in 0..n0 {
                    let row_ptr = dp.add(row * stride);
                    let mut col = 0usize;
                    while col + 16 <= n0 {
                        let v = _mm256_loadu_si256(row_ptr.add(col) as *const __m256i);
                        let s = _mm256_add_epi16(v, vdc);
                        let c = _mm256_min_epi16(_mm256_max_epi16(s, zero), vmax);
                        _mm256_storeu_si256(row_ptr.add(col) as *mut __m256i, c);
                        col += 16;
                    }
                }
            } else {
                let vdc = _mm_set1_epi16(dc_val);
                let zero = _mm_setzero_si128();
                let vmax = _mm_set1_epi16(max);
                for row in 0..n0 {
                    let row_ptr = dp.add(row * stride);
                    let v = _mm_loadu_si128(row_ptr as *const __m128i);
                    let s = _mm_add_epi16(v, vdc);
                    let c = _mm_min_epi16(_mm_max_epi16(s, zero), vmax);
                    _mm_storeu_si128(row_ptr as *mut __m128i, c);
                }
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn add_residual_avx2(
        dst: &mut [u16],
        stride: usize,
        tmp: &[i32],
        n0: usize,
        max: i32,
    ) {
        let dp = dst.as_mut_ptr();
        let tp = tmp.as_ptr();
        // SAFETY: Caller verified AVX2, `dst` covers `n0` rows at `stride`, and `tmp.len() >= n0 * n0`.
        unsafe {
            let zero = _mm256_setzero_si256();
            let vmax = _mm256_set1_epi32(max);
            for row in 0..n0 {
                let row_dst = dp.add(row * stride);
                let row_tmp = tp.add(row * n0);
                let mut col = 0usize;
                while col + 8 <= n0 {
                    let d16 = _mm_loadu_si128(row_dst.add(col) as *const __m128i);
                    let d32 = _mm256_cvtepu16_epi32(d16);
                    let r32 = _mm256_loadu_si256(row_tmp.add(col) as *const __m256i);
                    let sum = _mm256_add_epi32(d32, r32);
                    let clamped = _mm256_min_epi32(_mm256_max_epi32(sum, zero), vmax);
                    let lo = _mm256_castsi256_si128(clamped);
                    let hi = _mm256_extracti128_si256::<1>(clamped);
                    _mm_storeu_si128(row_dst.add(col) as *mut __m128i, _mm_packus_epi32(lo, hi));
                    col += 8;
                }
            }
        }
    }

    // ---- Inverse transform 8-column AVX2 kernels (bit-exact 64-bit butterflies) ----

    const COS64: [i32; 33] = [
        16384, 16364, 16305, 16207, 16069, 15893, 15679, 15426, 15137, 14811, 14449, 14053, 13623,
        13160, 12665, 12140, 11585, 11003, 10394, 9760, 9102, 8423, 7723, 7005, 6270, 5520, 4756,
        3981, 3196, 2404, 1606, 804, 0,
    ];

    const fn make_cos128() -> [i32; 128] {
        let mut t = [0i32; 128];
        let mut a = 0usize;
        while a < 128 {
            t[a] = if a <= 32 {
                COS64[a]
            } else if a <= 64 {
                -COS64[64 - a]
            } else if a <= 96 {
                -COS64[a - 64]
            } else {
                COS64[128 - a]
            };
            a += 1;
        }
        t
    }
    const COS128: [i32; 128] = make_cos128();

    const fn brev_const(n: u32, x: u32) -> usize {
        let mut t = 0u32;
        let mut i = 0;
        while i < n {
            t += ((x >> i) & 1) << (n - 1 - i);
            i += 1;
        }
        t as usize
    }

    const fn make_brev_table() -> [[usize; 32]; 6] {
        let mut t = [[0usize; 32]; 6];
        let mut n = 0usize;
        while n < 6 {
            let mut i = 0usize;
            while i < 32 {
                t[n][i] = brev_const(n as u32, i as u32);
                i += 1;
            }
            n += 1;
        }
        t
    }
    const BREV: [[usize; 32]; 6] = make_brev_table();

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn round2_4x64_14(x: __m256i) -> __m256i {
        let zero = _mm256_setzero_si256();
        let added = _mm256_add_epi64(x, _mm256_set1_epi64x(8192));
        let sign = _mm256_cmpgt_epi64(zero, added);
        _mm256_xor_si256(_mm256_srli_epi64::<14>(_mm256_xor_si256(added, sign)), sign)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn butterfly_8col(t: &mut [__m256i; 32], a: usize, b: usize, angle: i32, flip: bool) {
        // SAFETY: Caller verified AVX2 support and valid indices `a`, `b < 32`.
        unsafe {
            let vc = _mm256_set1_epi64x(i64::from(COS128[(angle & 127) as usize]));
            let vs = _mm256_set1_epi64x(i64::from(COS128[((angle - 32) & 127) as usize]));
            let ta = t[a];
            let tb = t[b];
            let ta_odd = _mm256_srli_epi64::<32>(ta);
            let tb_odd = _mm256_srli_epi64::<32>(tb);

            let x_even = _mm256_sub_epi64(_mm256_mul_epi32(ta, vc), _mm256_mul_epi32(tb, vs));
            let y_even = _mm256_add_epi64(_mm256_mul_epi32(ta, vs), _mm256_mul_epi32(tb, vc));
            let x_odd =
                _mm256_sub_epi64(_mm256_mul_epi32(ta_odd, vc), _mm256_mul_epi32(tb_odd, vs));
            let y_odd =
                _mm256_add_epi64(_mm256_mul_epi32(ta_odd, vs), _mm256_mul_epi32(tb_odd, vc));

            let ra = _mm256_blend_epi32::<0xAA>(
                round2_4x64_14(x_even),
                _mm256_slli_epi64::<32>(round2_4x64_14(x_odd)),
            );
            let rb = _mm256_blend_epi32::<0xAA>(
                round2_4x64_14(y_even),
                _mm256_slli_epi64::<32>(round2_4x64_14(y_odd)),
            );
            if flip {
                t[a] = rb;
                t[b] = ra;
            } else {
                t[a] = ra;
                t[b] = rb;
            }
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn hadamard_8col(t: &mut [__m256i; 32], a: usize, b: usize, flip: bool) {
        let (ai, bi) = if flip { (b, a) } else { (a, b) };
        let x = t[ai];
        let y = t[bi];
        t[ai] = _mm256_add_epi32(x, y);
        t[bi] = _mm256_sub_epi32(x, y);
    }

    #[target_feature(enable = "avx2")]
    unsafe fn dct_core_8col(t: &mut [__m256i; 32], n: u32) {
        let n0 = 1usize << n;
        let n1 = 1usize << (n - 1);
        let n2 = 1usize << (n - 2);
        // SAFETY: Caller verified AVX2 support and `2 <= n <= 5`.
        unsafe {
            if n == 2 {
                butterfly_8col(t, 0, 1, 16, true);
            } else {
                dct_core_8col(t, n - 1);
            }
            for i in 0..n2 {
                let a = n1 + i;
                butterfly_8col(t, a, n0 - 1 - i, 32 - BREV[5][a] as i32, false);
            }
            if n >= 3 {
                let n3 = 1usize << (n - 3);
                for i in 0..n3 {
                    for j in 0..2 {
                        hadamard_8col(t, n1 + 4 * i + 2 * j, n1 + 1 + 4 * i + 2 * j, j == 1);
                    }
                }
            }
            if n == 5 {
                for i in 0..2 {
                    for j in 0..2 {
                        butterfly_8col(
                            t,
                            n0 - n as usize + 3 - n2 * j - 4 * i,
                            n1 + n as usize - 4 + n2 * j + 4 * i,
                            28 - 16 * i as i32 + 56 * j as i32,
                            true,
                        );
                    }
                }
                for i in 0..2 {
                    for j in 0..4 {
                        hadamard_8col(
                            t,
                            n1 + (1usize << (n - 3)) * j + i,
                            n1 + n2 - 5 + (1usize << (n - 3)) * j - i,
                            j & 1 == 1,
                        );
                    }
                }
            }
            if n >= 4 {
                for i in 0..=usize::from(n == 5) {
                    for j in 0..2 {
                        butterfly_8col(
                            t,
                            n0 - n as usize + 2 - i - n2 * j,
                            n1 + n as usize - 3 + i + n2 * j,
                            24 + 48 * j as i32,
                            true,
                        );
                    }
                }
                for i in 0..=(2 * n as usize - 7) {
                    for j in 0..2 {
                        hadamard_8col(t, n1 + n2 * j + i, n1 + n2 - 1 + n2 * j - i, j & 1 == 1);
                    }
                }
            }
            if n >= 3 {
                let n3 = 1usize << (n - 3);
                for i in 0..n3 {
                    butterfly_8col(t, n0 - n3 - 1 - i, n1 + n3 + i, 16, true);
                }
            }
            for i in 0..n1 {
                hadamard_8col(t, i, n0 - 1 - i, false);
            }
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn sb_8col(
        t: &[__m256i; 32],
        s: &mut [(__m256i, __m256i); 16],
        a: usize,
        b: usize,
        angle: i32,
        flip: bool,
    ) {
        let vc = _mm256_set1_epi64x(i64::from(COS128[(angle & 127) as usize]));
        let vs = _mm256_set1_epi64x(i64::from(COS128[((angle - 32) & 127) as usize]));
        let ta = t[a];
        let tb = t[b];
        let ta_odd = _mm256_srli_epi64::<32>(ta);
        let tb_odd = _mm256_srli_epi64::<32>(tb);
        let sa = (
            _mm256_sub_epi64(_mm256_mul_epi32(ta, vc), _mm256_mul_epi32(tb, vs)),
            _mm256_sub_epi64(_mm256_mul_epi32(ta_odd, vc), _mm256_mul_epi32(tb_odd, vs)),
        );
        let sb = (
            _mm256_add_epi64(_mm256_mul_epi32(ta, vs), _mm256_mul_epi32(tb, vc)),
            _mm256_add_epi64(_mm256_mul_epi32(ta_odd, vs), _mm256_mul_epi32(tb_odd, vc)),
        );
        if flip {
            s[a] = sb;
            s[b] = sa;
        } else {
            s[a] = sa;
            s[b] = sb;
        }
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn sh_8col(t: &mut [__m256i; 32], s: &[(__m256i, __m256i); 16], a: usize, b: usize) {
        // SAFETY: Caller verified AVX2 support.
        unsafe {
            let sum_e = _mm256_add_epi64(s[a].0, s[b].0);
            let sum_o = _mm256_add_epi64(s[a].1, s[b].1);
            let dif_e = _mm256_sub_epi64(s[a].0, s[b].0);
            let dif_o = _mm256_sub_epi64(s[a].1, s[b].1);
            t[a] = _mm256_blend_epi32::<0xAA>(
                round2_4x64_14(sum_e),
                _mm256_slli_epi64::<32>(round2_4x64_14(sum_o)),
            );
            t[b] = _mm256_blend_epi32::<0xAA>(
                round2_4x64_14(dif_e),
                _mm256_slli_epi64::<32>(round2_4x64_14(dif_o)),
            );
        }
    }

    #[target_feature(enable = "avx2")]
    unsafe fn adst8_8col(t: &mut [__m256i; 32]) {
        // SAFETY: Caller verified AVX2 support.
        unsafe {
            let mut perm = [_mm256_setzero_si256(); 32];
            for i in 0..4 {
                perm[2 * i] = t[7 - 2 * i];
                perm[2 * i + 1] = t[2 * i];
            }
            let mut s = [(_mm256_setzero_si256(), _mm256_setzero_si256()); 16];
            for i in 0..4 {
                sb_8col(&perm, &mut s, 2 * i, 1 + 2 * i, 30 - 8 * i as i32, true);
            }
            for i in 0..4 {
                sh_8col(&mut perm, &s, i, 4 + i);
            }
            for i in 0..2 {
                sb_8col(&perm, &mut s, 4 + 3 * i, 5 + i, 24 - 16 * i as i32, true);
            }
            for i in 0..2 {
                sh_8col(&mut perm, &s, 4 + i, 6 + i);
            }
            for i in 0..2 {
                hadamard_8col(&mut perm, i, 2 + i, false);
            }
            for i in 0..2 {
                butterfly_8col(&mut perm, 2 + 4 * i, 3 + 4 * i, 16, true);
            }
            for a in 0..2 {
                for b in 0..2 {
                    for c in 0..2 {
                        t[4 * a + 2 * b + c] = perm[4 * (c ^ b) + 2 * (b ^ a) + a];
                    }
                }
            }
            let zero = _mm256_setzero_si256();
            for i in 0..4 {
                t[1 + 2 * i] = _mm256_sub_epi32(zero, t[1 + 2 * i]);
            }
        }
    }

    #[target_feature(enable = "avx2")]
    unsafe fn adst16_8col(t: &mut [__m256i; 32]) {
        // SAFETY: Caller verified AVX2 support.
        unsafe {
            let mut perm = [_mm256_setzero_si256(); 32];
            for i in 0..8 {
                perm[2 * i] = t[15 - 2 * i];
                perm[2 * i + 1] = t[2 * i];
            }
            let mut s = [(_mm256_setzero_si256(), _mm256_setzero_si256()); 16];
            for i in 0..8 {
                sb_8col(&perm, &mut s, 2 * i, 1 + 2 * i, 31 - 4 * i as i32, true);
            }
            for i in 0..8 {
                sh_8col(&mut perm, &s, i, 8 + i);
            }
            for i in 0..4 {
                sb_8col(
                    &perm,
                    &mut s,
                    8 + 2 * i,
                    9 + 2 * i,
                    28 - 16 * i as i32,
                    true,
                );
            }
            for i in 0..4 {
                sh_8col(&mut perm, &s, 8 + i, 12 + i);
            }
            for i in 0..4 {
                hadamard_8col(&mut perm, i, 4 + i, false);
            }
            for i in 0..2 {
                for j in 0..2 {
                    sb_8col(
                        &perm,
                        &mut s,
                        4 + 8 * i + 3 * j,
                        5 + 8 * i + j,
                        24 - 16 * j as i32,
                        true,
                    );
                }
            }
            for i in 0..2 {
                for j in 0..2 {
                    sh_8col(&mut perm, &s, 4 + 8 * j + i, 6 + 8 * j + i);
                }
            }
            for i in 0..2 {
                for j in 0..2 {
                    hadamard_8col(&mut perm, 8 * j + i, 2 + 8 * j + i, false);
                }
            }
            for i in 0..2 {
                for j in 0..2 {
                    butterfly_8col(
                        &mut perm,
                        2 + 4 * j + 8 * i,
                        3 + 4 * j + 8 * i,
                        48 + 64 * ((i ^ j) as i32),
                        false,
                    );
                }
            }
            for a in 0..2 {
                for b in 0..2 {
                    for c in 0..2 {
                        for d in 0..2 {
                            t[8 * a + 4 * b + 2 * c + d] =
                                perm[8 * (d ^ c) + 4 * (c ^ b) + 2 * (b ^ a) + a];
                        }
                    }
                }
            }
            let zero = _mm256_setzero_si256();
            for i in 0..2 {
                for j in 0..2 {
                    let idx = 1 + 12 * j + 2 * i;
                    t[idx] = _mm256_sub_epi32(zero, t[idx]);
                }
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn col_inv_shift_avx2(buf: &mut [i32], n: u32, kind: u8, shift: Option<u32>) {
        let n0 = 1usize << n;
        let ptr = buf.as_mut_ptr();
        let brev = &BREV[n as usize];
        // SAFETY: Caller verified AVX2, `n in 3..=5` (or `kind == 0` with `n in 3..=5`), and `buf.len() >= n0 * n0`.
        unsafe {
            let shift_bias = shift.map(|s| _mm256_set1_epi32(1 << (s - 1)));
            let mut t = [_mm256_setzero_si256(); 32];
            let mut col = 0usize;
            while col + 8 <= n0 {
                if kind == 0 {
                    for i in 0..n0 {
                        t[i] = _mm256_loadu_si256(ptr.add(brev[i] * n0 + col) as *const __m256i);
                    }
                    dct_core_8col(&mut t, n);
                } else {
                    for i in 0..n0 {
                        t[i] = _mm256_loadu_si256(ptr.add(i * n0 + col) as *const __m256i);
                    }
                    if n == 3 {
                        adst8_8col(&mut t);
                    } else {
                        adst16_8col(&mut t);
                    }
                }
                if let (Some(s), Some(b)) = (shift, shift_bias) {
                    for row in 0..n0 {
                        let sum = _mm256_add_epi32(t[row], b);
                        let res = match s {
                            4 => _mm256_srai_epi32::<4>(sum),
                            5 => _mm256_srai_epi32::<5>(sum),
                            _ => _mm256_srai_epi32::<6>(sum),
                        };
                        _mm256_storeu_si256(ptr.add(row * n0 + col) as *mut __m256i, res);
                    }
                } else {
                    for row in 0..n0 {
                        _mm256_storeu_si256(ptr.add(row * n0 + col) as *mut __m256i, t[row]);
                    }
                }
                col += 8;
            }
        }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn filter_h_batch_avx2(
        plane: &mut [u16],
        stride: usize,
        idx: &[usize; 16],
        px: usize,
        count: usize,
        size: u8,
        shift: u8,
        limit: i32,
        blimit: i32,
        thresh: i32,
        max: i32,
    ) {
        let lo = -(1i32 << (7 + shift));
        let hi = (1i32 << (7 + shift)) - 1;
        let mid = 0x80i32 << shift;
        let flat_thresh = 1i32 << shift;

        let ptr = plane.as_mut_ptr();
        let mut c = 0usize;
        // SAFETY: Caller verified AVX2 and all indexed plane rows cover `px + count`.
        unsafe {
            let vlo = _mm256_set1_epi32(lo);
            let vhi = _mm256_set1_epi32(hi);
            let vmid = _mm256_set1_epi32(mid);
            let vlimit = _mm256_set1_epi32(limit);
            let vblimit = _mm256_set1_epi32(blimit);
            let vthresh = _mm256_set1_epi32(thresh);
            let vflat_t = _mm256_set1_epi32(flat_thresh);
            let vmax = _mm256_set1_epi32(max);
            let vzero = _mm256_setzero_si256();
            let all_ones = _mm256_set1_epi32(-1);

            #[target_feature(enable = "avx2")]
            #[inline]
            unsafe fn abs_diff(a: __m256i, b: __m256i) -> __m256i {
                _mm256_abs_epi32(_mm256_sub_epi32(a, b))
            }

            #[target_feature(enable = "avx2")]
            #[inline]
            unsafe fn load_row(base: *const u16, row: usize) -> __m256i {
                // SAFETY: Caller guarantees `base.add(row)` covers 8 valid `u16` samples under AVX2.
                unsafe {
                    let v16 = _mm_loadu_si128(base.add(row) as *const __m128i);
                    _mm256_cvtepu16_epi32(v16)
                }
            }

            #[target_feature(enable = "avx2")]
            #[inline]
            unsafe fn clip_v(v: __m256i, lo: __m256i, hi: __m256i) -> __m256i {
                _mm256_min_epi32(_mm256_max_epi32(v, lo), hi)
            }

            #[target_feature(enable = "avx2")]
            #[inline]
            unsafe fn store_masked(
                base: *mut u16,
                off: usize,
                val: __m256i,
                mask32: __m256i,
                zero: __m256i,
                vmax: __m256i,
            ) {
                // SAFETY: Caller verified AVX2 and writable 8-element `u16` slice at `base.add(off)`.
                unsafe {
                    if _mm256_testz_si256(mask32, mask32) != 0 {
                        return;
                    }
                    let clamped = _mm256_min_epi32(_mm256_max_epi32(val, zero), vmax);
                    let cur =
                        _mm256_cvtepu16_epi32(_mm_loadu_si128(base.add(off) as *const __m128i));
                    let blended = _mm256_blendv_epi8(cur, clamped, mask32);
                    let lo128 = _mm256_castsi256_si128(blended);
                    let hi128 = _mm256_extracti128_si256::<1>(blended);
                    _mm_storeu_si128(
                        base.add(off) as *mut __m128i,
                        _mm_packus_epi32(lo128, hi128),
                    );
                }
            }

            while c + 8 <= count {
                let base = ptr.add(px + c);
                let p0 = load_row(base, idx[7] * stride);
                let p1 = load_row(base, idx[6] * stride);
                let p2 = load_row(base, idx[5] * stride);
                let p3 = load_row(base, idx[4] * stride);
                let q0 = load_row(base, idx[8] * stride);
                let q1 = load_row(base, idx[9] * stride);
                let q2 = load_row(base, idx[10] * stride);
                let q3 = load_row(base, idx[11] * stride);

                let mut fail = _mm256_cmpgt_epi32(abs_diff(p3, p2), vlimit);
                fail = _mm256_or_si256(fail, _mm256_cmpgt_epi32(abs_diff(p2, p1), vlimit));
                fail = _mm256_or_si256(fail, _mm256_cmpgt_epi32(abs_diff(p1, p0), vlimit));
                fail = _mm256_or_si256(fail, _mm256_cmpgt_epi32(abs_diff(q1, q0), vlimit));
                fail = _mm256_or_si256(fail, _mm256_cmpgt_epi32(abs_diff(q2, q1), vlimit));
                fail = _mm256_or_si256(fail, _mm256_cmpgt_epi32(abs_diff(q3, q2), vlimit));
                let b_cost = _mm256_add_epi32(
                    _mm256_slli_epi32::<1>(abs_diff(p0, q0)),
                    _mm256_srli_epi32::<1>(abs_diff(p1, q1)),
                );
                fail = _mm256_or_si256(fail, _mm256_cmpgt_epi32(b_cost, vblimit));
                let active = _mm256_xor_si256(fail, all_ones);
                if _mm256_testz_si256(active, active) != 0 {
                    c += 8;
                    continue;
                }

                let flat = if size >= 1 {
                    let not_flat = _mm256_or_si256(
                        _mm256_or_si256(
                            _mm256_cmpgt_epi32(abs_diff(p1, p0), vflat_t),
                            _mm256_cmpgt_epi32(abs_diff(q1, q0), vflat_t),
                        ),
                        _mm256_or_si256(
                            _mm256_or_si256(
                                _mm256_cmpgt_epi32(abs_diff(p2, p0), vflat_t),
                                _mm256_cmpgt_epi32(abs_diff(q2, q0), vflat_t),
                            ),
                            _mm256_or_si256(
                                _mm256_cmpgt_epi32(abs_diff(p3, p0), vflat_t),
                                _mm256_cmpgt_epi32(abs_diff(q3, q0), vflat_t),
                            ),
                        ),
                    );
                    _mm256_andnot_si256(not_flat, active)
                } else {
                    vzero
                };

                let norm_mask = _mm256_andnot_si256(flat, active);
                if _mm256_testz_si256(norm_mask, norm_mask) == 0 {
                    let hev = _mm256_or_si256(
                        _mm256_cmpgt_epi32(abs_diff(p1, p0), vthresh),
                        _mm256_cmpgt_epi32(abs_diff(q1, q0), vthresh),
                    );
                    let ps1 = _mm256_sub_epi32(p1, vmid);
                    let ps0 = _mm256_sub_epi32(p0, vmid);
                    let qs0 = _mm256_sub_epi32(q0, vmid);
                    let qs1 = _mm256_sub_epi32(q1, vmid);

                    let f_hev = clip_v(_mm256_sub_epi32(ps1, qs1), vlo, vhi);
                    let f0 = _mm256_and_si256(f_hev, hev);
                    let diff3 = _mm256_sub_epi32(qs0, ps0);
                    let three_diff = _mm256_add_epi32(_mm256_slli_epi32::<1>(diff3), diff3);
                    let f = clip_v(_mm256_add_epi32(f0, three_diff), vlo, vhi);
                    let f1 = _mm256_srai_epi32::<3>(clip_v(
                        _mm256_add_epi32(f, _mm256_set1_epi32(4)),
                        vlo,
                        vhi,
                    ));
                    let f2 = _mm256_srai_epi32::<3>(clip_v(
                        _mm256_add_epi32(f, _mm256_set1_epi32(3)),
                        vlo,
                        vhi,
                    ));

                    let n_q0 = _mm256_add_epi32(clip_v(_mm256_sub_epi32(qs0, f1), vlo, vhi), vmid);
                    let n_p0 = _mm256_add_epi32(clip_v(_mm256_add_epi32(ps0, f2), vlo, vhi), vmid);
                    let f_half = _mm256_srai_epi32::<1>(_mm256_add_epi32(f1, _mm256_set1_epi32(1)));
                    let n_q1 =
                        _mm256_add_epi32(clip_v(_mm256_sub_epi32(qs1, f_half), vlo, vhi), vmid);
                    let n_p1 =
                        _mm256_add_epi32(clip_v(_mm256_add_epi32(ps1, f_half), vlo, vhi), vmid);
                    let nohev_norm = _mm256_andnot_si256(hev, norm_mask);

                    store_masked(base, idx[8] * stride, n_q0, norm_mask, vzero, vmax);
                    store_masked(base, idx[7] * stride, n_p0, norm_mask, vzero, vmax);
                    store_masked(base, idx[9] * stride, n_q1, nohev_norm, vzero, vmax);
                    store_masked(base, idx[6] * stride, n_p1, nohev_norm, vzero, vmax);
                }

                if _mm256_testz_si256(flat, flat) == 0 {
                    let (p4, p5, p6, p7, q4, q5, q6, q7, flat2) = if size >= 2 {
                        let p4 = load_row(base, idx[3] * stride);
                        let p5 = load_row(base, idx[2] * stride);
                        let p6 = load_row(base, idx[1] * stride);
                        let p7 = load_row(base, idx[0] * stride);
                        let q4 = load_row(base, idx[12] * stride);
                        let q5 = load_row(base, idx[13] * stride);
                        let q6 = load_row(base, idx[14] * stride);
                        let q7 = load_row(base, idx[15] * stride);
                        let not_flat2 = _mm256_or_si256(
                            _mm256_or_si256(
                                _mm256_or_si256(
                                    _mm256_cmpgt_epi32(abs_diff(p7, p0), vflat_t),
                                    _mm256_cmpgt_epi32(abs_diff(q7, q0), vflat_t),
                                ),
                                _mm256_or_si256(
                                    _mm256_cmpgt_epi32(abs_diff(p6, p0), vflat_t),
                                    _mm256_cmpgt_epi32(abs_diff(q6, q0), vflat_t),
                                ),
                            ),
                            _mm256_or_si256(
                                _mm256_or_si256(
                                    _mm256_cmpgt_epi32(abs_diff(p5, p0), vflat_t),
                                    _mm256_cmpgt_epi32(abs_diff(q5, q0), vflat_t),
                                ),
                                _mm256_or_si256(
                                    _mm256_cmpgt_epi32(abs_diff(p4, p0), vflat_t),
                                    _mm256_cmpgt_epi32(abs_diff(q4, q0), vflat_t),
                                ),
                            ),
                        );
                        let flat2 = _mm256_andnot_si256(not_flat2, flat);
                        (p4, p5, p6, p7, q4, q5, q6, q7, flat2)
                    } else {
                        (p3, p2, p1, p0, q3, q2, q1, q0, vzero)
                    };

                    let flat1 = _mm256_andnot_si256(flat2, flat);
                    if _mm256_testz_si256(flat1, flat1) == 0 {
                        let vals = [
                            p7, p6, p5, p4, p3, p2, p1, p0, q0, q1, q2, q3, q4, q5, q6, q7,
                        ];
                        let mut pref = [vzero; 13];
                        let mut acc = vzero;
                        for k in 0..12 {
                            let cl = (k as i32 - 6).clamp(-4, 3);
                            acc = _mm256_add_epi32(acc, vals[(cl + 8) as usize]);
                            pref[k + 1] = acc;
                        }
                        let four = _mm256_set1_epi32(4);
                        for i in -3..3i32 {
                            let sum = _mm256_add_epi32(
                                _mm256_sub_epi32(
                                    pref[(i + 9 + 1) as usize],
                                    pref[(i + 3) as usize],
                                ),
                                vals[(i + 8) as usize],
                            );
                            let res = _mm256_srai_epi32::<3>(_mm256_add_epi32(sum, four));
                            store_masked(
                                base,
                                idx[(i + 8) as usize] * stride,
                                res,
                                flat1,
                                vzero,
                                vmax,
                            );
                        }
                    }
                    if _mm256_testz_si256(flat2, flat2) == 0 {
                        let vals = [
                            p7, p6, p5, p4, p3, p2, p1, p0, q0, q1, q2, q3, q4, q5, q6, q7,
                        ];
                        let mut pref = [vzero; 29];
                        let mut acc = vzero;
                        for k in 0..28 {
                            let cl = (k as i32 - 14).clamp(-8, 7);
                            acc = _mm256_add_epi32(acc, vals[(cl + 8) as usize]);
                            pref[k + 1] = acc;
                        }
                        let eight = _mm256_set1_epi32(8);
                        for i in -7..7i32 {
                            let sum = _mm256_add_epi32(
                                _mm256_sub_epi32(
                                    pref[(i + 21 + 1) as usize],
                                    pref[(i + 7) as usize],
                                ),
                                vals[(i + 8) as usize],
                            );
                            let res = _mm256_srai_epi32::<4>(_mm256_add_epi32(sum, eight));
                            store_masked(
                                base,
                                idx[(i + 8) as usize] * stride,
                                res,
                                flat2,
                                vzero,
                                vmax,
                            );
                        }
                    }
                }

                c += 8;
            }
        }
        if c < count {
            for k in c..count {
                crate::loopfilter::filter_pixel_scalar(
                    plane,
                    stride,
                    idx,
                    px + k,
                    size,
                    shift,
                    limit,
                    blimit,
                    thresh,
                    max,
                );
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
use x86::*;

#[cfg(test)]
mod parity_tests {
    use super::*;

    fn next_u32(s: &mut u64) -> u32 {
        *s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
        (*s >> 32) as u32
    }

    #[test]
    fn mc_and_average_and_residual_match_scalar() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        for max in [255i32, 1023, 4095] {
            for &w in &[8usize, 16, 32, 64] {
                let h = 16usize;
                let mut src = vec![0u16; (h + 7) * (w + 16)];
                for s in &mut src {
                    *s = (next_u32(&mut seed) % (max as u32 + 1)) as u16;
                }
                let filter = crate::subpel::SUBPEL[1][5];
                let mut d_simd = vec![0i32; w];
                let mut d_scal = vec![0i32; w];
                mc_filter_h(&src[..w + 7], &mut d_simd, &filter, max);
                mc_filter_h_scalar(&src[..w + 7], &mut d_scal, &filter, max);
                assert_eq!(d_simd, d_scal);

                let mut u_simd = vec![0u16; w];
                let mut u_scal = vec![0u16; w];
                mc_filter_h_u16(&src[..w + 7], &mut u_simd, &filter, max);
                mc_filter_h_u16_scalar(&src[..w + 7], &mut u_scal, &filter, max);
                assert_eq!(u_simd, u_scal);

                let scratch: Vec<i32> = (0..(h + 7) * w)
                    .map(|_| (next_u32(&mut seed) % (max as u32 + 1)) as i32)
                    .collect();
                let mut o_simd = vec![0u16; w * h];
                let mut o_scal = vec![0u16; w * h];
                mc_filter_v(&scratch, w, h, &filter, &mut o_simd, max);
                mc_filter_v_scalar(&scratch, w, h, &filter, &mut o_scal, max);
                assert_eq!(o_simd, o_scal);

                let mut a_simd = o_simd.clone();
                let mut a_scal = o_scal.clone();
                let b: Vec<u16> = (0..w * h)
                    .map(|_| (next_u32(&mut seed) % (max as u32 + 1)) as u16)
                    .collect();
                average(&mut a_simd, &b, w * h);
                for i in 0..w * h {
                    a_scal[i] = ((i32::from(a_scal[i]) + i32::from(b[i]) + 1) >> 1) as u16;
                }
                assert_eq!(a_simd, a_scal);
            }
        }
    }

    #[test]
    fn add_block_dc_and_dct_match_scalar() {
        let mut seed = 0xfedc_ba98_7654_3210u64;
        for &n in &[3u32, 4, 5] {
            let n0 = 1usize << n;
            let mut buf_simd = vec![0i32; n0 * n0];
            for v in &mut buf_simd {
                *v = (next_u32(&mut seed) % 8192) as i32 - 4096;
            }
            let mut buf_scal = buf_simd.clone();
            let shift = (n + 2).min(6);
            if col_inv_shift(&mut buf_simd, n, 0, Some(shift)) {
                let mut t = vec![0i32; n0];
                for col in 0..n0 {
                    for row in 0..n0 {
                        t[row] = buf_scal[row * n0 + col];
                    }
                    crate::transform::dct_1d(&mut t, n);
                    for row in 0..n0 {
                        buf_scal[row * n0 + col] = round2_i64(i64::from(t[row]), shift);
                    }
                }
                assert_eq!(buf_simd, buf_scal);
            } else {
                assert!(!avx2_enabled());
            }

            if n <= 4 {
                let mut a_simd = vec![0i32; n0 * n0];
                for v in &mut a_simd {
                    *v = (next_u32(&mut seed) % 8192) as i32 - 4096;
                }
                let mut a_scal = a_simd.clone();
                if col_inv_shift(&mut a_simd, n, 1, Some(shift)) {
                    let mut t = vec![0i32; n0];
                    for col in 0..n0 {
                        for row in 0..n0 {
                            t[row] = a_scal[row * n0 + col];
                        }
                        crate::transform::adst(&mut t, n);
                        for row in 0..n0 {
                            a_scal[row * n0 + col] = round2_i64(i64::from(t[row]), shift);
                        }
                    }
                    assert_eq!(a_simd, a_scal, "adst n={n}");
                } else {
                    assert!(!avx2_enabled());
                }
            }

            for &max in &[255i32, 1023, 4095] {
                let mut d_simd = vec![(next_u32(&mut seed) % (max as u32 + 1)) as u16; n0 * n0];
                let mut d_scal = d_simd.clone();
                let dc_val = -200i32;
                add_block_dc(&mut d_simd, n0, n0, dc_val, max);
                for d in &mut d_scal {
                    *d = (i32::from(*d) + dc_val).clamp(0, max) as u16;
                }
                assert_eq!(d_simd, d_scal);

                let mut r_simd = d_simd.clone();
                let mut r_scal = d_simd.clone();
                add_residual(&mut r_simd, n0, &buf_simd, n0, max);
                for i in 0..n0 * n0 {
                    r_scal[i] = (i32::from(r_scal[i]) + buf_simd[i]).clamp(0, max) as u16;
                }
                assert_eq!(r_simd, r_scal);
            }
        }
    }

    #[test]
    fn filter_h_and_pack_match_scalar() {
        let mut seed = 0x55aa_1122_3344_7788u64;
        let row8: Vec<u16> = (0..64)
            .map(|_| (next_u32(&mut seed) & 255) as u16)
            .collect();
        let mut b1_simd = vec![0u8; 64];
        let mut b1_scal = vec![0u8; 64];
        pack_plane_row(&row8, &mut b1_simd, 1);
        for (d, &s) in b1_scal.iter_mut().zip(&row8) {
            *d = s as u8;
        }
        assert_eq!(b1_simd, b1_scal);

        let row10: Vec<u16> = (0..64)
            .map(|_| (next_u32(&mut seed) & 1023) as u16)
            .collect();
        let mut b2_simd = vec![0u8; 128];
        let mut b2_scal = vec![0u8; 128];
        pack_plane_row(&row10, &mut b2_simd, 2);
        for (d, &s) in b2_scal.as_chunks_mut::<2>().0.iter_mut().zip(&row10) {
            *d = s.to_le_bytes();
        }
        assert_eq!(b2_simd, b2_scal);

        let stride = 32usize;
        let h = 24usize;
        for &(shift, max) in &[(0u8, 255i32), (2u8, 1023), (4u8, 4095)] {
            for size in 0u8..=2 {
                for py in [4usize, 12, h - 1] {
                    let mut idx = [0usize; 16];
                    for (k, slot) in idx.iter_mut().enumerate() {
                        *slot = (py as i32 + k as i32 - 8).clamp(0, h as i32 - 1) as usize;
                    }
                    let mut p_simd = vec![0u16; h * stride];
                    for (i, v) in p_simd.iter_mut().enumerate() {
                        *v = if (i % 16) < 8 {
                            ((max / 2) + ((next_u32(&mut seed) % 3) as i32 - 1)) as u16
                        } else {
                            (next_u32(&mut seed) % (max as u32 + 1)) as u16
                        };
                    }
                    let mut p_scal = p_simd.clone();
                    let limit = 10 << shift;
                    let blimit = 25 << shift;
                    let thresh = 2 << shift;
                    let handled = filter_h_batch(
                        &mut p_simd,
                        stride,
                        &idx,
                        4,
                        16,
                        size,
                        shift,
                        limit,
                        blimit,
                        thresh,
                        max,
                    );
                    if avx2_enabled() {
                        assert!(handled);
                    }
                    if handled {
                        for k in 0..16 {
                            crate::loopfilter::filter_pixel_scalar(
                                &mut p_scal,
                                stride,
                                &idx,
                                4 + k,
                                size,
                                shift,
                                limit,
                                blimit,
                                thresh,
                                max,
                            );
                        }
                        assert_eq!(p_simd, p_scal, "shift={shift} size={size} py={py}");
                    }
                }
            }
        }
    }
}
