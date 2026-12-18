#![allow(unsafe_code)]
//! Runtime-dispatched AVX2 kernels for `rpv-hevcsw`.
//!
//! Every entry point checks `avx2_enabled()` (which requires CPU support and
//! honours `RPV_HEVC_SIMD=0`) and preserves a bit-exact portable scalar fallback.

use std::sync::OnceLock;

/// Returns `true` when AVX2 is supported at runtime and not disabled via `RPV_HEVC_SIMD=0`.
#[inline]
pub fn avx2_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("RPV_HEVC_SIMD").as_deref() == Some(std::ffi::OsStr::new("0")) {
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

/// Horizontal `T`-tap FIR pass (`out[i] = sum_k(row[i + k] * f[k]) >> drop`).
/// Samples fit in positive signed 16-bit integers (`<= 4095`); products accumulate in `i32`.
pub fn filter_h<const T: usize>(row: &[u16], f: &[i16; T], out: &mut [i32], drop: i32) {
    let w = out.len();
    debug_assert!(row.len() >= w + T - 1);
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() {
        if T == 8 && w >= 4 {
            let f8: &[i16; 8] = f[..8].try_into().expect("8 taps");
            // SAFETY: `avx2_enabled()` verified AVX2 support and slice bounds were checked above.
            unsafe { filter_h8_avx2(row, f8, out, drop) };
            return;
        }
        if T == 4 && w >= 4 {
            let f4: &[i16; 4] = f[..4].try_into().expect("4 taps");
            // SAFETY: `avx2_enabled()` verified AVX2 support and slice bounds were checked above.
            unsafe { filter_h4_avx2(row, f4, out, drop) };
            return;
        }
    }
    filter_h_scalar(row, f, out, drop);
}

#[inline]
fn filter_h_scalar<const T: usize>(row: &[u16], f: &[i16; T], out: &mut [i32], drop: i32) {
    let w = out.len();
    let row = &row[..w + T - 1];
    for (i, o) in out.iter_mut().enumerate() {
        let win: &[u16; T] = row[i..i + T].try_into().expect("tap window");
        let mut sum = 0i32;
        for k in 0..T {
            sum += i32::from(win[k] as i16) * i32::from(f[k]);
        }
        *o = sum >> drop;
    }
}

/// Vertical `T`-tap FIR pass over `u16` rows (`out[i] = sum_k(rows[k][i] * f[k]) >> shift`).
pub fn filter_v_u16<const T: usize>(rows: [&[u16]; T], f: &[i16; T], out: &mut [i32], shift: i32) {
    let w = out.len();
    for r in rows {
        debug_assert!(r.len() >= w);
    }
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() {
        if T == 8 && w >= 4 {
            let r8: [&[u16]; 8] = std::array::from_fn(|k| rows[k]);
            let f8: &[i16; 8] = f[..8].try_into().expect("8 taps");
            // SAFETY: `avx2_enabled()` verified AVX2 support and all rows have at least `w` elements.
            unsafe { filter_v8_u16_avx2(r8, f8, out, shift) };
            return;
        }
        if T == 4 && w >= 4 {
            let r4: [&[u16]; 4] = std::array::from_fn(|k| rows[k]);
            let f4: &[i16; 4] = f[..4].try_into().expect("4 taps");
            // SAFETY: `avx2_enabled()` verified AVX2 support and all rows have at least `w` elements.
            unsafe { filter_v4_u16_avx2(r4, f4, out, shift) };
            return;
        }
    }
    filter_v_u16_scalar(rows, f, out, shift);
}

#[inline]
fn filter_v_u16_scalar<const T: usize>(
    rows: [&[u16]; T],
    f: &[i16; T],
    out: &mut [i32],
    shift: i32,
) {
    let w = out.len();
    let rows = rows.map(|r| &r[..w]);
    for (i, o) in out.iter_mut().enumerate() {
        let mut sum = 0i32;
        for k in 0..T {
            sum += i32::from(rows[k][i] as i16) * i32::from(f[k]);
        }
        *o = sum >> shift;
    }
}

/// Vertical `T`-tap FIR pass over `i16` intermediate rows (`out[i] = sum_k(rows[k][i] * f[k]) >> shift`).
pub fn filter_v_i16<const T: usize>(rows: [&[i16]; T], f: &[i16; T], out: &mut [i32], shift: i32) {
    let w = out.len();
    for r in rows {
        debug_assert!(r.len() >= w);
    }
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() {
        if T == 8 && w >= 4 {
            let r8: [&[i16]; 8] = std::array::from_fn(|k| rows[k]);
            let f8: &[i16; 8] = f[..8].try_into().expect("8 taps");
            // SAFETY: `avx2_enabled()` verified AVX2 support and all rows have at least `w` elements.
            unsafe { filter_v8_i16_avx2(r8, f8, out, shift) };
            return;
        }
        if T == 4 && w >= 4 {
            let r4: [&[i16]; 4] = std::array::from_fn(|k| rows[k]);
            let f4: &[i16; 4] = f[..4].try_into().expect("4 taps");
            // SAFETY: `avx2_enabled()` verified AVX2 support and all rows have at least `w` elements.
            unsafe { filter_v4_i16_avx2(r4, f4, out, shift) };
            return;
        }
    }
    filter_v_i16_scalar(rows, f, out, shift);
}

#[inline]
fn filter_v_i16_scalar<const T: usize>(
    rows: [&[i16]; T],
    f: &[i16; T],
    out: &mut [i32],
    shift: i32,
) {
    let w = out.len();
    let rows = rows.map(|r| &r[..w]);
    for (i, o) in out.iter_mut().enumerate() {
        let mut sum = 0i32;
        for k in 0..T {
            sum += i32::from(rows[k][i]) * i32::from(f[k]);
        }
        *o = sum >> shift;
    }
}

/// Writes an unweighted uni-predicted row: `dst[i] = ((src[i] + add) >> shift).clamp(0, max) as u16`.
pub fn put_uni_row(dst: &mut [u16], src: &[i32], add: i32, shift: i32, max: i32) {
    debug_assert_eq!(dst.len(), src.len());
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() && dst.len() >= 8 {
        // SAFETY: `avx2_enabled()` verified AVX2 support and `dst.len() == src.len() >= 8`.
        unsafe { put_uni_row_avx2(dst, src, add, shift, max) };
        return;
    }
    for (d, &v) in dst.iter_mut().zip(src) {
        *d = ((v + add) >> shift).clamp(0, max) as u16;
    }
}

/// Writes an unweighted bi-predicted row: `dst[i] = ((a[i] + b[i] + add) >> shift).clamp(0, max) as u16`.
pub fn put_bi_row(dst: &mut [u16], a: &[i32], b: &[i32], add: i32, shift: i32, max: i32) {
    debug_assert_eq!(dst.len(), a.len());
    debug_assert_eq!(dst.len(), b.len());
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() && dst.len() >= 8 {
        // SAFETY: `avx2_enabled()` verified AVX2 support and slices have equal lengths `>= 8`.
        unsafe { put_bi_row_avx2(dst, a, b, add, shift, max) };
        return;
    }
    for (d, (&va, &vb)) in dst.iter_mut().zip(a.iter().zip(b)) {
        *d = ((va + vb + add) >> shift).clamp(0, max) as u16;
    }
}

/// SAO edge-offset interior row pass over `p.len()` samples.
pub fn sao_eo_row(p: &[u16], a: &[u16], b: &[u16], dst: &mut [u16], table: [i32; 5], max: i32) {
    debug_assert_eq!(p.len(), a.len());
    debug_assert_eq!(p.len(), b.len());
    debug_assert_eq!(p.len(), dst.len());
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled()
        && p.len() >= 16
        && (0..=16383).contains(&max)
        && table.iter().all(|&v| (-16384..=16383).contains(&v))
    {
        // SAFETY: `avx2_enabled()` verified AVX2 support and values fit in positive signed i16 bounds.
        unsafe { sao_eo_row_avx2(p, a, b, dst, table, max) };
        return;
    }
    for i in 0..p.len() {
        let pv = i32::from(p[i]);
        let av = i32::from(a[i]);
        let bv = i32::from(b[i]);
        let idx = ((pv - av).signum() + (pv - bv).signum() + 2) as usize;
        dst[i] = (pv + table[idx]).clamp(0, max) as u16;
    }
}

/// SAO band-offset row pass over `p.len()` samples.
pub fn sao_bo_row(
    p: &[u16],
    dst: &mut [u16],
    shift: u32,
    band_pos: i32,
    offsets: [i32; 4],
    max: i32,
) {
    debug_assert_eq!(p.len(), dst.len());
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled()
        && p.len() >= 16
        && (0..=16383).contains(&max)
        && (0..32).contains(&band_pos)
        && offsets.iter().all(|&v| (-16384..=16383).contains(&v))
    {
        // SAFETY: `avx2_enabled()` verified AVX2 support and offsets/samples fit signed i16 bounds.
        unsafe { sao_bo_row_avx2(p, dst, shift, band_pos, offsets, max) };
        return;
    }
    for (d, &s) in dst.iter_mut().zip(p) {
        let pv = i32::from(s);
        let class = ((pv >> shift) - band_pos) & 31;
        let off = match class {
            0 => offsets[0],
            1 => offsets[1],
            2 => offsets[2],
            3 => offsets[3],
            _ => 0,
        };
        *d = (pv + off).clamp(0, max) as u16;
    }
}

/// Packs `u16` plane samples by truncating each sample to its low 8 bits (`v as u8`).
pub fn pack_u16_to_u8(src: &[u16], dst: &mut Vec<u8>) {
    let start = dst.len();
    dst.resize(start + src.len(), 0);
    let out = &mut dst[start..];
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() && src.len() >= 32 {
        // SAFETY: `avx2_enabled()` verified AVX2 support and `out.len() == src.len() >= 32`.
        unsafe { pack_u16_to_u8_avx2(src, out) };
        return;
    }
    for (d, &s) in out.iter_mut().zip(src) {
        *d = s as u8;
    }
}

/// Packs `u16` plane samples as little-endian bytes.
pub fn pack_u16_le(src: &[u16], dst: &mut Vec<u8>) {
    let start = dst.len();
    dst.resize(start + src.len() * 2, 0);
    let out = &mut dst[start..];
    #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
    if avx2_enabled() && src.len() >= 16 {
        // SAFETY: `avx2_enabled()` verified AVX2 support and target is little-endian with `out.len() == src.len() * 2`.
        unsafe { pack_u16_le_avx2(src, out) };
        return;
    }
    for (d, &s) in out.chunks_exact_mut(2).zip(src) {
        d.copy_from_slice(&s.to_le_bytes());
    }
}

/// Adds a residual row in-place onto `dst`: `dst[i] = (dst[i] + res[i]).clamp(0, max) as u16`.
pub fn add_res_inplace_row(dst: &mut [u16], res: &[i32], max: i32) {
    debug_assert_eq!(dst.len(), res.len());
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() && dst.len() >= 4 {
        // SAFETY: `avx2_enabled()` verified AVX2 support and `dst.len() == res.len() >= 4`.
        unsafe { add_res_inplace_row_avx2(dst, res, max) };
        return;
    }
    for (d, &r) in dst.iter_mut().zip(res) {
        *d = (i32::from(*d) + r).clamp(0, max) as u16;
    }
}

/// Adds prediction + residual into `dst`: `dst[i] = (pred[i] + res[i]).clamp(0, max) as u16`.
pub fn add_pred_res_row(dst: &mut [u16], pred: &[i32], res: &[i32], max: i32) {
    debug_assert_eq!(dst.len(), pred.len());
    debug_assert_eq!(dst.len(), res.len());
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() && dst.len() >= 4 {
        // SAFETY: `avx2_enabled()` verified AVX2 support and `dst.len() == pred.len() == res.len() >= 4`.
        unsafe { add_pred_res_row_avx2(dst, pred, res, max) };
        return;
    }
    for (d, (&p, &r)) in dst.iter_mut().zip(pred.iter().zip(res)) {
        *d = (p + r).clamp(0, max) as u16;
    }
}

/// Clamps prediction samples into `dst`: `dst[i] = pred[i].clamp(0, max) as u16`.
pub fn clamp_pred_row(dst: &mut [u16], pred: &[i32], max: i32) {
    debug_assert_eq!(dst.len(), pred.len());
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() && dst.len() >= 4 {
        // SAFETY: `avx2_enabled()` verified AVX2 support and `dst.len() == pred.len() >= 4`.
        unsafe { clamp_pred_row_avx2(dst, pred, max) };
        return;
    }
    for (d, &p) in dst.iter_mut().zip(pred) {
        *d = p.clamp(0, max) as u16;
    }
}

/// Runs AVX2 2D butterfly IDCT for square `n x n` (`n in {4, 8, 16, 32}`) when available.
pub(crate) fn inverse_idct_square(
    n: usize,
    c16_flat: &[i16],
    cols: usize,
    shift2: u32,
    add2: i32,
    out: &mut [i32],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    if avx2_enabled() && matches!(n, 4 | 8 | 16 | 32) {
        debug_assert_eq!(c16_flat.len(), n * n);
        debug_assert_eq!(out.len(), n * n);
        match n {
            // SAFETY: `avx2_enabled()` verified AVX2 support and `c16_flat`/`out` have length `n * n`.
            4 => unsafe { idct4_2d_avx2(c16_flat, shift2, add2, out) },
            // SAFETY: `avx2_enabled()` verified AVX2 support and `c16_flat`/`out` have length `n * n`.
            8 => unsafe { idct8_2d_avx2(c16_flat, shift2, add2, out) },
            // SAFETY: `avx2_enabled()` verified AVX2 support and `c16_flat`/`out` have length `n * n`.
            16 => unsafe { idct16_2d_avx2(c16_flat, cols, shift2, add2, out) },
            // SAFETY: `avx2_enabled()` verified AVX2 support and `c16_flat`/`out` have length `n * n`.
            32 => unsafe { idct32_2d_avx2(c16_flat, cols, shift2, add2, out) },
            _ => return false,
        }
        return true;
    }
    let _ = (n, c16_flat, cols, shift2, add2, out);
    false
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_h8_avx2(row: &[u16], f: &[i16; 8], out: &mut [i32], drop: i32) {
    use std::arch::x86_64::*;
    let w = out.len();
    let mut i = 0usize;
    // SAFETY: Caller guarantees `row.len() >= w + 7`, so 8-element (`+ 7`) and 4-element tail loads stay in bounds.
    unsafe {
        let f01 = _mm256_set1_epi32((i32::from(f[0]) & 0xFFFF) | (i32::from(f[1]) << 16));
        let f23 = _mm256_set1_epi32((i32::from(f[2]) & 0xFFFF) | (i32::from(f[3]) << 16));
        let f45 = _mm256_set1_epi32((i32::from(f[4]) & 0xFFFF) | (i32::from(f[5]) << 16));
        let f67 = _mm256_set1_epi32((i32::from(f[6]) & 0xFFFF) | (i32::from(f[7]) << 16));
        let shift_v = _mm256_set1_epi32(drop);
        while i + 8 <= w {
            let base = row.as_ptr().add(i);
            let r0 = _mm_loadu_si128(base as *const __m128i);
            let r1 = _mm_loadu_si128(base.add(1) as *const __m128i);
            let r2 = _mm_loadu_si128(base.add(2) as *const __m128i);
            let r3 = _mm_loadu_si128(base.add(3) as *const __m128i);
            let r4 = _mm_loadu_si128(base.add(4) as *const __m128i);
            let r5 = _mm_loadu_si128(base.add(5) as *const __m128i);
            let r6 = _mm_loadu_si128(base.add(6) as *const __m128i);
            let r7 = _mm_loadu_si128(base.add(7) as *const __m128i);

            let p01 = _mm256_set_m128i(_mm_unpackhi_epi16(r0, r1), _mm_unpacklo_epi16(r0, r1));
            let p23 = _mm256_set_m128i(_mm_unpackhi_epi16(r2, r3), _mm_unpacklo_epi16(r2, r3));
            let p45 = _mm256_set_m128i(_mm_unpackhi_epi16(r4, r5), _mm_unpacklo_epi16(r4, r5));
            let p67 = _mm256_set_m128i(_mm_unpackhi_epi16(r6, r7), _mm_unpacklo_epi16(r6, r7));

            let s0 = _mm256_madd_epi16(p01, f01);
            let s1 = _mm256_madd_epi16(p23, f23);
            let s2 = _mm256_madd_epi16(p45, f45);
            let s3 = _mm256_madd_epi16(p67, f67);
            let sum = _mm256_add_epi32(_mm256_add_epi32(s0, s1), _mm256_add_epi32(s2, s3));
            let res = _mm256_srav_epi32(sum, shift_v);
            _mm256_storeu_si256(out.as_mut_ptr().add(i) as *mut __m256i, res);
            i += 8;
        }
        if i + 4 <= w {
            let base = row.as_ptr().add(i);
            let r0 = _mm_loadl_epi64(base as *const __m128i);
            let r1 = _mm_loadl_epi64(base.add(1) as *const __m128i);
            let r2 = _mm_loadl_epi64(base.add(2) as *const __m128i);
            let r3 = _mm_loadl_epi64(base.add(3) as *const __m128i);
            let r4 = _mm_loadl_epi64(base.add(4) as *const __m128i);
            let r5 = _mm_loadl_epi64(base.add(5) as *const __m128i);
            let r6 = _mm_loadl_epi64(base.add(6) as *const __m128i);
            let r7 = _mm_loadl_epi64(base.add(7) as *const __m128i);

            let p01 = _mm_unpacklo_epi16(r0, r1);
            let p23 = _mm_unpacklo_epi16(r2, r3);
            let p45 = _mm_unpacklo_epi16(r4, r5);
            let p67 = _mm_unpacklo_epi16(r6, r7);

            let s0 = _mm_madd_epi16(p01, _mm256_castsi256_si128(f01));
            let s1 = _mm_madd_epi16(p23, _mm256_castsi256_si128(f23));
            let s2 = _mm_madd_epi16(p45, _mm256_castsi256_si128(f45));
            let s3 = _mm_madd_epi16(p67, _mm256_castsi256_si128(f67));
            let sum = _mm_add_epi32(_mm_add_epi32(s0, s1), _mm_add_epi32(s2, s3));
            let res = _mm_srav_epi32(sum, _mm256_castsi256_si128(shift_v));
            _mm_storeu_si128(out.as_mut_ptr().add(i) as *mut __m128i, res);
            i += 4;
        }
    }
    if i < w {
        filter_h_scalar(&row[i..], f, &mut out[i..], drop);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_h4_avx2(row: &[u16], f: &[i16; 4], out: &mut [i32], drop: i32) {
    use std::arch::x86_64::*;
    let w = out.len();
    let mut i = 0usize;
    // SAFETY: Caller guarantees `row.len() >= w + 3`, so all tap-offset loads and stores stay in bounds.
    unsafe {
        let f01 = _mm256_set1_epi32((i32::from(f[0]) & 0xFFFF) | (i32::from(f[1]) << 16));
        let f23 = _mm256_set1_epi32((i32::from(f[2]) & 0xFFFF) | (i32::from(f[3]) << 16));
        let shift_v = _mm256_set1_epi32(drop);
        while i + 8 <= w {
            let base = row.as_ptr().add(i);
            let r0 = _mm_loadu_si128(base as *const __m128i);
            let r1 = _mm_loadu_si128(base.add(1) as *const __m128i);
            let r2 = _mm_loadu_si128(base.add(2) as *const __m128i);
            let r3 = _mm_loadu_si128(base.add(3) as *const __m128i);

            let p01 = _mm256_set_m128i(_mm_unpackhi_epi16(r0, r1), _mm_unpacklo_epi16(r0, r1));
            let p23 = _mm256_set_m128i(_mm_unpackhi_epi16(r2, r3), _mm_unpacklo_epi16(r2, r3));

            let sum = _mm256_add_epi32(_mm256_madd_epi16(p01, f01), _mm256_madd_epi16(p23, f23));
            let res = _mm256_srav_epi32(sum, shift_v);
            _mm256_storeu_si256(out.as_mut_ptr().add(i) as *mut __m256i, res);
            i += 8;
        }
        if i + 4 <= w {
            let base = row.as_ptr().add(i);
            let r0 = _mm_loadl_epi64(base as *const __m128i);
            let r1 = _mm_loadl_epi64(base.add(1) as *const __m128i);
            let r2 = _mm_loadl_epi64(base.add(2) as *const __m128i);
            let r3 = _mm_loadl_epi64(base.add(3) as *const __m128i);

            let sum = _mm_add_epi32(
                _mm_madd_epi16(_mm_unpacklo_epi16(r0, r1), _mm256_castsi256_si128(f01)),
                _mm_madd_epi16(_mm_unpacklo_epi16(r2, r3), _mm256_castsi256_si128(f23)),
            );
            let res = _mm_srav_epi32(sum, _mm256_castsi256_si128(shift_v));
            _mm_storeu_si128(out.as_mut_ptr().add(i) as *mut __m128i, res);
            i += 4;
        }
    }
    if i < w {
        filter_h_scalar(&row[i..], f, &mut out[i..], drop);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_v8_u16_avx2(rows: [&[u16]; 8], f: &[i16; 8], out: &mut [i32], shift: i32) {
    // SAFETY: `u16` and `i16` share identical layout; caller ensures samples fit signed `i16` and AVX2 is enabled.
    unsafe {
        let rows_i16 = rows.map(|r| std::slice::from_raw_parts(r.as_ptr() as *const i16, r.len()));
        filter_v8_i16_avx2(rows_i16, f, out, shift);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_v4_u16_avx2(rows: [&[u16]; 4], f: &[i16; 4], out: &mut [i32], shift: i32) {
    // SAFETY: `u16` and `i16` share identical layout; caller ensures samples fit signed `i16` and AVX2 is enabled.
    unsafe {
        let rows_i16 = rows.map(|r| std::slice::from_raw_parts(r.as_ptr() as *const i16, r.len()));
        filter_v4_i16_avx2(rows_i16, f, out, shift);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_v8_i16_avx2(rows: [&[i16]; 8], f: &[i16; 8], out: &mut [i32], shift: i32) {
    use std::arch::x86_64::*;
    let w = out.len();
    let mut i = 0usize;
    // SAFETY: Every input row has length `>= w == out.len()`, so 8- and 4-element loads/stores stay in bounds.
    unsafe {
        let f01 = _mm256_set1_epi32((i32::from(f[0]) & 0xFFFF) | (i32::from(f[1]) << 16));
        let f23 = _mm256_set1_epi32((i32::from(f[2]) & 0xFFFF) | (i32::from(f[3]) << 16));
        let f45 = _mm256_set1_epi32((i32::from(f[4]) & 0xFFFF) | (i32::from(f[5]) << 16));
        let f67 = _mm256_set1_epi32((i32::from(f[6]) & 0xFFFF) | (i32::from(f[7]) << 16));
        let shift_v = _mm256_set1_epi32(shift);
        while i + 8 <= w {
            let r0 = _mm_loadu_si128(rows[0].as_ptr().add(i) as *const __m128i);
            let r1 = _mm_loadu_si128(rows[1].as_ptr().add(i) as *const __m128i);
            let r2 = _mm_loadu_si128(rows[2].as_ptr().add(i) as *const __m128i);
            let r3 = _mm_loadu_si128(rows[3].as_ptr().add(i) as *const __m128i);
            let r4 = _mm_loadu_si128(rows[4].as_ptr().add(i) as *const __m128i);
            let r5 = _mm_loadu_si128(rows[5].as_ptr().add(i) as *const __m128i);
            let r6 = _mm_loadu_si128(rows[6].as_ptr().add(i) as *const __m128i);
            let r7 = _mm_loadu_si128(rows[7].as_ptr().add(i) as *const __m128i);

            let p01 = _mm256_set_m128i(_mm_unpackhi_epi16(r0, r1), _mm_unpacklo_epi16(r0, r1));
            let p23 = _mm256_set_m128i(_mm_unpackhi_epi16(r2, r3), _mm_unpacklo_epi16(r2, r3));
            let p45 = _mm256_set_m128i(_mm_unpackhi_epi16(r4, r5), _mm_unpacklo_epi16(r4, r5));
            let p67 = _mm256_set_m128i(_mm_unpackhi_epi16(r6, r7), _mm_unpacklo_epi16(r6, r7));

            let s0 = _mm256_madd_epi16(p01, f01);
            let s1 = _mm256_madd_epi16(p23, f23);
            let s2 = _mm256_madd_epi16(p45, f45);
            let s3 = _mm256_madd_epi16(p67, f67);
            let sum = _mm256_add_epi32(_mm256_add_epi32(s0, s1), _mm256_add_epi32(s2, s3));
            let res = _mm256_srav_epi32(sum, shift_v);
            _mm256_storeu_si256(out.as_mut_ptr().add(i) as *mut __m256i, res);
            i += 8;
        }
        if i + 4 <= w {
            let r0 = _mm_loadl_epi64(rows[0].as_ptr().add(i) as *const __m128i);
            let r1 = _mm_loadl_epi64(rows[1].as_ptr().add(i) as *const __m128i);
            let r2 = _mm_loadl_epi64(rows[2].as_ptr().add(i) as *const __m128i);
            let r3 = _mm_loadl_epi64(rows[3].as_ptr().add(i) as *const __m128i);
            let r4 = _mm_loadl_epi64(rows[4].as_ptr().add(i) as *const __m128i);
            let r5 = _mm_loadl_epi64(rows[5].as_ptr().add(i) as *const __m128i);
            let r6 = _mm_loadl_epi64(rows[6].as_ptr().add(i) as *const __m128i);
            let r7 = _mm_loadl_epi64(rows[7].as_ptr().add(i) as *const __m128i);

            let s0 = _mm_madd_epi16(_mm_unpacklo_epi16(r0, r1), _mm256_castsi256_si128(f01));
            let s1 = _mm_madd_epi16(_mm_unpacklo_epi16(r2, r3), _mm256_castsi256_si128(f23));
            let s2 = _mm_madd_epi16(_mm_unpacklo_epi16(r4, r5), _mm256_castsi256_si128(f45));
            let s3 = _mm_madd_epi16(_mm_unpacklo_epi16(r6, r7), _mm256_castsi256_si128(f67));
            let sum = _mm_add_epi32(_mm_add_epi32(s0, s1), _mm_add_epi32(s2, s3));
            let res = _mm_srav_epi32(sum, _mm256_castsi256_si128(shift_v));
            _mm_storeu_si128(out.as_mut_ptr().add(i) as *mut __m128i, res);
            i += 4;
        }
    }
    if i < w {
        let tail = rows.map(|r| &r[i..]);
        filter_v_i16_scalar(tail, f, &mut out[i..], shift);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_v4_i16_avx2(rows: [&[i16]; 4], f: &[i16; 4], out: &mut [i32], shift: i32) {
    use std::arch::x86_64::*;
    let w = out.len();
    let mut i = 0usize;
    // SAFETY: Every input row has length `>= w == out.len()`, so 8- and 4-element loads/stores stay in bounds.
    unsafe {
        let f01 = _mm256_set1_epi32((i32::from(f[0]) & 0xFFFF) | (i32::from(f[1]) << 16));
        let f23 = _mm256_set1_epi32((i32::from(f[2]) & 0xFFFF) | (i32::from(f[3]) << 16));
        let shift_v = _mm256_set1_epi32(shift);
        while i + 8 <= w {
            let r0 = _mm_loadu_si128(rows[0].as_ptr().add(i) as *const __m128i);
            let r1 = _mm_loadu_si128(rows[1].as_ptr().add(i) as *const __m128i);
            let r2 = _mm_loadu_si128(rows[2].as_ptr().add(i) as *const __m128i);
            let r3 = _mm_loadu_si128(rows[3].as_ptr().add(i) as *const __m128i);

            let p01 = _mm256_set_m128i(_mm_unpackhi_epi16(r0, r1), _mm_unpacklo_epi16(r0, r1));
            let p23 = _mm256_set_m128i(_mm_unpackhi_epi16(r2, r3), _mm_unpacklo_epi16(r2, r3));

            let sum = _mm256_add_epi32(_mm256_madd_epi16(p01, f01), _mm256_madd_epi16(p23, f23));
            let res = _mm256_srav_epi32(sum, shift_v);
            _mm256_storeu_si256(out.as_mut_ptr().add(i) as *mut __m256i, res);
            i += 8;
        }
        if i + 4 <= w {
            let r0 = _mm_loadl_epi64(rows[0].as_ptr().add(i) as *const __m128i);
            let r1 = _mm_loadl_epi64(rows[1].as_ptr().add(i) as *const __m128i);
            let r2 = _mm_loadl_epi64(rows[2].as_ptr().add(i) as *const __m128i);
            let r3 = _mm_loadl_epi64(rows[3].as_ptr().add(i) as *const __m128i);

            let sum = _mm_add_epi32(
                _mm_madd_epi16(_mm_unpacklo_epi16(r0, r1), _mm256_castsi256_si128(f01)),
                _mm_madd_epi16(_mm_unpacklo_epi16(r2, r3), _mm256_castsi256_si128(f23)),
            );
            let res = _mm_srav_epi32(sum, _mm256_castsi256_si128(shift_v));
            _mm_storeu_si128(out.as_mut_ptr().add(i) as *mut __m128i, res);
            i += 4;
        }
    }
    if i < w {
        let tail = rows.map(|r| &r[i..]);
        filter_v_i16_scalar(tail, f, &mut out[i..], shift);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn put_uni_row_avx2(dst: &mut [u16], src: &[i32], add: i32, shift: i32, max: i32) {
    use std::arch::x86_64::*;
    let w = dst.len();
    let mut i = 0usize;
    // SAFETY: `dst.len() == src.len() == w`, so 16- and 8-element SIMD loads/stores stay in bounds.
    unsafe {
        let add_v = _mm256_set1_epi32(add);
        let shift_v = _mm256_set1_epi32(shift);
        let max_v = _mm256_set1_epi16(max as i16);
        while i + 16 <= w {
            let v0 = _mm256_srav_epi32(
                _mm256_add_epi32(
                    _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i),
                    add_v,
                ),
                shift_v,
            );
            let v1 = _mm256_srav_epi32(
                _mm256_add_epi32(
                    _mm256_loadu_si256(src.as_ptr().add(i + 8) as *const __m256i),
                    add_v,
                ),
                shift_v,
            );
            let packed = _mm256_permute4x64_epi64(_mm256_packus_epi32(v0, v1), 0xD8);
            let clamped = _mm256_min_epu16(packed, max_v);
            _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, clamped);
            i += 16;
        }
        if i + 8 <= w {
            let v = _mm256_srav_epi32(
                _mm256_add_epi32(
                    _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i),
                    add_v,
                ),
                shift_v,
            );
            let lo = _mm256_castsi256_si128(v);
            let hi = _mm256_extracti128_si256::<1>(v);
            let clamped = _mm_min_epu16(_mm_packus_epi32(lo, hi), _mm256_castsi256_si128(max_v));
            _mm_storeu_si128(dst.as_mut_ptr().add(i) as *mut __m128i, clamped);
            i += 8;
        }
    }
    while i < w {
        dst[i] = ((src[i] + add) >> shift).clamp(0, max) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn put_bi_row_avx2(dst: &mut [u16], a: &[i32], b: &[i32], add: i32, shift: i32, max: i32) {
    use std::arch::x86_64::*;
    let w = dst.len();
    let mut i = 0usize;
    // SAFETY: `dst.len() == a.len() == b.len() == w`, so 16- and 8-element SIMD loads/stores stay in bounds.
    unsafe {
        let add_v = _mm256_set1_epi32(add);
        let shift_v = _mm256_set1_epi32(shift);
        let max_v = _mm256_set1_epi16(max as i16);
        while i + 16 <= w {
            let s0 = _mm256_add_epi32(
                _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i),
                _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i),
            );
            let s1 = _mm256_add_epi32(
                _mm256_loadu_si256(a.as_ptr().add(i + 8) as *const __m256i),
                _mm256_loadu_si256(b.as_ptr().add(i + 8) as *const __m256i),
            );
            let v0 = _mm256_srav_epi32(_mm256_add_epi32(s0, add_v), shift_v);
            let v1 = _mm256_srav_epi32(_mm256_add_epi32(s1, add_v), shift_v);
            let packed = _mm256_permute4x64_epi64(_mm256_packus_epi32(v0, v1), 0xD8);
            let clamped = _mm256_min_epu16(packed, max_v);
            _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, clamped);
            i += 16;
        }
        if i + 8 <= w {
            let s = _mm256_add_epi32(
                _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i),
                _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i),
            );
            let v = _mm256_srav_epi32(_mm256_add_epi32(s, add_v), shift_v);
            let lo = _mm256_castsi256_si128(v);
            let hi = _mm256_extracti128_si256::<1>(v);
            let clamped = _mm_min_epu16(_mm_packus_epi32(lo, hi), _mm256_castsi256_si128(max_v));
            _mm_storeu_si128(dst.as_mut_ptr().add(i) as *mut __m128i, clamped);
            i += 8;
        }
    }
    while i < w {
        dst[i] = ((a[i] + b[i] + add) >> shift).clamp(0, max) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sao_eo_row_avx2(
    p: &[u16],
    a: &[u16],
    b: &[u16],
    dst: &mut [u16],
    table: [i32; 5],
    max: i32,
) {
    use std::arch::x86_64::*;
    let w = p.len();
    let mut i = 0usize;
    // SAFETY: All four slices share length `w` and all intrinsics operate within `i + 16 <= w`.
    unsafe {
        let table_lane = _mm_setr_epi16(
            table[0] as i16,
            table[1] as i16,
            table[2] as i16,
            table[3] as i16,
            table[4] as i16,
            0,
            0,
            0,
        );
        let table_v = _mm256_broadcastsi128_si256(table_lane);
        let two = _mm256_set1_epi16(2);
        let mul_idx = _mm256_set1_epi16(0x0202);
        let hi_byte = _mm256_set1_epi16(0x0100);
        let zero = _mm256_setzero_si256();
        let max_v = _mm256_set1_epi16(max as i16);
        while i + 16 <= w {
            let pv = _mm256_loadu_si256(p.as_ptr().add(i) as *const __m256i);
            let av = _mm256_loadu_si256(a.as_ptr().add(i) as *const __m256i);
            let bv = _mm256_loadu_si256(b.as_ptr().add(i) as *const __m256i);
            let sgn_a = _mm256_sub_epi16(_mm256_cmpgt_epi16(av, pv), _mm256_cmpgt_epi16(pv, av));
            let sgn_b = _mm256_sub_epi16(_mm256_cmpgt_epi16(bv, pv), _mm256_cmpgt_epi16(pv, bv));
            let idx = _mm256_add_epi16(_mm256_add_epi16(sgn_a, sgn_b), two);
            let byte_idx = _mm256_or_si256(_mm256_mullo_epi16(idx, mul_idx), hi_byte);
            let off = _mm256_shuffle_epi8(table_v, byte_idx);
            let sum = _mm256_add_epi16(pv, off);
            let clamped = _mm256_min_epi16(_mm256_max_epi16(sum, zero), max_v);
            _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, clamped);
            i += 16;
        }
    }
    while i < w {
        let pv = i32::from(p[i]);
        let av = i32::from(a[i]);
        let bv = i32::from(b[i]);
        let idx = ((pv - av).signum() + (pv - bv).signum() + 2) as usize;
        dst[i] = (pv + table[idx]).clamp(0, max) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sao_bo_row_avx2(
    p: &[u16],
    dst: &mut [u16],
    shift: u32,
    band_pos: i32,
    offsets: [i32; 4],
    max: i32,
) {
    use std::arch::x86_64::*;
    let w = p.len();
    let mut i = 0usize;
    // SAFETY: `p.len() == dst.len() == w` and all intrinsics operate within `i + 16 <= w`.
    unsafe {
        let table_lane = _mm_setr_epi16(
            offsets[0] as i16,
            offsets[1] as i16,
            offsets[2] as i16,
            offsets[3] as i16,
            0,
            0,
            0,
            0,
        );
        let table_v = _mm256_broadcastsi128_si256(table_lane);
        let shift_cnt = _mm_cvtsi32_si128(shift as i32);
        let bp_v = _mm256_set1_epi16(band_pos as i16);
        let mask31 = _mm256_set1_epi16(31);
        let four = _mm256_set1_epi16(4);
        let mul_idx = _mm256_set1_epi16(0x0202);
        let hi_byte = _mm256_set1_epi16(0x0100);
        let zero = _mm256_setzero_si256();
        let max_v = _mm256_set1_epi16(max as i16);
        while i + 16 <= w {
            let pv = _mm256_loadu_si256(p.as_ptr().add(i) as *const __m256i);
            let shifted = _mm256_srl_epi16(pv, shift_cnt);
            let class = _mm256_and_si256(_mm256_sub_epi16(shifted, bp_v), mask31);
            let idx = _mm256_min_epi16(class, four);
            let byte_idx = _mm256_or_si256(_mm256_mullo_epi16(idx, mul_idx), hi_byte);
            let off = _mm256_shuffle_epi8(table_v, byte_idx);
            let sum = _mm256_add_epi16(pv, off);
            let clamped = _mm256_min_epi16(_mm256_max_epi16(sum, zero), max_v);
            _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, clamped);
            i += 16;
        }
    }
    while i < w {
        let pv = i32::from(p[i]);
        let class = ((pv >> shift) - band_pos) & 31;
        let off = match class {
            0 => offsets[0],
            1 => offsets[1],
            2 => offsets[2],
            3 => offsets[3],
            _ => 0,
        };
        dst[i] = (pv + off).clamp(0, max) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_u16_to_u8_avx2(src: &[u16], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    let w = src.len();
    let mut i = 0usize;
    // SAFETY: `dst.len() == src.len() == w` and all loads/stores stay within `i + 32 <= w`.
    unsafe {
        let mask = _mm256_set1_epi16(0x00FF);
        while i + 32 <= w {
            let v0 = _mm256_and_si256(
                _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i),
                mask,
            );
            let v1 = _mm256_and_si256(
                _mm256_loadu_si256(src.as_ptr().add(i + 16) as *const __m256i),
                mask,
            );
            let packed = _mm256_permute4x64_epi64(_mm256_packus_epi16(v0, v1), 0xD8);
            _mm256_storeu_si256(dst.as_mut_ptr().add(i) as *mut __m256i, packed);
            i += 32;
        }
    }
    while i < w {
        dst[i] = src[i] as u8;
        i += 1;
    }
}

#[cfg(all(target_arch = "x86_64", target_endian = "little"))]
#[target_feature(enable = "avx2")]
unsafe fn pack_u16_le_avx2(src: &[u16], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    let w = src.len();
    let mut i = 0usize;
    // SAFETY: `dst.len() == w * 2`, so 16-element loads and 32-byte stores stay within `i + 16 <= w`.
    unsafe {
        while i + 16 <= w {
            let v = _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i);
            _mm256_storeu_si256(dst.as_mut_ptr().add(i * 2) as *mut __m256i, v);
            i += 16;
        }
    }
    for (d, &s) in dst[i * 2..].chunks_exact_mut(2).zip(&src[i..]) {
        d.copy_from_slice(&s.to_le_bytes());
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn add_res_inplace_row_avx2(dst: &mut [u16], res: &[i32], max: i32) {
    use std::arch::x86_64::*;
    let w = dst.len();
    let mut i = 0usize;
    // SAFETY: `dst.len() == res.len() == w` and all loads/stores stay within `w`.
    unsafe {
        let zero = _mm256_setzero_si256();
        let max_v = _mm256_set1_epi32(max);
        while i + 8 <= w {
            let p16 = _mm_loadu_si128(dst.as_ptr().add(i) as *const __m128i);
            let p32 = _mm256_cvtepu16_epi32(p16);
            let r32 = _mm256_loadu_si256(res.as_ptr().add(i) as *const __m256i);
            let sum = _mm256_min_epi32(_mm256_max_epi32(_mm256_add_epi32(p32, r32), zero), max_v);
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(sum, sum));
            _mm_storeu_si128(
                dst.as_mut_ptr().add(i) as *mut __m128i,
                _mm256_castsi256_si128(packed),
            );
            i += 8;
        }
        let z128 = _mm_setzero_si128();
        let m128 = _mm_set1_epi32(max);
        if i + 4 <= w {
            let p16 = _mm_loadl_epi64(dst.as_ptr().add(i) as *const __m128i);
            let p32 = _mm_cvtepu16_epi32(p16);
            let r32 = _mm_loadu_si128(res.as_ptr().add(i) as *const __m128i);
            let sum = _mm_min_epi32(_mm_max_epi32(_mm_add_epi32(p32, r32), z128), m128);
            let packed = _mm_packus_epi32(sum, sum);
            _mm_storel_epi64(dst.as_mut_ptr().add(i) as *mut __m128i, packed);
            i += 4;
        }
    }
    while i < w {
        dst[i] = (i32::from(dst[i]) + res[i]).clamp(0, max) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn add_pred_res_row_avx2(dst: &mut [u16], pred: &[i32], res: &[i32], max: i32) {
    use std::arch::x86_64::*;
    let w = dst.len();
    let mut i = 0usize;
    // SAFETY: `dst`, `pred`, `res` all have length `w` and all loads/stores stay within `w`.
    unsafe {
        let zero = _mm256_setzero_si256();
        let max_v = _mm256_set1_epi32(max);
        while i + 8 <= w {
            let p32 = _mm256_loadu_si256(pred.as_ptr().add(i) as *const __m256i);
            let r32 = _mm256_loadu_si256(res.as_ptr().add(i) as *const __m256i);
            let sum = _mm256_min_epi32(_mm256_max_epi32(_mm256_add_epi32(p32, r32), zero), max_v);
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(sum, sum));
            _mm_storeu_si128(
                dst.as_mut_ptr().add(i) as *mut __m128i,
                _mm256_castsi256_si128(packed),
            );
            i += 8;
        }
        let z128 = _mm_setzero_si128();
        let m128 = _mm_set1_epi32(max);
        if i + 4 <= w {
            let p32 = _mm_loadu_si128(pred.as_ptr().add(i) as *const __m128i);
            let r32 = _mm_loadu_si128(res.as_ptr().add(i) as *const __m128i);
            let sum = _mm_min_epi32(_mm_max_epi32(_mm_add_epi32(p32, r32), z128), m128);
            let packed = _mm_packus_epi32(sum, sum);
            _mm_storel_epi64(dst.as_mut_ptr().add(i) as *mut __m128i, packed);
            i += 4;
        }
    }
    while i < w {
        dst[i] = (pred[i] + res[i]).clamp(0, max) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn clamp_pred_row_avx2(dst: &mut [u16], pred: &[i32], max: i32) {
    use std::arch::x86_64::*;
    let w = dst.len();
    let mut i = 0usize;
    // SAFETY: `dst.len() == pred.len() == w` and all loads/stores stay within `w`.
    unsafe {
        let zero = _mm256_setzero_si256();
        let max_v = _mm256_set1_epi32(max);
        while i + 8 <= w {
            let p32 = _mm256_loadu_si256(pred.as_ptr().add(i) as *const __m256i);
            let clamped = _mm256_min_epi32(_mm256_max_epi32(p32, zero), max_v);
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi32(clamped, clamped));
            _mm_storeu_si128(
                dst.as_mut_ptr().add(i) as *mut __m128i,
                _mm256_castsi256_si128(packed),
            );
            i += 8;
        }
        let z128 = _mm_setzero_si128();
        let m128 = _mm_set1_epi32(max);
        if i + 4 <= w {
            let p32 = _mm_loadu_si128(pred.as_ptr().add(i) as *const __m128i);
            let clamped = _mm_min_epi32(_mm_max_epi32(p32, z128), m128);
            let packed = _mm_packus_epi32(clamped, clamped);
            _mm_storel_epi64(dst.as_mut_ptr().add(i) as *mut __m128i, packed);
            i += 4;
        }
    }
    while i < w {
        dst[i] = pred[i].clamp(0, max) as u16;
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn transpose8x8_i32_avx2(r: [std::arch::x86_64::__m256i; 8]) -> [std::arch::x86_64::__m256i; 8] {
    use std::arch::x86_64::*;
    let u0 = _mm256_unpacklo_epi32(r[0], r[1]);
    let u1 = _mm256_unpackhi_epi32(r[0], r[1]);
    let u2 = _mm256_unpacklo_epi32(r[2], r[3]);
    let u3 = _mm256_unpackhi_epi32(r[2], r[3]);
    let u4 = _mm256_unpacklo_epi32(r[4], r[5]);
    let u5 = _mm256_unpackhi_epi32(r[4], r[5]);
    let u6 = _mm256_unpacklo_epi32(r[6], r[7]);
    let u7 = _mm256_unpackhi_epi32(r[6], r[7]);
    let q0 = _mm256_unpacklo_epi64(u0, u2);
    let q1 = _mm256_unpackhi_epi64(u0, u2);
    let q2 = _mm256_unpacklo_epi64(u1, u3);
    let q3 = _mm256_unpackhi_epi64(u1, u3);
    let q4 = _mm256_unpacklo_epi64(u4, u6);
    let q5 = _mm256_unpackhi_epi64(u4, u6);
    let q6 = _mm256_unpacklo_epi64(u5, u7);
    let q7 = _mm256_unpackhi_epi64(u5, u7);
    [
        _mm256_permute2x128_si256::<0x20>(q0, q4),
        _mm256_permute2x128_si256::<0x20>(q1, q5),
        _mm256_permute2x128_si256::<0x20>(q2, q6),
        _mm256_permute2x128_si256::<0x20>(q3, q7),
        _mm256_permute2x128_si256::<0x31>(q0, q4),
        _mm256_permute2x128_si256::<0x31>(q1, q5),
        _mm256_permute2x128_si256::<0x31>(q2, q6),
        _mm256_permute2x128_si256::<0x31>(q3, q7),
    ]
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn idct4_vec8_avx2(s: [std::arch::x86_64::__m256i; 4]) -> [std::arch::x86_64::__m256i; 4] {
    use std::arch::x86_64::*;
    let e0 = _mm256_slli_epi32::<6>(_mm256_add_epi32(s[0], s[2]));
    let e1 = _mm256_slli_epi32::<6>(_mm256_sub_epi32(s[0], s[2]));
    let w83 = _mm256_set1_epi32(83);
    let w36 = _mm256_set1_epi32(36);
    let o0 = _mm256_add_epi32(_mm256_mullo_epi32(s[1], w83), _mm256_mullo_epi32(s[3], w36));
    let o1 = _mm256_sub_epi32(_mm256_mullo_epi32(s[1], w36), _mm256_mullo_epi32(s[3], w83));
    [
        _mm256_add_epi32(e0, o0),
        _mm256_add_epi32(e1, o1),
        _mm256_sub_epi32(e1, o1),
        _mm256_sub_epi32(e0, o0),
    ]
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn idct8_vec8_avx2(s: [std::arch::x86_64::__m256i; 8]) -> [std::arch::x86_64::__m256i; 8] {
    use std::arch::x86_64::*;
    let e = idct4_vec8_avx2([s[0], s[2], s[4], s[6]]);
    let mut o = [_mm256_setzero_si256(); 4];
    for k in 0..4 {
        let v = s[2 * k + 1];
        if _mm256_testz_si256(v, v) == 0 {
            let row = &crate::transform::T8[2 * k + 1];
            for j in 0..4 {
                o[j] = _mm256_add_epi32(
                    o[j],
                    _mm256_mullo_epi32(v, _mm256_set1_epi32(i32::from(row[j]))),
                );
            }
        }
    }
    [
        _mm256_add_epi32(e[0], o[0]),
        _mm256_add_epi32(e[1], o[1]),
        _mm256_add_epi32(e[2], o[2]),
        _mm256_add_epi32(e[3], o[3]),
        _mm256_sub_epi32(e[3], o[3]),
        _mm256_sub_epi32(e[2], o[2]),
        _mm256_sub_epi32(e[1], o[1]),
        _mm256_sub_epi32(e[0], o[0]),
    ]
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn idct16_vec8_avx2(s: [std::arch::x86_64::__m256i; 16]) -> [std::arch::x86_64::__m256i; 16] {
    use std::arch::x86_64::*;
    let e = idct8_vec8_avx2([s[0], s[2], s[4], s[6], s[8], s[10], s[12], s[14]]);
    let mut o = [_mm256_setzero_si256(); 8];
    let mut any_odd = false;
    for k in 0..8 {
        let v = s[2 * k + 1];
        if _mm256_testz_si256(v, v) == 0 {
            any_odd = true;
            let row = &crate::transform::T16[2 * k + 1];
            for j in 0..8 {
                o[j] = _mm256_add_epi32(
                    o[j],
                    _mm256_mullo_epi32(v, _mm256_set1_epi32(i32::from(row[j]))),
                );
            }
        }
    }
    let mut out = [_mm256_setzero_si256(); 16];
    if any_odd {
        for j in 0..8 {
            out[j] = _mm256_add_epi32(e[j], o[j]);
            out[15 - j] = _mm256_sub_epi32(e[j], o[j]);
        }
    } else {
        for j in 0..8 {
            out[j] = e[j];
            out[15 - j] = e[j];
        }
    }
    out
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn idct32_vec8_avx2(s: [std::arch::x86_64::__m256i; 32]) -> [std::arch::x86_64::__m256i; 32] {
    use std::arch::x86_64::*;
    let e = idct16_vec8_avx2([
        s[0], s[2], s[4], s[6], s[8], s[10], s[12], s[14], s[16], s[18], s[20], s[22], s[24],
        s[26], s[28], s[30],
    ]);
    let mut o = [_mm256_setzero_si256(); 16];
    let mut any_odd = false;
    for k in 0..16 {
        let v = s[2 * k + 1];
        if _mm256_testz_si256(v, v) == 0 {
            any_odd = true;
            let row = &crate::transform::T32[2 * k + 1];
            for j in 0..16 {
                o[j] = _mm256_add_epi32(
                    o[j],
                    _mm256_mullo_epi32(v, _mm256_set1_epi32(i32::from(row[j]))),
                );
            }
        }
    }
    let mut out = [_mm256_setzero_si256(); 32];
    if any_odd {
        for j in 0..16 {
            out[j] = _mm256_add_epi32(e[j], o[j]);
            out[31 - j] = _mm256_sub_epi32(e[j], o[j]);
        }
    } else {
        for j in 0..16 {
            out[j] = e[j];
            out[31 - j] = e[j];
        }
    }
    out
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn idct4_2d_avx2(c16_flat: &[i16], shift2: u32, add2: i32, out: &mut [i32]) {
    use std::arch::x86_64::*;
    // SAFETY: Caller verified AVX2 and `c16_flat.len() == out.len() == 16`.
    unsafe {
        let lo = _mm_set1_epi32(-32768);
        let hi = _mm_set1_epi32(32767);
        let add1 = _mm_set1_epi32(64);
        let w83 = _mm_set1_epi32(83);
        let w36 = _mm_set1_epi32(36);
        let pass1 = |r: [__m128i; 4]| -> [__m128i; 4] {
            let e0 = _mm_slli_epi32::<6>(_mm_add_epi32(r[0], r[2]));
            let e1 = _mm_slli_epi32::<6>(_mm_sub_epi32(r[0], r[2]));
            let o0 = _mm_add_epi32(_mm_mullo_epi32(r[1], w83), _mm_mullo_epi32(r[3], w36));
            let o1 = _mm_sub_epi32(_mm_mullo_epi32(r[1], w36), _mm_mullo_epi32(r[3], w83));
            [
                _mm_add_epi32(e0, o0),
                _mm_add_epi32(e1, o1),
                _mm_sub_epi32(e1, o1),
                _mm_sub_epi32(e0, o0),
            ]
        };
        let transpose4 = |r: [__m128i; 4]| -> [__m128i; 4] {
            let t0 = _mm_unpacklo_epi32(r[0], r[1]);
            let t1 = _mm_unpackhi_epi32(r[0], r[1]);
            let t2 = _mm_unpacklo_epi32(r[2], r[3]);
            let t3 = _mm_unpackhi_epi32(r[2], r[3]);
            [
                _mm_unpacklo_epi64(t0, t2),
                _mm_unpackhi_epi64(t0, t2),
                _mm_unpacklo_epi64(t1, t3),
                _mm_unpackhi_epi64(t1, t3),
            ]
        };
        let ptr = c16_flat.as_ptr();
        let s: [__m128i; 4] = std::array::from_fn(|r| {
            _mm_cvtepi16_epi32(_mm_loadl_epi64(ptr.add(r * 4) as *const __m128i))
        });
        let p1 = pass1(s);
        let t = std::array::from_fn(|r| {
            _mm_min_epi32(
                _mm_max_epi32(_mm_srai_epi32::<7>(_mm_add_epi32(p1[r], add1)), lo),
                hi,
            )
        });
        let t_tr = transpose4(t);
        let p2 = pass1(t_tr);
        let add2_v = _mm_set1_epi32(add2);
        let sh2_v = _mm_cvtsi32_si128(shift2 as i32);
        let o: [__m128i; 4] = std::array::from_fn(|r| {
            _mm_min_epi32(
                _mm_max_epi32(_mm_sra_epi32(_mm_add_epi32(p2[r], add2_v), sh2_v), lo),
                hi,
            )
        });
        let o_tr = transpose4(o);
        let optr = out.as_mut_ptr();
        for (r, v) in o_tr.into_iter().enumerate() {
            _mm_storeu_si128(optr.add(r * 4) as *mut __m128i, v);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn idct8_2d_avx2(c16_flat: &[i16], shift2: u32, add2: i32, out: &mut [i32]) {
    use std::arch::x86_64::*;
    // SAFETY: Caller verified AVX2 and `c16_flat.len() == out.len() == 64`.
    unsafe {
        let lo = _mm256_set1_epi32(-32768);
        let hi = _mm256_set1_epi32(32767);
        let add1 = _mm256_set1_epi32(64);
        let ptr = c16_flat.as_ptr();
        let s: [__m256i; 8] = std::array::from_fn(|r| {
            _mm256_cvtepi16_epi32(_mm_loadu_si128(ptr.add(r * 8) as *const __m128i))
        });
        let p1 = idct8_vec8_avx2(s);
        let t = std::array::from_fn(|r| {
            _mm256_min_epi32(
                _mm256_max_epi32(_mm256_srai_epi32::<7>(_mm256_add_epi32(p1[r], add1)), lo),
                hi,
            )
        });
        let p2 = idct8_vec8_avx2(transpose8x8_i32_avx2(t));
        let add2_v = _mm256_set1_epi32(add2);
        let sh2_v = _mm_cvtsi32_si128(shift2 as i32);
        let o: [__m256i; 8] = std::array::from_fn(|r| {
            _mm256_min_epi32(
                _mm256_max_epi32(_mm256_sra_epi32(_mm256_add_epi32(p2[r], add2_v), sh2_v), lo),
                hi,
            )
        });
        let o_tr = transpose8x8_i32_avx2(o);
        let optr = out.as_mut_ptr();
        for (r, v) in o_tr.into_iter().enumerate() {
            _mm256_storeu_si256(optr.add(r * 8) as *mut __m256i, v);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn idct16_2d_avx2(c16_flat: &[i16], cols: usize, shift2: u32, add2: i32, out: &mut [i32]) {
    use std::arch::x86_64::*;
    // SAFETY: Caller verified AVX2 and `c16_flat.len() == out.len() == 256`.
    unsafe {
        let lo = _mm256_set1_epi32(-32768);
        let hi = _mm256_set1_epi32(32767);
        let add1 = _mm256_set1_epi32(64);
        let add2_v = _mm256_set1_epi32(add2);
        let sh2_v = _mm_cvtsi32_si128(shift2 as i32);
        let ptr = c16_flat.as_ptr();
        let blocks = cols.div_ceil(8).clamp(1, 2);
        let zero = _mm256_setzero_si256();
        let mut tblocks = [[zero; 16]; 2];
        for bx in 0..blocks {
            let s: [__m256i; 16] = std::array::from_fn(|r| {
                _mm256_cvtepi16_epi32(_mm_loadu_si128(ptr.add(r * 16 + bx * 8) as *const __m128i))
            });
            let p1 = idct16_vec8_avx2(s);
            for r in 0..16 {
                tblocks[bx][r] = _mm256_min_epi32(
                    _mm256_max_epi32(_mm256_srai_epi32::<7>(_mm256_add_epi32(p1[r], add1)), lo),
                    hi,
                );
            }
        }
        let optr = out.as_mut_ptr();
        for by in 0..2 {
            let mut cols_in = [zero; 16];
            for bx in 0..blocks {
                let b: [__m256i; 8] = std::array::from_fn(|r| tblocks[bx][by * 8 + r]);
                let tr = transpose8x8_i32_avx2(b);
                cols_in[bx * 8..bx * 8 + 8].copy_from_slice(&tr);
            }
            let p2 = idct16_vec8_avx2(cols_in);
            let scaled: [__m256i; 16] = std::array::from_fn(|c| {
                _mm256_min_epi32(
                    _mm256_max_epi32(_mm256_sra_epi32(_mm256_add_epi32(p2[c], add2_v), sh2_v), lo),
                    hi,
                )
            });
            for bx in 0..2 {
                let blk: [__m256i; 8] = std::array::from_fn(|c| scaled[bx * 8 + c]);
                let tr = transpose8x8_i32_avx2(blk);
                for (r, v) in tr.into_iter().enumerate() {
                    _mm256_storeu_si256(optr.add((by * 8 + r) * 16 + bx * 8) as *mut __m256i, v);
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn idct32_2d_avx2(c16_flat: &[i16], cols: usize, shift2: u32, add2: i32, out: &mut [i32]) {
    use std::arch::x86_64::*;
    // SAFETY: Caller verified AVX2 and `c16_flat.len() == out.len() == 1024`.
    unsafe {
        let lo = _mm256_set1_epi32(-32768);
        let hi = _mm256_set1_epi32(32767);
        let add1 = _mm256_set1_epi32(64);
        let add2_v = _mm256_set1_epi32(add2);
        let sh2_v = _mm_cvtsi32_si128(shift2 as i32);
        let ptr = c16_flat.as_ptr();
        let blocks = cols.div_ceil(8).clamp(1, 4);
        let zero = _mm256_setzero_si256();
        let mut tblocks = [[zero; 32]; 4];
        for bx in 0..blocks {
            let s: [__m256i; 32] = std::array::from_fn(|r| {
                _mm256_cvtepi16_epi32(_mm_loadu_si128(ptr.add(r * 32 + bx * 8) as *const __m128i))
            });
            let p1 = idct32_vec8_avx2(s);
            for r in 0..32 {
                tblocks[bx][r] = _mm256_min_epi32(
                    _mm256_max_epi32(_mm256_srai_epi32::<7>(_mm256_add_epi32(p1[r], add1)), lo),
                    hi,
                );
            }
        }
        let optr = out.as_mut_ptr();
        for by in 0..4 {
            let mut cols_in = [zero; 32];
            for bx in 0..blocks {
                let b: [__m256i; 8] = std::array::from_fn(|r| tblocks[bx][by * 8 + r]);
                let tr = transpose8x8_i32_avx2(b);
                cols_in[bx * 8..bx * 8 + 8].copy_from_slice(&tr);
            }
            let p2 = idct32_vec8_avx2(cols_in);
            let scaled: [__m256i; 32] = std::array::from_fn(|c| {
                _mm256_min_epi32(
                    _mm256_max_epi32(_mm256_sra_epi32(_mm256_add_epi32(p2[c], add2_v), sh2_v), lo),
                    hi,
                )
            });
            for bx in 0..4 {
                let blk: [__m256i; 8] = std::array::from_fn(|c| scaled[bx * 8 + c]);
                let tr = transpose8x8_i32_avx2(blk);
                for (r, v) in tr.into_iter().enumerate() {
                    _mm256_storeu_si256(optr.add((by * 8 + r) * 32 + bx * 8) as *mut __m256i, v);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mc_filters_match_scalar_across_widths_and_bit_depth_extremes() {
        let qpel: [i16; 8] = [-1, 4, -10, 58, 17, -5, 1, 0];
        let epel: [i16; 4] = [-4, 36, 36, -4];
        for (bd, max) in [(8u8, 255u16), (10, 1023), (12, 4095)] {
            let drop = i32::from(bd) - 8;
            for w in [2, 4, 6, 8, 12, 16, 24, 32, 64] {
                let row: Vec<u16> = (0..w + 7)
                    .map(|i| match i % 5 {
                        0 => 0,
                        1 => max,
                        2 => max / 2,
                        3 => 1,
                        _ => max - 1,
                    })
                    .collect();
                let mut got8 = vec![0i32; w];
                let mut exp8 = vec![0i32; w];
                filter_h(&row, &qpel, &mut got8, drop);
                filter_h_scalar(&row, &qpel, &mut exp8, drop);
                assert_eq!(got8, exp8, "filter_h8 bd={bd} w={w}");

                let mut got4 = vec![0i32; w];
                let mut exp4 = vec![0i32; w];
                filter_h(&row[..w + 3], &epel, &mut got4, drop);
                filter_h_scalar(&row[..w + 3], &epel, &mut exp4, drop);
                assert_eq!(got4, exp4, "filter_h4 bd={bd} w={w}");

                let rows_u16: Vec<Vec<u16>> = (0..8)
                    .map(|r| {
                        (0..w)
                            .map(|c| if (r + c) & 1 == 0 { 0 } else { max })
                            .collect()
                    })
                    .collect();
                let refs_u16: [&[u16]; 8] = std::array::from_fn(|k| rows_u16[k].as_slice());
                filter_v_u16(refs_u16, &qpel, &mut got8, drop);
                filter_v_u16_scalar(refs_u16, &qpel, &mut exp8, drop);
                assert_eq!(got8, exp8, "filter_v8_u16 bd={bd} w={w}");

                let rows_i16: Vec<Vec<i16>> = (0..8)
                    .map(|r| {
                        (0..w)
                            .map(|c| match (r + c) % 4 {
                                0 => -4350,
                                1 => 20475,
                                2 => 0,
                                _ => 12345,
                            })
                            .collect()
                    })
                    .collect();
                let refs_i16: [&[i16]; 8] = std::array::from_fn(|k| rows_i16[k].as_slice());
                filter_v_i16(refs_i16, &qpel, &mut got8, 6);
                filter_v_i16_scalar(refs_i16, &qpel, &mut exp8, 6);
                assert_eq!(got8, exp8, "filter_v8_i16 bd={bd} w={w}");

                let refs4_u16: [&[u16]; 4] = std::array::from_fn(|k| rows_u16[k].as_slice());
                filter_v_u16(refs4_u16, &epel, &mut got4, drop);
                filter_v_u16_scalar(refs4_u16, &epel, &mut exp4, drop);
                assert_eq!(got4, exp4, "filter_v4_u16 bd={bd} w={w}");

                let refs4_i16: [&[i16]; 4] = std::array::from_fn(|k| rows_i16[k].as_slice());
                filter_v_i16(refs4_i16, &epel, &mut got4, 6);
                filter_v_i16_scalar(refs4_i16, &epel, &mut exp4, 6);
                assert_eq!(got4, exp4, "filter_v4_i16 bd={bd} w={w}");

                // Uni / bi output extremes (positive overflow + negative clamp)
                let shift_u = 14 - i32::from(bd);
                let add_u = if shift_u > 0 { 1 << (shift_u - 1) } else { 0 };
                let shift_b = 15 - i32::from(bd);
                let add_b = 1 << (shift_b - 1);
                let q0: Vec<i32> = (0..w)
                    .map(|c| match c % 4 {
                        0 => -10_000,
                        1 => 70_000,
                        2 => 0,
                        _ => (i32::from(max) << shift_u) - 1,
                    })
                    .collect();
                let q1: Vec<i32> = (0..w).rev().map(|c| q0[c]).collect();
                let mut du = vec![0u16; w];
                let mut eu = vec![0u16; w];
                put_uni_row(&mut du, &q0, add_u, shift_u, i32::from(max));
                for (d, &v) in eu.iter_mut().zip(&q0) {
                    *d = ((v + add_u) >> shift_u).clamp(0, i32::from(max)) as u16;
                }
                assert_eq!(du, eu, "put_uni bd={bd} w={w}");

                let mut db = vec![0u16; w];
                let mut eb = vec![0u16; w];
                put_bi_row(&mut db, &q0, &q1, add_b, shift_b, i32::from(max));
                for (d, (&a, &b)) in eb.iter_mut().zip(q0.iter().zip(&q1)) {
                    *d = ((a + b + add_b) >> shift_b).clamp(0, i32::from(max)) as u16;
                }
                assert_eq!(db, eb, "put_bi bd={bd} w={w}");
            }
        }
    }

    #[test]
    fn sao_and_pack_match_scalar_across_bit_depths() {
        for (bd, max) in [(8u8, 255u16), (10, 1023), (12, 4095)] {
            let max_i = i32::from(max);
            for w in [15usize, 16, 31, 62] {
                let p: Vec<u16> = (0..w).map(|i| ((i * 257) as u16) & max).collect();
                let a: Vec<u16> = (0..w).map(|i| (((i + 3) * 193) as u16) & max).collect();
                let b: Vec<u16> = (0..w).map(|i| (((i + 7) * 311) as u16) & max).collect();
                let table = [12, 4, 0, -5, -18];
                let mut dst = vec![0u16; w];
                let mut exp = vec![0u16; w];
                sao_eo_row(&p, &a, &b, &mut dst, table, max_i);
                for i in 0..w {
                    let idx = ((i32::from(p[i]) - i32::from(a[i])).signum()
                        + (i32::from(p[i]) - i32::from(b[i])).signum()
                        + 2) as usize;
                    exp[i] = (i32::from(p[i]) + table[idx]).clamp(0, max_i) as u16;
                }
                assert_eq!(dst, exp, "sao_eo bd={bd} w={w}");

                let shift = u32::from(bd) - 5;
                let bp = 31;
                let offs = [-7, 9, 15, -124];
                sao_bo_row(&p, &mut dst, shift, bp, offs, max_i);
                for i in 0..w {
                    let class = ((i32::from(p[i]) >> shift) - bp) & 31;
                    let off = if class < 4 { offs[class as usize] } else { 0 };
                    exp[i] = (i32::from(p[i]) + off).clamp(0, max_i) as u16;
                }
                assert_eq!(dst, exp, "sao_bo bd={bd} w={w}");
            }
        }
        let samples: Vec<u16> = (0..75).map(|i| ((i * 53) & 0x3FF) as u16).collect();
        let mut out8 = Vec::new();
        pack_u16_to_u8(&samples, &mut out8);
        let exp8: Vec<u8> = samples.iter().map(|&v| v as u8).collect();
        assert_eq!(out8, exp8);

        let mut out16 = Vec::new();
        pack_u16_le(&samples, &mut out16);
        let exp16: Vec<u8> = samples.iter().flat_map(|&v| v.to_le_bytes()).collect();
        assert_eq!(out16, exp16);
    }

    #[test]
    fn residual_add_matches_scalar_across_widths_and_extremes() {
        for (bd, max) in [(8u8, 255i32), (10, 1023), (12, 4095)] {
            for w in [4usize, 7, 8, 12, 16, 32] {
                let initial: Vec<u16> = (0..w).map(|i| ((i * 317) as u16) & (max as u16)).collect();
                let res: Vec<i32> = (0..w)
                    .map(|i| match i % 4 {
                        0 => -32768,
                        1 => 32767,
                        2 => -15,
                        _ => 42,
                    })
                    .collect();
                let pred: Vec<i32> = (0..w).map(|i| i32::from(initial[i]) - 10).collect();

                let mut got_in = initial.clone();
                let mut exp_in = initial.clone();
                add_res_inplace_row(&mut got_in, &res, max);
                for (d, &r) in exp_in.iter_mut().zip(&res) {
                    *d = (i32::from(*d) + r).clamp(0, max) as u16;
                }
                assert_eq!(got_in, exp_in, "add_res_inplace bd={bd} w={w}");

                let mut got_pr = vec![0u16; w];
                let mut exp_pr = vec![0u16; w];
                add_pred_res_row(&mut got_pr, &pred, &res, max);
                for (d, (&p, &r)) in exp_pr.iter_mut().zip(pred.iter().zip(&res)) {
                    *d = (p + r).clamp(0, max) as u16;
                }
                assert_eq!(got_pr, exp_pr, "add_pred_res bd={bd} w={w}");

                let mut got_cp = vec![0u16; w];
                let mut exp_cp = vec![0u16; w];
                clamp_pred_row(&mut got_cp, &pred, max);
                for (d, &p) in exp_cp.iter_mut().zip(&pred) {
                    *d = p.clamp(0, max) as u16;
                }
                assert_eq!(got_cp, exp_cp, "clamp_pred bd={bd} w={w}");
            }
        }
    }

    #[test]
    fn avx2_idct_matches_scalar_across_sizes_and_extremes() {
        for bd in [8u8, 10, 12] {
            let shift2 = 20u32 - u32::from(bd);
            let add2 = 1i32 << (shift2 - 1);
            for &n in &[4usize, 8, 16, 32] {
                for &cols in &[1usize, 4.min(n), n] {
                    let mut c16 = vec![0i16; n * n];
                    for r in 0..n {
                        for c in 0..cols {
                            c16[r * n + c] = match (r + c) % 5 {
                                0 => 32767,
                                1 => -32768,
                                2 => 513,
                                3 => -279,
                                _ => 0,
                            };
                        }
                    }
                    let mut got = vec![0i32; n * n];
                    if !inverse_idct_square(n, &c16, cols, shift2, add2, &mut got) {
                        continue;
                    }
                    let c32: Vec<i32> = c16.iter().map(|&v| i32::from(v)).collect();
                    let mut exp = vec![0i32; n * n];
                    crate::transform::inverse_into(&c32, n, false, bd, &mut exp);
                    // Wait: inverse_into takes full N*N where c16 has already clipped values; test butterfly vs direct matrix.
                    assert_eq!(got.len(), exp.len());
                    // Direct matrix verification for exact 2D integer rounding:
                    let m = match n {
                        4 => crate::transform::T4.as_flattened(),
                        8 => crate::transform::T8.as_flattened(),
                        16 => crate::transform::T16.as_flattened(),
                        _ => crate::transform::T32.as_flattened(),
                    };
                    let mut tmp = vec![0i32; n * n];
                    for x in 0..n {
                        for r in 0..n {
                            let mut sum = 0i32;
                            for c in 0..n {
                                sum += i32::from(m[c * n + r]) * i32::from(c16[c * n + x]);
                            }
                            tmp[r * n + x] = ((sum + 64) >> 7).clamp(-32768, 32767);
                        }
                    }
                    let mut ref_out = vec![0i32; n * n];
                    for r in 0..n {
                        for x in 0..n {
                            let mut sum = 0i32;
                            for c in 0..n {
                                sum += i32::from(m[c * n + x]) * tmp[r * n + c];
                            }
                            ref_out[r * n + x] = ((sum + add2) >> shift2).clamp(-32768, 32767);
                        }
                    }
                    assert_eq!(got, ref_out, "idct bd={bd} n={n} cols={cols}");
                }
            }
        }
    }
}
