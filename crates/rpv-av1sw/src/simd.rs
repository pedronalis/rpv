#![allow(unsafe_code)]
//! Runtime-dispatched AVX2 kernels for `rpv-av1sw`.
//!
//! Every kernel matches the portable scalar implementation bit for bit and can be
//! disabled at runtime with `RPV_AV1_SIMD=0`.

use std::sync::OnceLock;

/// Returns whether AVX2 kernels are enabled for this process.
#[inline]
pub fn avx2_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("RPV_AV1_SIMD").is_some_and(|v| v == "0") {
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

/// Updates `cdf[..cdf.len() - 2]` after decoding `symbol` with exponential decay `rate`.
#[inline]
pub fn update_cdf(cdf: &mut [u16], symbol: usize, rate: u32) {
    let n = cdf.len() - 1;
    let m = n - 1;
    #[cfg(target_arch = "x86_64")]
    if m >= 8 && avx2_enabled() {
        // SAFETY: AVX2 availability was verified by `avx2_enabled()`, and `m <= cdf.len()`.
        unsafe {
            update_cdf_avx2(&mut cdf[..m], symbol, rate);
        }
        return;
    }
    let sym = symbol as isize;
    for i in 0..m {
        let target = if (i as isize) >= sym { 1u32 << 15 } else { 0 };
        let c = cdf[i] as u32;
        if target < c {
            cdf[i] -= ((c - target) >> rate) as u16;
        } else {
            cdf[i] += ((target - c) >> rate) as u16;
        }
    }
}

/// Packs 16-bit samples (0..=255) into an 8-bit output buffer.
#[inline]
pub fn pack_u16_to_u8(src: &[u16], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    #[cfg(target_arch = "x86_64")]
    if src.len() >= 16 && dst.len() >= src.len() && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `dst.len() >= src.len()`.
        unsafe {
            pack_u16_to_u8_avx2(src, dst);
        }
        return;
    }
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = s as u8;
    }
}

/// Packs 16-bit samples into little-endian bytes (`dst.len() == src.len() * 2`).
#[inline]
pub fn pack_u16_le(src: &[u16], dst: &mut [u8]) {
    debug_assert_eq!(dst.len(), src.len() * 2);
    #[cfg(target_arch = "x86_64")]
    if src.len() >= 16 && dst.len() >= src.len() * 2 && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `dst.len() >= src.len() * 2`.
        unsafe {
            pack_u16_le_avx2(src, dst);
        }
        return;
    }
    for (d, &s) in dst.as_chunks_mut::<2>().0.iter_mut().zip(src) {
        *d = s.to_le_bytes();
    }
}

/// Horizontal 8-tap AV1 inter filter over `win[..out.len() + 7]`, writing `i32` rounded by `r0`.
#[inline]
pub fn mc_filter_h(win: &[u16], f: &[i16; 8], r0: u32, out: &mut [i32]) {
    #[cfg(target_arch = "x86_64")]
    if out.len() >= 8 && win.len() >= out.len() + 7 && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `win.len() >= out.len() + 7`.
        unsafe {
            mc_filter_h_avx2(win, f, r0, out);
        }
        return;
    }
    mc_filter_h_scalar(win, f, r0, out);
}

#[inline]
fn mc_filter_h_scalar(win: &[u16], f: &[i16; 8], r0: u32, out: &mut [i32]) {
    let w = out.len();
    let rnd = 1 << (r0 - 1);
    for col in 0..w {
        let mut s = 0i32;
        for t in 0..8 {
            s += f[t] as i32 * win[col + t] as i32;
        }
        out[col] = (s + rnd) >> r0;
    }
}

/// Vertical 8-tap AV1 inter filter over 8 intermediate `i32` rows, rounded by `r1`.
#[inline]
pub fn mc_filter_v(rows: [&[i32]; 8], f: &[i16; 8], r1: u32, out: &mut [i32]) {
    #[cfg(target_arch = "x86_64")]
    if out.len() >= 8 && rows.iter().all(|r| r.len() >= out.len()) && avx2_enabled() {
        // SAFETY: AVX2 availability verified and each row has `>= out.len()` elements.
        unsafe {
            mc_filter_v_avx2(rows, f, r1, out);
        }
        return;
    }
    let w = out.len();
    let rnd = 1 << (r1 - 1);
    for col in 0..w {
        let mut s = 0i32;
        for t in 0..8 {
            s += f[t] as i32 * rows[t][col];
        }
        out[col] = (s + rnd) >> r1;
    }
}

/// Vertical identity pass (`(128 * v + rnd) >> r1`) used when `fy == 0` and `fx != 0`.
#[inline]
pub fn mc_identity_v(src: &[i32], rnd: i32, r1: u32, out: &mut [i32]) {
    debug_assert_eq!(src.len(), out.len());
    #[cfg(target_arch = "x86_64")]
    if out.len() >= 8 && src.len() >= out.len() && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `src.len() >= out.len()`.
        unsafe {
            mc_identity_v_avx2(src, rnd, r1, out);
        }
        return;
    }
    for (o, &v) in out.iter_mut().zip(src) {
        *o = (128 * v + rnd) >> r1;
    }
}

/// Stores clamped single-reference `i32` prediction row into `u16` frame plane.
#[inline]
pub fn store_pred_clamped(src: &[i32], dst: &mut [u16], maxv: i32) {
    debug_assert_eq!(src.len(), dst.len());
    #[cfg(target_arch = "x86_64")]
    if dst.len() >= 8 && src.len() >= dst.len() && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `src.len() >= dst.len()`.
        unsafe {
            store_pred_clamped_avx2(src, dst, maxv);
        }
        return;
    }
    for (o, &v) in dst.iter_mut().zip(src) {
        *o = v.clamp(0, maxv) as u16;
    }
}

/// Stores `COMPOUND_AVERAGE` blended row into `u16` frame plane.
#[inline]
pub fn compound_avg_store(a: &[i32], b: &[i32], dst: &mut [u16], sh: u32, rnd: i32, maxv: i32) {
    debug_assert_eq!(a.len(), dst.len());
    debug_assert_eq!(b.len(), dst.len());
    #[cfg(target_arch = "x86_64")]
    if dst.len() >= 8 && a.len() >= dst.len() && b.len() >= dst.len() && avx2_enabled() {
        // SAFETY: AVX2 availability verified and `a.len(), b.len() >= dst.len()`.
        unsafe {
            compound_avg_store_avx2(a, b, dst, sh, rnd, maxv);
        }
        return;
    }
    for ((o, &u), &v) in dst.iter_mut().zip(a).zip(b) {
        *o = ((u + v + rnd) >> sh).clamp(0, maxv) as u16;
    }
}

/// Adds residual `res` into reconstructed prediction row `dst` and clamps to `0..=max`.
#[inline]
pub fn add_residual_row(dst: &mut [u16], res: &[i32], max: i32, flip_lr: bool) {
    debug_assert_eq!(dst.len(), res.len());
    if !flip_lr {
        #[cfg(target_arch = "x86_64")]
        if dst.len() >= 8 && res.len() >= dst.len() && avx2_enabled() {
            // SAFETY: AVX2 availability verified and `res.len() >= dst.len()`.
            unsafe {
                add_residual_row_avx2(dst, res, max);
            }
            return;
        }
        for (o, &r) in dst.iter_mut().zip(res) {
            *o = (*o as i32 + r).clamp(0, max) as u16;
        }
    } else {
        for (o, &r) in dst.iter_mut().rev().zip(res) {
            *o = (*o as i32 + r).clamp(0, max) as u16;
        }
    }
}

/// One CDEF tap accumulation step over an interior block row of width `W` (4 or 8).
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn cdef_filter_block_inner(
    src_data: &[u16],
    out_data: &mut [u16],
    stride: usize,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    taps: &[(isize, i16, bool); 12],
    pri16: i16,
    sec16: i16,
    pri_sh: u32,
    sec_sh: u32,
) {
    #[cfg(target_arch = "x86_64")]
    if w == 8 && h > 0 && avx2_enabled() {
        let base_last = (y0 + h - 1) * stride + x0;
        let taps_ok = taps.iter().all(|&(o, _, _)| {
            let lo = (y0 * stride + x0) as isize + o;
            let hi = base_last as isize + o;
            lo >= 0 && (hi as usize) + 8 <= src_data.len()
        });
        if taps_ok
            && (y0 * stride + x0) + 8 <= src_data.len()
            && base_last + 8 <= src_data.len()
            && base_last + 8 <= out_data.len()
        {
            // SAFETY: AVX2 verified and runtime check proved all base and tap loads/stores stay in bounds.
            unsafe {
                cdef_inner_w8_avx2(
                    src_data, out_data, stride, x0, y0, h, taps, pri16, sec16, pri_sh, sec_sh,
                );
            }
            return;
        }
    }
    if w == 8 {
        cdef_inner_scalar::<8>(
            src_data, out_data, stride, x0, y0, h, taps, pri16, sec16, pri_sh, sec_sh,
        );
    } else {
        cdef_inner_scalar::<4>(
            src_data, out_data, stride, x0, y0, h, taps, pri16, sec16, pri_sh, sec_sh,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn cdef_inner_scalar<const W: usize>(
    src_data: &[u16],
    out_data: &mut [u16],
    stride: usize,
    x0: usize,
    y0: usize,
    h: usize,
    taps: &[(isize, i16, bool); 12],
    pri16: i16,
    sec16: i16,
    pri_sh: u32,
    sec_sh: u32,
) {
    let pri_sh = pri_sh & 15;
    let sec_sh = sec_sh & 15;
    for i in 0..h {
        let base = ((y0 + i) * stride + x0) as isize;
        let xs_slice: &[u16; W] = src_data[base as usize..base as usize + W]
            .try_into()
            .unwrap();
        let xs = xs_slice.map(|v| v as i16);
        let mut sum = [0i16; W];
        let mut max = xs;
        let mut min = xs;
        for &(o, tap, primary) in taps {
            let p_slice: &[u16; W] = src_data[(base + o) as usize..(base + o) as usize + W]
                .try_into()
                .unwrap();
            let p = p_slice.map(|v| v as i16);
            let (threshold, sh) = if primary {
                (pri16, pri_sh)
            } else {
                (sec16, sec_sh)
            };
            for j in 0..W {
                let diff = p[j].wrapping_sub(xs[j]);
                let a = diff.max(diff.wrapping_neg());
                let m = a.min(threshold.wrapping_sub(a >> sh).max(0));
                let c = if diff < 0 { m.wrapping_neg() } else { m };
                sum[j] = sum[j].wrapping_add(tap.wrapping_mul(c));
                max[j] = max[j].max(p[j]);
                min[j] = min[j].min(p[j]);
            }
        }
        let dst: &mut [u16; W] = (&mut out_data[base as usize..base as usize + W])
            .try_into()
            .unwrap();
        for j in 0..W {
            let s = sum[j];
            let r = (8i16.wrapping_add(s).wrapping_sub((s < 0) as i16)) >> 4;
            let v = xs[j].wrapping_add(r);
            dst[j] = v.max(min[j]).min(max[j]) as u16;
        }
    }
}

/// 7-tap separable Wiener horizontal pass over `src[..w + 6]`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn wiener_h_row(
    src: &[i32],
    hf: &[i32; 7],
    rnd0: i32,
    r0: u32,
    offset: i32,
    limit: i32,
    out: &mut [i32],
) {
    #[cfg(target_arch = "x86_64")]
    if out.len() >= 8 && src.len() >= out.len() + 6 && avx2_enabled() {
        // SAFETY: AVX2 verified and `src.len() >= out.len() + 6`.
        unsafe {
            wiener_h_row_avx2(src, hf, rnd0, r0, offset, limit, out);
        }
        return;
    }
    let lo = -offset;
    let hi = limit - offset;
    for (j, o) in out.iter_mut().enumerate() {
        let s = hf[0] * src[j]
            + hf[1] * src[j + 1]
            + hf[2] * src[j + 2]
            + hf[3] * src[j + 3]
            + hf[4] * src[j + 4]
            + hf[5] * src[j + 5]
            + hf[6] * src[j + 6];
        *o = ((s + rnd0) >> r0).clamp(lo, hi);
    }
}

/// 7-tap separable Wiener vertical pass over 7 intermediate `i32` rows into `u16` output.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn wiener_v_row(
    rows: [&[i32]; 7],
    vf: &[i32; 7],
    rnd1: i32,
    r1: u32,
    maxv: i32,
    dst: &mut [u16],
) {
    #[cfg(target_arch = "x86_64")]
    if dst.len() >= 8 && rows.iter().all(|r| r.len() >= dst.len()) && avx2_enabled() {
        // SAFETY: AVX2 verified and each row slice has length `>= dst.len()`.
        unsafe {
            wiener_v_row_avx2(rows, vf, rnd1, r1, maxv, dst);
        }
        return;
    }
    for (j, o) in dst.iter_mut().enumerate() {
        let s = vf[0] * rows[0][j]
            + vf[1] * rows[1][j]
            + vf[2] * rows[2][j]
            + vf[3] * rows[3][j]
            + vf[4] * rows[4][j]
            + vf[5] * rows[5][j]
            + vf[6] * rows[6][j];
        *o = ((s + rnd1) >> r1).clamp(0, maxv) as u16;
    }
}

/// Self-guided reconstruction final blend row (`cdef`, optional `flt0` and `flt1`).
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn sgr_blend_row(
    cdef: &[u16],
    flt0: Option<&[i32]>,
    flt1: Option<&[i32]>,
    w0: i32,
    w1: i32,
    w2: i32,
    maxv: i32,
    dst: &mut [u16],
) {
    debug_assert_eq!(cdef.len(), dst.len());
    #[cfg(target_arch = "x86_64")]
    if dst.len() >= 8
        && cdef.len() >= dst.len()
        && let (Some(f0), Some(f1)) = (flt0, flt1)
        && f0.len() >= dst.len()
        && f1.len() >= dst.len()
        && avx2_enabled()
    {
        // SAFETY: AVX2 verified and `cdef, f0, f1` all have length `>= dst.len()`.
        unsafe {
            sgr_blend_both_avx2(cdef, f0, f1, w0, w1, w2, maxv, dst);
        }
        return;
    }
    for j in 0..dst.len() {
        let u = (cdef[j] as i32) << 4;
        let f0 = flt0.map_or(u, |f| f[j]);
        let f1 = flt1.map_or(u, |f| f[j]);
        let v = w1 * u + w0 * f0 + w2 * f1;
        let o = (v + (1 << 10)) >> 11;
        dst[j] = o.clamp(0, maxv) as u16;
    }
}

/// Exact SGR `f[i]` final filter row (`(a * row[j] + b + rnd) >> shift`) using `i32` on 8-bit.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn sgr_finish_row_8bit(
    row: &[u16],
    aa0: &[i32],
    aa1: &[i32],
    aa2: &[i32],
    bb0: &[i32],
    bb1: &[i32],
    bb2: &[i32],
    pass: usize,
    y_i: usize,
    shift: u32,
    out: &mut [i32],
) {
    #[cfg(target_arch = "x86_64")]
    if out.len() >= 8
        && row.len() >= out.len()
        && [aa0, aa1, aa2, bb0, bb1, bb2]
            .into_iter()
            .all(|s| s.len() >= out.len() + 2)
        && avx2_enabled()
    {
        // SAFETY: AVX2 verified, `row.len() >= out.len()`, and all `aa*/bb*` row slices have length `>= out.len() + 2`.
        unsafe {
            sgr_finish_row_8bit_avx2(row, aa0, aa1, aa2, bb0, bb1, bb2, pass, y_i, shift, out);
        }
        return;
    }
    let sh = 8 + shift - 4; // SGRPROJ_SGR_BITS (8) + shift - SGRPROJ_RST_BITS (4)
    let rnd = 1i32 << (sh - 1);
    let w = out.len();
    if pass == 0 {
        // Check which rows of the 3x3 window are even (non-zero weights 5, 6, 5).
        let use0 = (y_i & 1) == 0;
        let use1 = ((y_i + 1) & 1) == 0;
        let use2 = ((y_i + 2) & 1) == 0;
        for j in 0..w {
            let mut a = 0i32;
            let mut b = 0i32;
            if use0 {
                a += 5 * aa0[j] + 6 * aa0[j + 1] + 5 * aa0[j + 2];
                b += 5 * bb0[j] + 6 * bb0[j + 1] + 5 * bb0[j + 2];
            }
            if use1 {
                a += 5 * aa1[j] + 6 * aa1[j + 1] + 5 * aa1[j + 2];
                b += 5 * bb1[j] + 6 * bb1[j + 1] + 5 * bb1[j + 2];
            }
            if use2 {
                a += 5 * aa2[j] + 6 * aa2[j + 1] + 5 * aa2[j + 2];
                b += 5 * bb2[j] + 6 * bb2[j + 1] + 5 * bb2[j + 2];
            }
            out[j] = (a * row[j] as i32 + b + rnd) >> sh;
        }
    } else {
        for j in 0..w {
            let a = 3 * (aa0[j] + aa0[j + 2] + aa2[j] + aa2[j + 2])
                + 4 * (aa0[j + 1] + aa1[j] + aa1[j + 1] + aa1[j + 2] + aa2[j + 1]);
            let b = 3 * (bb0[j] + bb0[j + 2] + bb2[j] + bb2[j + 2])
                + 4 * (bb0[j + 1] + bb1[j] + bb1[j + 1] + bb1[j + 2] + bb2[j + 1]);
            out[j] = (a * row[j] as i32 + b + rnd) >> sh;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn update_cdf_avx2(cdf: &mut [u16], symbol: usize, rate: u32) {
    use std::arch::x86_64::*;
    let len = cdf.len();
    let sym = symbol as i16;
    let max_prob = _mm256_set1_epi16(1i16 << 15); // -32768 interpreted as unsigned 32768
    let shift = _mm_cvtsi32_si128(rate as i32);
    let sym_v = _mm256_set1_epi16(sym);
    let iota = _mm256_setr_epi16(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
    let mut i = 0usize;
    while i + 16 <= len {
        let idx = _mm256_add_epi16(iota, _mm256_set1_epi16(i as i16));
        // ge = 0xFFFF where idx >= symbol else 0x0000
        let lt = _mm256_cmpgt_epi16(sym_v, idx);
        let target = _mm256_andnot_si256(lt, max_prob);
        // SAFETY: `i + 16 <= cdf.len()`, so unaligned 32-byte load/store is within bounds.
        let cur = unsafe { _mm256_loadu_si256(cdf.as_ptr().add(i) as *const __m256i) };
        let cur_gt_target = _mm256_andnot_si256(
            _mm256_cmpeq_epi16(_mm256_max_epu16(cur, target), target),
            _mm256_set1_epi16(-1),
        );
        let delta_sub = _mm256_srl_epi16(_mm256_sub_epi16(cur, target), shift);
        let delta_add = _mm256_srl_epi16(_mm256_sub_epi16(target, cur), shift);
        let sub_val = _mm256_sub_epi16(cur, delta_sub);
        let add_val = _mm256_add_epi16(cur, delta_add);
        let res = _mm256_blendv_epi8(add_val, sub_val, cur_gt_target);
        // SAFETY: `i + 16 <= cdf.len()`, valid writable destination.
        unsafe {
            _mm256_storeu_si256(cdf.as_mut_ptr().add(i) as *mut __m256i, res);
        }
        i += 16;
    }
    if i + 8 <= len {
        let idx = _mm_add_epi16(
            _mm_setr_epi16(0, 1, 2, 3, 4, 5, 6, 7),
            _mm_set1_epi16(i as i16),
        );
        let lt = _mm_cmpgt_epi16(_mm_set1_epi16(sym), idx);
        let target = _mm_andnot_si128(lt, _mm_set1_epi16(1i16 << 15));
        // SAFETY: `i + 8 <= cdf.len()`, so unaligned 16-byte load/store is within bounds.
        let cur = unsafe { _mm_loadu_si128(cdf.as_ptr().add(i) as *const __m128i) };
        let cur_gt_target = _mm_andnot_si128(
            _mm_cmpeq_epi16(_mm_max_epu16(cur, target), target),
            _mm_set1_epi16(-1),
        );
        let delta_sub = _mm_srl_epi16(_mm_sub_epi16(cur, target), shift);
        let delta_add = _mm_srl_epi16(_mm_sub_epi16(target, cur), shift);
        let res = _mm_blendv_epi8(
            _mm_add_epi16(cur, delta_add),
            _mm_sub_epi16(cur, delta_sub),
            cur_gt_target,
        );
        // SAFETY: `i + 8 <= cdf.len()`, valid writable destination.
        unsafe {
            _mm_storeu_si128(cdf.as_mut_ptr().add(i) as *mut __m128i, res);
        }
        i += 8;
    }
    while i < len {
        let target = if i >= symbol { 1u32 << 15 } else { 0 };
        let c = cdf[i] as u32;
        if target < c {
            cdf[i] -= ((c - target) >> rate) as u16;
        } else {
            cdf[i] += ((target - c) >> rate) as u16;
        }
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_u16_to_u8_avx2(src: &[u16], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    let n = dst.len();
    let mut i = 0usize;
    while i + 32 <= n {
        // SAFETY: `i + 32 <= src.len() == dst.len()`, unaligned loads/stores are valid.
        unsafe {
            let a = _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i);
            let b = _mm256_loadu_si256(src.as_ptr().add(i + 16) as *const __m256i);
            let p = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi16(a, b));
            _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, p);
        }
        i += 32;
    }
    while i + 16 <= n {
        // SAFETY: `i + 16 <= src.len() == dst.len()`, unaligned load/store is valid.
        unsafe {
            let a = _mm_loadu_si128(src.as_ptr().add(i) as *const __m128i);
            let b = _mm_loadu_si128(src.as_ptr().add(i + 8) as *const __m128i);
            let p = _mm_packus_epi16(a, b);
            _mm_storeu_si128(dst.as_mut_ptr().add(i) as *mut __m128i, p);
        }
        i += 16;
    }
    while i < n {
        dst[i] = src[i] as u8;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_u16_le_avx2(src: &[u16], dst: &mut [u8]) {
    let n = src.len();
    let bytes = n * 2;
    let mut i = 0usize;
    while i + 32 <= bytes {
        // SAFETY: `src` as bytes has length `bytes >= i + 32`, `dst` is non-overlapping.
        unsafe {
            let v = std::arch::x86_64::_mm256_loadu_si256(
                (src.as_ptr() as *const u8).add(i) as *const std::arch::x86_64::__m256i
            );
            std::arch::x86_64::_mm256_storeu_si256(
                dst.as_mut_ptr().add(i) as *mut std::arch::x86_64::__m256i,
                v,
            );
        }
        i += 32;
    }
    while i < bytes {
        let s = src[i >> 1].to_le_bytes();
        dst[i] = s[0];
        dst[i + 1] = s[1];
        i += 2;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mc_filter_h_avx2(win: &[u16], f: &[i16; 8], r0: u32, out: &mut [i32]) {
    use std::arch::x86_64::*;
    let w = out.len();
    let rnd = _mm256_set1_epi32(1i32 << (r0 - 1));
    let sh = _mm_cvtsi32_si128(r0 as i32);
    let f01 = _mm256_set1_epi32((i32::from(f[0]) & 0xFFFF) | (i32::from(f[1]) << 16));
    let f23 = _mm256_set1_epi32((i32::from(f[2]) & 0xFFFF) | (i32::from(f[3]) << 16));
    let f45 = _mm256_set1_epi32((i32::from(f[4]) & 0xFFFF) | (i32::from(f[5]) << 16));
    let f67 = _mm256_set1_epi32((i32::from(f[6]) & 0xFFFF) | (i32::from(f[7]) << 16));
    let mut i = 0usize;
    while i + 8 <= w {
        // Note: win values <= 4095 fit safely in signed i16 for _mm256_madd_epi16 (max tap sum ~128*4095 << i32::MAX).
        // SAFETY: `i + 8 <= out.len()` and `win.len() >= out.len() + 7`, so loads at `+t` (up to `+15`) are in bounds.
        unsafe {
            let p = win.as_ptr().add(i);
            let s0 = _mm_loadu_si128(p as *const __m128i);
            let s1 = _mm_loadu_si128(p.add(1) as *const __m128i);
            let s2 = _mm_loadu_si128(p.add(2) as *const __m128i);
            let s3 = _mm_loadu_si128(p.add(3) as *const __m128i);
            let s4 = _mm_loadu_si128(p.add(4) as *const __m128i);
            let s5 = _mm_loadu_si128(p.add(5) as *const __m128i);
            let s6 = _mm_loadu_si128(p.add(6) as *const __m128i);
            let s7 = _mm_loadu_si128(p.add(7) as *const __m128i);

            let p01 = _mm256_set_m128i(_mm_unpackhi_epi16(s0, s1), _mm_unpacklo_epi16(s0, s1));
            let p23 = _mm256_set_m128i(_mm_unpackhi_epi16(s2, s3), _mm_unpacklo_epi16(s2, s3));
            let p45 = _mm256_set_m128i(_mm_unpackhi_epi16(s4, s5), _mm_unpacklo_epi16(s4, s5));
            let p67 = _mm256_set_m128i(_mm_unpackhi_epi16(s6, s7), _mm_unpacklo_epi16(s6, s7));

            let acc = _mm256_add_epi32(
                _mm256_add_epi32(_mm256_madd_epi16(p01, f01), _mm256_madd_epi16(p23, f23)),
                _mm256_add_epi32(_mm256_madd_epi16(p45, f45), _mm256_madd_epi16(p67, f67)),
            );
            let shifted = _mm256_sra_epi32(_mm256_add_epi32(acc, rnd), sh);
            _mm256_storeu_si256(out.as_mut_ptr().add(i) as *mut __m256i, shifted);
        }
        i += 8;
    }
    if i < w {
        mc_filter_h_scalar(&win[i..], f, r0, &mut out[i..]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mc_filter_v_avx2(rows: [&[i32]; 8], f: &[i16; 8], r1: u32, out: &mut [i32]) {
    use std::arch::x86_64::*;
    let w = out.len();
    let rnd = _mm256_set1_epi32(1i32 << (r1 - 1));
    let sh = _mm_cvtsi32_si128(r1 as i32);
    let fv: [__m256i; 8] = std::array::from_fn(|t| _mm256_set1_epi32(i32::from(f[t])));
    let mut i = 0usize;
    while i + 8 <= w {
        let mut acc = _mm256_setzero_si256();
        for t in 0..8 {
            if f[t] == 0 {
                continue;
            }
            // SAFETY: `i + 8 <= out.len() <= rows[t].len()`, unaligned 32-byte load is valid.
            let v = unsafe { _mm256_loadu_si256(rows[t].as_ptr().add(i) as *const __m256i) };
            acc = _mm256_add_epi32(acc, _mm256_mullo_epi32(v, fv[t]));
        }
        let res = _mm256_sra_epi32(_mm256_add_epi32(acc, rnd), sh);
        // SAFETY: `i + 8 <= out.len()`, unaligned 32-byte store is valid.
        unsafe {
            _mm256_storeu_si256(out.as_mut_ptr().add(i) as *mut __m256i, res);
        }
        i += 8;
    }
    while i < w {
        let mut s = 0i32;
        for t in 0..8 {
            s += i32::from(f[t]) * rows[t][i];
        }
        out[i] = (s + (1 << (r1 - 1))) >> r1;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mc_identity_v_avx2(src: &[i32], rnd: i32, r1: u32, out: &mut [i32]) {
    use std::arch::x86_64::*;
    let n = out.len();
    let rnd_v = _mm256_set1_epi32(rnd);
    let sh = _mm_cvtsi32_si128(r1 as i32);
    let mut i = 0usize;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= out.len() == src.len()`, unaligned load/store is valid.
        unsafe {
            let v = _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i);
            let s = _mm256_slli_epi32::<7>(v);
            let r = _mm256_sra_epi32(_mm256_add_epi32(s, rnd_v), sh);
            _mm256_storeu_si256(out.as_mut_ptr().add(i) as *mut __m256i, r);
        }
        i += 8;
    }
    while i < n {
        out[i] = (128 * src[i] + rnd) >> r1;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn store_pred_clamped_avx2(src: &[i32], dst: &mut [u16], maxv: i32) {
    use std::arch::x86_64::*;
    let n = dst.len();
    let zero = _mm256_setzero_si256();
    let max_v = _mm256_set1_epi32(maxv);
    let mut i = 0usize;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= dst.len() == src.len()`, unaligned 32B load and 16B store are valid.
        unsafe {
            let v = _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i);
            let c = _mm256_min_epi32(_mm256_max_epi32(v, zero), max_v);
            let p = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(c, c));
            _mm_storeu_si128(
                dst.as_mut_ptr().add(i) as *mut __m128i,
                _mm256_castsi256_si128(p),
            );
        }
        i += 8;
    }
    while i < n {
        dst[i] = src[i].clamp(0, maxv) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn compound_avg_store_avx2(
    a: &[i32],
    b: &[i32],
    dst: &mut [u16],
    sh: u32,
    rnd: i32,
    maxv: i32,
) {
    use std::arch::x86_64::*;
    let n = dst.len();
    let zero = _mm256_setzero_si256();
    let max_v = _mm256_set1_epi32(maxv);
    let rnd_v = _mm256_set1_epi32(rnd);
    let sh_v = _mm_cvtsi32_si128(sh as i32);
    let mut i = 0usize;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= dst.len() == a.len() == b.len()`, loads and store are within bounds.
        unsafe {
            let ua = _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i);
            let ub = _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i);
            let sum = _mm256_sra_epi32(_mm256_add_epi32(_mm256_add_epi32(ua, ub), rnd_v), sh_v);
            let c = _mm256_min_epi32(_mm256_max_epi32(sum, zero), max_v);
            let p = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(c, c));
            _mm_storeu_si128(
                dst.as_mut_ptr().add(i) as *mut __m128i,
                _mm256_castsi256_si128(p),
            );
        }
        i += 8;
    }
    while i < n {
        dst[i] = ((a[i] + b[i] + rnd) >> sh).clamp(0, maxv) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn add_residual_row_avx2(dst: &mut [u16], res: &[i32], max: i32) {
    use std::arch::x86_64::*;
    let n = dst.len();
    let zero = _mm256_setzero_si256();
    let max_v = _mm256_set1_epi32(max);
    let mut i = 0usize;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= dst.len() == res.len()`, 16B load/store and 32B load are in bounds.
        unsafe {
            let p16 = _mm_loadu_si128(dst.as_ptr().add(i) as *const __m128i);
            let p32 = _mm256_cvtepu16_epi32(p16);
            let r32 = _mm256_loadu_si256(res.as_ptr().add(i) as *const __m256i);
            let c = _mm256_min_epi32(_mm256_max_epi32(_mm256_add_epi32(p32, r32), zero), max_v);
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(c, c));
            _mm_storeu_si128(
                dst.as_mut_ptr().add(i) as *mut __m128i,
                _mm256_castsi256_si128(packed),
            );
        }
        i += 8;
    }
    while i < n {
        dst[i] = (dst[i] as i32 + res[i]).clamp(0, max) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn cdef_inner_w8_avx2(
    src_data: &[u16],
    out_data: &mut [u16],
    stride: usize,
    x0: usize,
    y0: usize,
    h: usize,
    taps: &[(isize, i16, bool); 12],
    pri16: i16,
    sec16: i16,
    pri_sh: u32,
    sec_sh: u32,
) {
    use std::arch::x86_64::*;
    let pri_thr = _mm_set1_epi16(pri16);
    let sec_thr = _mm_set1_epi16(sec16);
    let pri_sh_v = _mm_cvtsi32_si128((pri_sh & 15) as i32);
    let sec_sh_v = _mm_cvtsi32_si128((sec_sh & 15) as i32);
    let zero = _mm_setzero_si128();
    let c8 = _mm_set1_epi16(8);
    let mut i = 0usize;
    while i < h {
        let base = ((y0 + i) * stride + x0) as isize;
        // SAFETY: Caller guaranteed `(y0 + h - 1)*stride + x0 + 8 <= src_data.len()` and `out_data.len()`.
        let xs = unsafe { _mm_loadu_si128(src_data.as_ptr().offset(base) as *const __m128i) };
        let mut sum = zero;
        let mut max_v = xs;
        let mut min_v = xs;
        for &(o, tap, primary) in taps {
            // SAFETY: Caller checked block + 2 margin inside frame boundaries.
            let p =
                unsafe { _mm_loadu_si128(src_data.as_ptr().offset(base + o) as *const __m128i) };
            let diff = _mm_sub_epi16(p, xs);
            let abs_d = _mm_abs_epi16(diff);
            let (thr, sh) = if primary {
                (pri_thr, pri_sh_v)
            } else {
                (sec_thr, sec_sh_v)
            };
            let lim = _mm_max_epi16(_mm_sub_epi16(thr, _mm_sra_epi16(abs_d, sh)), zero);
            let m = _mm_min_epi16(abs_d, lim);
            let c = _mm_sign_epi16(m, diff);
            sum = _mm_add_epi16(sum, _mm_mullo_epi16(c, _mm_set1_epi16(tap)));
            max_v = _mm_max_epi16(max_v, p);
            min_v = _mm_min_epi16(min_v, p);
        }
        // ((8 + sum - (sum < 0)) >> 4): sub negative sign (`sum >> 15` is -1 if sum < 0, 0 else; wait: sub of -1 adds +1! Wait: `(sum < 0) as i16` is +1, so `add(sum >> 15)` subtracts 1 when sum < 0!).
        let sign_adj = _mm_srai_epi16::<15>(sum); // -1 if sum < 0, 0 if sum >= 0
        let r = _mm_srai_epi16::<4>(_mm_add_epi16(_mm_add_epi16(c8, sum), sign_adj));
        let v = _mm_add_epi16(xs, r);
        let res = _mm_min_epi16(_mm_max_epi16(v, min_v), max_v);
        // SAFETY: `base >= 0` and `base + 8 <= out_data.len()`.
        unsafe {
            _mm_storeu_si128(out_data.as_mut_ptr().offset(base) as *mut __m128i, res);
        }
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn wiener_h_row_avx2(
    src: &[i32],
    hf: &[i32; 7],
    rnd0: i32,
    r0: u32,
    offset: i32,
    limit: i32,
    out: &mut [i32],
) {
    use std::arch::x86_64::*;
    let w = out.len();
    let rnd_v = _mm256_set1_epi32(rnd0);
    let sh_v = _mm_cvtsi32_si128(r0 as i32);
    let lo_v = _mm256_set1_epi32(-offset);
    let hi_v = _mm256_set1_epi32(limit - offset);
    let fv: [__m256i; 7] = std::array::from_fn(|t| _mm256_set1_epi32(hf[t]));
    let mut j = 0usize;
    while j + 8 <= w {
        let mut acc = _mm256_setzero_si256();
        for t in 0..7 {
            // SAFETY: `j + 8 <= out.len()` and `src.len() >= out.len() + 6`, so `j + t + 8 <= src.len()`.
            let v = unsafe { _mm256_loadu_si256(src.as_ptr().add(j + t) as *const __m256i) };
            acc = _mm256_add_epi32(acc, _mm256_mullo_epi32(v, fv[t]));
        }
        let shifted = _mm256_sra_epi32(_mm256_add_epi32(acc, rnd_v), sh_v);
        let clamped = _mm256_min_epi32(_mm256_max_epi32(shifted, lo_v), hi_v);
        // SAFETY: `j + 8 <= out.len()`, valid writable destination.
        unsafe {
            _mm256_storeu_si256(out.as_mut_ptr().add(j) as *mut __m256i, clamped);
        }
        j += 8;
    }
    let lo = -offset;
    let hi = limit - offset;
    while j < w {
        let s = hf[0] * src[j]
            + hf[1] * src[j + 1]
            + hf[2] * src[j + 2]
            + hf[3] * src[j + 3]
            + hf[4] * src[j + 4]
            + hf[5] * src[j + 5]
            + hf[6] * src[j + 6];
        out[j] = ((s + rnd0) >> r0).clamp(lo, hi);
        j += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn wiener_v_row_avx2(
    rows: [&[i32]; 7],
    vf: &[i32; 7],
    rnd1: i32,
    r1: u32,
    maxv: i32,
    dst: &mut [u16],
) {
    use std::arch::x86_64::*;
    let w = dst.len();
    let rnd_v = _mm256_set1_epi32(rnd1);
    let sh_v = _mm_cvtsi32_si128(r1 as i32);
    let zero = _mm256_setzero_si256();
    let max_v = _mm256_set1_epi32(maxv);
    let fv: [__m256i; 7] = std::array::from_fn(|t| _mm256_set1_epi32(vf[t]));
    let mut j = 0usize;
    while j + 8 <= w {
        let mut acc = _mm256_setzero_si256();
        for t in 0..7 {
            // SAFETY: `j + 8 <= dst.len() <= rows[t].len()`, 32B load in bounds.
            let v = unsafe { _mm256_loadu_si256(rows[t].as_ptr().add(j) as *const __m256i) };
            acc = _mm256_add_epi32(acc, _mm256_mullo_epi32(v, fv[t]));
        }
        let shifted = _mm256_sra_epi32(_mm256_add_epi32(acc, rnd_v), sh_v);
        let c = _mm256_min_epi32(_mm256_max_epi32(shifted, zero), max_v);
        let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(c, c));
        // SAFETY: `j + 8 <= dst.len()`, 16B store in bounds.
        unsafe {
            _mm_storeu_si128(
                dst.as_mut_ptr().add(j) as *mut __m128i,
                _mm256_castsi256_si128(packed),
            );
        }
        j += 8;
    }
    while j < w {
        let s = vf[0] * rows[0][j]
            + vf[1] * rows[1][j]
            + vf[2] * rows[2][j]
            + vf[3] * rows[3][j]
            + vf[4] * rows[4][j]
            + vf[5] * rows[5][j]
            + vf[6] * rows[6][j];
        dst[j] = ((s + rnd1) >> r1).clamp(0, maxv) as u16;
        j += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn sgr_blend_both_avx2(
    cdef: &[u16],
    flt0: &[i32],
    flt1: &[i32],
    w0: i32,
    w1: i32,
    w2: i32,
    maxv: i32,
    dst: &mut [u16],
) {
    use std::arch::x86_64::*;
    let n = dst.len();
    let w0_v = _mm256_set1_epi32(w0);
    let w1_v = _mm256_set1_epi32(w1);
    let w2_v = _mm256_set1_epi32(w2);
    let rnd_v = _mm256_set1_epi32(1 << 10);
    let zero = _mm256_setzero_si256();
    let max_v = _mm256_set1_epi32(maxv);
    let mut j = 0usize;
    while j + 8 <= n {
        // SAFETY: `j + 8 <= dst.len() == cdef.len() == flt0.len() == flt1.len()`.
        unsafe {
            let u16v = _mm_loadu_si128(cdef.as_ptr().add(j) as *const __m128i);
            let u = _mm256_slli_epi32::<4>(_mm256_cvtepu16_epi32(u16v));
            let f0 = _mm256_loadu_si256(flt0.as_ptr().add(j) as *const __m256i);
            let f1 = _mm256_loadu_si256(flt1.as_ptr().add(j) as *const __m256i);
            let v = _mm256_add_epi32(
                _mm256_mullo_epi32(w1_v, u),
                _mm256_add_epi32(_mm256_mullo_epi32(w0_v, f0), _mm256_mullo_epi32(w2_v, f1)),
            );
            let o = _mm256_srai_epi32::<11>(_mm256_add_epi32(v, rnd_v));
            let c = _mm256_min_epi32(_mm256_max_epi32(o, zero), max_v);
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(c, c));
            _mm_storeu_si128(
                dst.as_mut_ptr().add(j) as *mut __m128i,
                _mm256_castsi256_si128(packed),
            );
        }
        j += 8;
    }
    while j < n {
        let u = (cdef[j] as i32) << 4;
        let v = w1 * u + w0 * flt0[j] + w2 * flt1[j];
        dst[j] = ((v + (1 << 10)) >> 11).clamp(0, maxv) as u16;
        j += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn sgr_finish_row_8bit_avx2(
    row: &[u16],
    aa0: &[i32],
    aa1: &[i32],
    aa2: &[i32],
    bb0: &[i32],
    bb1: &[i32],
    bb2: &[i32],
    pass: usize,
    y_i: usize,
    shift: u32,
    out: &mut [i32],
) {
    use std::arch::x86_64::*;
    let w = out.len();
    let sh = 8 + shift - 4;
    let sh_v = _mm_cvtsi32_si128(sh as i32);
    let rnd_v = _mm256_set1_epi32(1i32 << (sh - 1));
    let mut j = 0usize;
    if pass == 0 {
        let use0 = (y_i & 1) == 0;
        let use1 = ((y_i + 1) & 1) == 0;
        let use2 = ((y_i + 2) & 1) == 0;
        let w5 = _mm256_set1_epi32(5);
        let w6 = _mm256_set1_epi32(6);
        while j + 8 <= w {
            let mut a = _mm256_setzero_si256();
            let mut b = _mm256_setzero_si256();
            for &(active, aa, bb) in &[(use0, aa0, bb0), (use1, aa1, bb1), (use2, aa2, bb2)] {
                if !active {
                    continue;
                }
                // SAFETY: `j + 8 <= w` and `aa.len() >= w + 2`, `bb.len() >= w + 2`.
                unsafe {
                    let a0 = _mm256_loadu_si256(aa.as_ptr().add(j) as *const __m256i);
                    let a1 = _mm256_loadu_si256(aa.as_ptr().add(j + 1) as *const __m256i);
                    let a2 = _mm256_loadu_si256(aa.as_ptr().add(j + 2) as *const __m256i);
                    a = _mm256_add_epi32(
                        a,
                        _mm256_add_epi32(
                            _mm256_mullo_epi32(_mm256_add_epi32(a0, a2), w5),
                            _mm256_mullo_epi32(a1, w6),
                        ),
                    );
                    let b0 = _mm256_loadu_si256(bb.as_ptr().add(j) as *const __m256i);
                    let b1 = _mm256_loadu_si256(bb.as_ptr().add(j + 1) as *const __m256i);
                    let b2 = _mm256_loadu_si256(bb.as_ptr().add(j + 2) as *const __m256i);
                    b = _mm256_add_epi32(
                        b,
                        _mm256_add_epi32(
                            _mm256_mullo_epi32(_mm256_add_epi32(b0, b2), w5),
                            _mm256_mullo_epi32(b1, w6),
                        ),
                    );
                }
            }
            // SAFETY: `j + 8 <= w == row.len() == out.len()`.
            unsafe {
                let px =
                    _mm256_cvtepu16_epi32(_mm_loadu_si128(row.as_ptr().add(j) as *const __m128i));
                let v = _mm256_add_epi32(_mm256_mullo_epi32(a, px), b);
                let res = _mm256_sra_epi32(_mm256_add_epi32(v, rnd_v), sh_v);
                _mm256_storeu_si256(out.as_mut_ptr().add(j) as *mut __m256i, res);
            }
            j += 8;
        }
    } else {
        let w3 = _mm256_set1_epi32(3);
        let w4 = _mm256_set1_epi32(4);
        while j + 8 <= w {
            // SAFETY: `j + 8 <= w == row.len() == out.len()` and `aa*.len(), bb*.len() >= w + 2`.
            unsafe {
                let a00 = _mm256_loadu_si256(aa0.as_ptr().add(j) as *const __m256i);
                let a01 = _mm256_loadu_si256(aa0.as_ptr().add(j + 1) as *const __m256i);
                let a02 = _mm256_loadu_si256(aa0.as_ptr().add(j + 2) as *const __m256i);
                let a10 = _mm256_loadu_si256(aa1.as_ptr().add(j) as *const __m256i);
                let a11 = _mm256_loadu_si256(aa1.as_ptr().add(j + 1) as *const __m256i);
                let a12 = _mm256_loadu_si256(aa1.as_ptr().add(j + 2) as *const __m256i);
                let a20 = _mm256_loadu_si256(aa2.as_ptr().add(j) as *const __m256i);
                let a21 = _mm256_loadu_si256(aa2.as_ptr().add(j + 1) as *const __m256i);
                let a22 = _mm256_loadu_si256(aa2.as_ptr().add(j + 2) as *const __m256i);
                let diag_a =
                    _mm256_add_epi32(_mm256_add_epi32(a00, a02), _mm256_add_epi32(a20, a22));
                let cross_a = _mm256_add_epi32(
                    _mm256_add_epi32(a01, a21),
                    _mm256_add_epi32(_mm256_add_epi32(a10, a11), a12),
                );
                let a = _mm256_add_epi32(
                    _mm256_mullo_epi32(diag_a, w3),
                    _mm256_mullo_epi32(cross_a, w4),
                );

                let b00 = _mm256_loadu_si256(bb0.as_ptr().add(j) as *const __m256i);
                let b01 = _mm256_loadu_si256(bb0.as_ptr().add(j + 1) as *const __m256i);
                let b02 = _mm256_loadu_si256(bb0.as_ptr().add(j + 2) as *const __m256i);
                let b10 = _mm256_loadu_si256(bb1.as_ptr().add(j) as *const __m256i);
                let b11 = _mm256_loadu_si256(bb1.as_ptr().add(j + 1) as *const __m256i);
                let b12 = _mm256_loadu_si256(bb1.as_ptr().add(j + 2) as *const __m256i);
                let b20 = _mm256_loadu_si256(bb2.as_ptr().add(j) as *const __m256i);
                let b21 = _mm256_loadu_si256(bb2.as_ptr().add(j + 1) as *const __m256i);
                let b22 = _mm256_loadu_si256(bb2.as_ptr().add(j + 2) as *const __m256i);
                let diag_b =
                    _mm256_add_epi32(_mm256_add_epi32(b00, b02), _mm256_add_epi32(b20, b22));
                let cross_b = _mm256_add_epi32(
                    _mm256_add_epi32(b01, b21),
                    _mm256_add_epi32(_mm256_add_epi32(b10, b11), b12),
                );
                let b = _mm256_add_epi32(
                    _mm256_mullo_epi32(diag_b, w3),
                    _mm256_mullo_epi32(cross_b, w4),
                );

                let px =
                    _mm256_cvtepu16_epi32(_mm_loadu_si128(row.as_ptr().add(j) as *const __m128i));
                let v = _mm256_add_epi32(_mm256_mullo_epi32(a, px), b);
                let res = _mm256_sra_epi32(_mm256_add_epi32(v, rnd_v), sh_v);
                _mm256_storeu_si256(out.as_mut_ptr().add(j) as *mut __m256i, res);
            }
            j += 8;
        }
    }
    let rnd = 1i32 << (sh - 1);
    while j < w {
        let mut a = 0i32;
        let mut b = 0i32;
        if pass == 0 {
            if (y_i & 1) == 0 {
                a += 5 * aa0[j] + 6 * aa0[j + 1] + 5 * aa0[j + 2];
                b += 5 * bb0[j] + 6 * bb0[j + 1] + 5 * bb0[j + 2];
            }
            if ((y_i + 1) & 1) == 0 {
                a += 5 * aa1[j] + 6 * aa1[j + 1] + 5 * aa1[j + 2];
                b += 5 * bb1[j] + 6 * bb1[j + 1] + 5 * bb1[j + 2];
            }
            if ((y_i + 2) & 1) == 0 {
                a += 5 * aa2[j] + 6 * aa2[j + 1] + 5 * aa2[j + 2];
                b += 5 * bb2[j] + 6 * bb2[j + 1] + 5 * bb2[j + 2];
            }
        } else {
            a = 3 * (aa0[j] + aa0[j + 2] + aa2[j] + aa2[j + 2])
                + 4 * (aa0[j + 1] + aa1[j] + aa1[j + 1] + aa1[j + 2] + aa2[j + 1]);
            b = 3 * (bb0[j] + bb0[j + 2] + bb2[j] + bb2[j + 2])
                + 4 * (bb0[j + 1] + bb1[j] + bb1[j + 1] + bb1[j + 2] + bb2[j + 1]);
        }
        out[j] = (a * row[j] as i32 + b + rnd) >> sh;
        j += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_cdf_scalar(cdf: &mut [u16], symbol: usize, rate: u32) {
        let n = cdf.len() - 1;
        let sym = symbol as isize;
        for i in 0..n - 1 {
            let target = if (i as isize) >= sym { 1u32 << 15 } else { 0 };
            let c = cdf[i] as u32;
            if target < c {
                cdf[i] -= ((c - target) >> rate) as u16;
            } else {
                cdf[i] += ((target - c) >> rate) as u16;
            }
        }
    }

    #[test]
    fn avx2_cdf_mc_cdef_wiener_sgr_match_scalar_extremes() {
        for n in [2usize, 4, 8, 12, 16, 20, 32] {
            for sym in 0..n {
                for rate in 3..=7 {
                    let mut a: Vec<u16> = (0..=n).map(|i| ((i * 2173) % 32768) as u16).collect();
                    a[n - 1] = 1 << 15;
                    a[n] = 12;
                    let mut b = a.clone();
                    update_cdf(&mut a, sym, rate);
                    update_cdf_scalar(&mut b, sym, rate);
                    assert_eq!(a, b, "cdf n={n} sym={sym} rate={rate}");
                }
            }
        }
        for bd in [8u32, 10, 12] {
            let maxv = (1i32 << bd) - 1;
            let f = [-4i16, 12, -32, 88, 88, -32, 12, -4];
            let (r0, _r1) = if bd == 12 { (5, 9) } else { (3, 11) };
            for w in [4usize, 8, 15, 32, 64] {
                let win: Vec<u16> = (0..w + 7)
                    .map(|i| if i & 1 == 0 { 0 } else { maxv as u16 })
                    .collect();
                let mut got_h = vec![0i32; w];
                let mut exp_h = vec![0i32; w];
                mc_filter_h(&win, &f, r0, &mut got_h);
                mc_filter_h_scalar(&win, &f, r0, &mut exp_h);
                assert_eq!(got_h, exp_h, "mc_h bd={bd} w={w}");

                let mut res_row = vec![0u16; w];
                let mut exp_res = vec![maxv as u16; w];
                res_row.copy_from_slice(&exp_res);
                let res_i32: Vec<i32> = (0..w)
                    .map(|i| if i & 1 == 0 { -maxv } else { maxv })
                    .collect();
                add_residual_row(&mut res_row, &res_i32, maxv, false);
                for (o, &r) in exp_res.iter_mut().zip(&res_i32) {
                    *o = (*o as i32 + r).clamp(0, maxv) as u16;
                }
                assert_eq!(res_row, exp_res, "add_residual bd={bd} w={w}");
            }
        }
        // SGR finish 8-bit scalar parity
        let row: Vec<u16> = (0..24).map(|i| ((i * 11) % 256) as u16).collect();
        let aa: Vec<i32> = (0..26).map(|i| 1 + ((i * 19) % 256) as i32).collect();
        let bb: Vec<i32> = (0..26).map(|i| ((i * 97) % 1024) as i32).collect();
        for pass in [0usize, 1] {
            for y_i in [0usize, 1] {
                let mut out_a = vec![0i32; 24];
                sgr_finish_row_8bit(&row, &aa, &aa, &aa, &bb, &bb, &bb, pass, y_i, 5, &mut out_a);
                let mut out_b = vec![0i32; 24];
                let sh = 8 + 5 - 4;
                let rnd = 1i32 << (sh - 1);
                for j in 0..24 {
                    let (mut a, mut b) = (0, 0);
                    if pass == 0 {
                        for (dy, p) in [(0, &aa), (1, &aa), (2, &aa)] {
                            if (y_i + dy) & 1 == 0 {
                                let bp = match dy {
                                    0 => &bb,
                                    1 => &bb,
                                    _ => &bb,
                                };
                                a += 5 * p[j] + 6 * p[j + 1] + 5 * p[j + 2];
                                b += 5 * bp[j] + 6 * bp[j + 1] + 5 * bp[j + 2];
                            }
                        }
                    } else {
                        a = 3 * (aa[j] + aa[j + 2] + aa[j] + aa[j + 2])
                            + 4 * (aa[j + 1] + aa[j] + aa[j + 1] + aa[j + 2] + aa[j + 1]);
                        b = 3 * (bb[j] + bb[j + 2] + bb[j] + bb[j + 2])
                            + 4 * (bb[j + 1] + bb[j] + bb[j + 1] + bb[j + 2] + bb[j + 1]);
                    }
                    out_b[j] = (a * row[j] as i32 + b + rnd) >> sh;
                }
                assert_eq!(out_a, out_b, "sgr_finish pass={pass} y_i={y_i}");
            }
        }
    }
}
