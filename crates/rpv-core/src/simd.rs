#![allow(unsafe_code)]
//! Runtime-dispatched SIMD helpers shared across software video decoders.
//!
//! Disabled via `RPV_PACK_SIMD=0` or automatically bypassed when AVX2 is unavailable.

use std::sync::OnceLock;

/// Returns `true` when AVX2 plane packing is supported and not disabled via `RPV_PACK_SIMD=0`.
#[inline]
pub fn pack_avx2_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("RPV_PACK_SIMD").is_some_and(|v| v == "0") {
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
unsafe fn pack_u16_to_u8_raw(src: &[u16], dst: *mut u8, allow_simd: bool) {
    let len = src.len();
    let mut i = 0usize;
    #[cfg(target_arch = "x86_64")]
    if allow_simd && len >= 32 && pack_avx2_enabled() {
        // SAFETY: AVX2 availability verified; caller guarantees `dst` is writable for `len` bytes.
        i = unsafe { pack_u16_to_u8_avx2(src, dst) };
    }
    let _ = allow_simd;
    while i < len {
        // SAFETY: `i < len` and caller guarantees `dst` is valid for `len` bytes of unaligned writes.
        unsafe { dst.add(i).write(src[i] as u8) };
        i += 1;
    }
}

#[inline]
unsafe fn copy_u16_le_raw(src: &[u16], dst: *mut u8, allow_simd: bool) {
    let len = src.len();
    let mut i = 0usize;
    #[cfg(all(target_arch = "x86_64", target_endian = "little"))]
    if allow_simd && len >= 16 && pack_avx2_enabled() {
        // SAFETY: little-endian x86_64 + AVX2 verified; caller guarantees `dst` is writable for `len * 2` bytes.
        i = unsafe { copy_u16_le_avx2(src, dst) };
    }
    let _ = allow_simd;
    if i < len {
        #[cfg(target_endian = "little")]
        // SAFETY: little-endian `u16` matches `to_le_bytes`, and `dst` has `(len - i) * 2` writable bytes at `i * 2`.
        unsafe {
            std::ptr::copy_nonoverlapping(
                src.as_ptr().add(i) as *const u8,
                dst.add(i * 2),
                (len - i) * 2,
            );
        }
        #[cfg(not(target_endian = "little"))]
        for (idx, &s) in src[i..].iter().enumerate() {
            let b = s.to_le_bytes();
            // SAFETY: `i + idx < len` and caller guarantees `dst` is writable for `len * 2` bytes.
            unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), dst.add((i + idx) * 2), 2) };
        }
    }
}

/// Packs 16-bit plane samples (`bytes == 1`: low 8 bits `s as u8`; `bytes == 2`: little-endian `u16`)
/// into `dst`, respecting both `allow_simd` and `RPV_PACK_SIMD=0`.
#[inline]
pub fn pack_plane_row_with_simd(src: &[u16], dst: &mut [u8], bytes: usize, allow_simd: bool) {
    if bytes == 1 {
        assert!(dst.len() >= src.len());
        // SAFETY: `dst.len() >= src.len()` ensures `dst` is valid and non-overlapping for `src.len()` writes.
        unsafe { pack_u16_to_u8_raw(src, dst.as_mut_ptr(), allow_simd) };
    } else {
        let needed = src
            .len()
            .checked_mul(2)
            .expect("row byte count overflows usize");
        assert!(dst.len() >= needed);
        // SAFETY: `dst.len() >= src.len() * 2` ensures `dst` is valid and non-overlapping for `needed` writes.
        unsafe { copy_u16_le_raw(src, dst.as_mut_ptr(), allow_simd) };
    }
}

/// Packs 16-bit plane samples (`bytes == 1`: low 8 bits `s as u8`; `bytes == 2`: little-endian `u16`)
/// into `dst`.
#[inline]
pub fn pack_plane_row(src: &[u16], dst: &mut [u8], bytes: usize) {
    pack_plane_row_with_simd(src, dst, bytes, true);
}

/// Appends packed samples for one row directly into `dst`'s spare capacity without zero-filling first.
#[inline]
pub fn append_packed_row_with_simd(src: &[u16], dst: &mut Vec<u8>, bytes: usize, allow_simd: bool) {
    let needed = if bytes == 1 {
        src.len()
    } else {
        src.len()
            .checked_mul(2)
            .expect("row byte count overflows usize")
    };
    if needed == 0 {
        return;
    }
    let start = dst.len();
    dst.reserve(needed);
    // SAFETY: `reserve(needed)` ensures `dst.spare_capacity_mut()` covers `needed` bytes; the raw helper
    // writes every byte in `0..needed` without constructing `&mut [u8]` or reading uninitialized memory.
    unsafe {
        let out = dst.as_mut_ptr().add(start);
        if bytes == 1 {
            pack_u16_to_u8_raw(src, out, allow_simd);
        } else {
            copy_u16_le_raw(src, out, allow_simd);
        }
        dst.set_len(start + needed);
    }
}

/// Appends packed samples for one row directly into `dst`'s spare capacity without zero-filling first.
#[inline]
pub fn append_packed_row(src: &[u16], dst: &mut Vec<u8>, bytes: usize) {
    append_packed_row_with_simd(src, dst, bytes, true);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_u16_to_u8_avx2(src: &[u16], dst: *mut u8) -> usize {
    use std::arch::x86_64::*;
    let len = src.len();
    let mut i = 0usize;
    let mask = _mm256_set1_epi16(0x00FF);
    while i + 32 <= len {
        // SAFETY: `i + 32 <= len` and caller guarantees `dst` is writable for `len` bytes.
        unsafe {
            let v0 = _mm256_and_si256(
                _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i),
                mask,
            );
            let v1 = _mm256_and_si256(
                _mm256_loadu_si256(src.as_ptr().add(i + 16) as *const __m256i),
                mask,
            );
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packus_epi16(v0, v1));
            _mm256_storeu_si256(dst.add(i) as *mut __m256i, packed);
        }
        i += 32;
    }
    i
}

#[cfg(all(target_arch = "x86_64", target_endian = "little"))]
#[target_feature(enable = "avx2")]
unsafe fn copy_u16_le_avx2(src: &[u16], dst: *mut u8) -> usize {
    use std::arch::x86_64::*;
    let len = src.len();
    let mut i = 0usize;
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len` and caller guarantees `dst` is writable for `len * 2` bytes.
        unsafe {
            let v = _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i);
            _mm256_storeu_si256(dst.add(i * 2) as *mut __m256i, v);
        }
        i += 16;
    }
    i
}

/// Returns `true` when AVX2 `simple_idct` is supported and not disabled via `RPV_IDCT_SIMD=0`.
#[inline]
pub fn idct_avx2_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("RPV_IDCT_SIMD").is_some_and(|v| v == "0") {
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

/// Row DC-only fast-path behavior matching each `simple_idct` variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimpleIdctDcShortcut {
    None,
    ShiftLeft(u32),
    Add1ShiftRight1,
}

/// Exact integer constants for an 8x8 `simple_idct` variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimpleIdctParams {
    pub w: [i32; 7],
    pub row_shift: u32,
    pub row_bias: i32,
    pub col_shift: u32,
    pub col_bias: i32,
    pub col_c0_add_i16: i16,
    pub dc_shortcut: SimpleIdctDcShortcut,
    pub saturate_rows: bool,
}

pub const SIMPLE_IDCT_8BIT: SimpleIdctParams = SimpleIdctParams {
    w: [22725, 21407, 19266, 16383, 12873, 8867, 4520],
    row_shift: 11,
    row_bias: 1 << 10,
    col_shift: 20,
    col_bias: (1 << 19) / 16383,
    col_c0_add_i16: 0,
    dc_shortcut: SimpleIdctDcShortcut::ShiftLeft(3),
    saturate_rows: false,
};

pub const SIMPLE_IDCT_DNXHD_10: SimpleIdctParams = SimpleIdctParams {
    w: [22725, 21407, 19265, 16384, 12873, 8867, 4520],
    row_shift: 12,
    row_bias: 1 << 11,
    col_shift: 19,
    col_bias: (1 << 18) / 16384,
    col_c0_add_i16: 0,
    dc_shortcut: SimpleIdctDcShortcut::ShiftLeft(2),
    saturate_rows: false,
};

pub const SIMPLE_IDCT_DNXHD_12: SimpleIdctParams = SimpleIdctParams {
    w: [22725, 21407, 19265, 16384, 12873, 8867, 4520],
    row_shift: 15,
    row_bias: 1 << 14,
    col_shift: 16,
    col_bias: (1 << 15) / 16384,
    col_c0_add_i16: 0,
    dc_shortcut: SimpleIdctDcShortcut::None,
    saturate_rows: true,
};

pub const SIMPLE_IDCT_PRORES_10: SimpleIdctParams = SimpleIdctParams {
    w: [22725, 21407, 19265, 16384, 12873, 8867, 4520],
    row_shift: 15,
    row_bias: 1 << 14,
    col_shift: 18,
    col_bias: (1 << 17) / 16384,
    col_c0_add_i16: 8192,
    dc_shortcut: SimpleIdctDcShortcut::Add1ShiftRight1,
    saturate_rows: false,
};

pub const SIMPLE_IDCT_PRORES_12: SimpleIdctParams = SimpleIdctParams {
    w: [45451, 42813, 38531, 32767, 25746, 17734, 9041],
    row_shift: 16,
    row_bias: 1 << 15,
    col_shift: 17,
    col_bias: (1 << 16) / 32767,
    col_c0_add_i16: 8192,
    dc_shortcut: SimpleIdctDcShortcut::Add1ShiftRight1,
    saturate_rows: false,
};

#[inline]
fn simple_idct_1d_scalar(c: [i32; 8], c0_bias: i32, shift: u32, p: &SimpleIdctParams) -> [i32; 8] {
    let [w1, w2, w3, w4, w5, w6, w7] = p.w;
    let mut a0 = (w4 as u32).wrapping_mul((c[0] + c0_bias) as u32);
    let mut a1 = a0;
    let mut a2 = a0;
    let mut a3 = a0;

    let m_w2_c2 = (w2 as u32).wrapping_mul(c[2] as u32);
    let m_w6_c2 = (w6 as u32).wrapping_mul(c[2] as u32);
    a0 = a0.wrapping_add(m_w2_c2);
    a1 = a1.wrapping_add(m_w6_c2);
    a2 = a2.wrapping_sub(m_w6_c2);
    a3 = a3.wrapping_sub(m_w2_c2);

    let mut b0 = (w1 as u32)
        .wrapping_mul(c[1] as u32)
        .wrapping_add((w3 as u32).wrapping_mul(c[3] as u32));
    let mut b1 = (w3 as u32)
        .wrapping_mul(c[1] as u32)
        .wrapping_add((-w7 as u32).wrapping_mul(c[3] as u32));
    let mut b2 = (w5 as u32)
        .wrapping_mul(c[1] as u32)
        .wrapping_add((-w1 as u32).wrapping_mul(c[3] as u32));
    let mut b3 = (w7 as u32)
        .wrapping_mul(c[1] as u32)
        .wrapping_add((-w5 as u32).wrapping_mul(c[3] as u32));

    if c[4] != 0 || c[5] != 0 || c[6] != 0 || c[7] != 0 {
        let m_w4_c4 = (w4 as u32).wrapping_mul(c[4] as u32);
        let m_w6_c6 = (w6 as u32).wrapping_mul(c[6] as u32);
        let m_w2_c6 = (w2 as u32).wrapping_mul(c[6] as u32);
        a0 = a0.wrapping_add(m_w4_c4).wrapping_add(m_w6_c6);
        a1 = a1.wrapping_sub(m_w4_c4).wrapping_sub(m_w2_c6);
        a2 = a2.wrapping_sub(m_w4_c4).wrapping_add(m_w2_c6);
        a3 = a3.wrapping_add(m_w4_c4).wrapping_sub(m_w6_c6);

        b0 = b0
            .wrapping_add((w5 as u32).wrapping_mul(c[5] as u32))
            .wrapping_add((w7 as u32).wrapping_mul(c[7] as u32));
        b1 = b1
            .wrapping_add((-w1 as u32).wrapping_mul(c[5] as u32))
            .wrapping_add((-w5 as u32).wrapping_mul(c[7] as u32));
        b2 = b2
            .wrapping_add((w7 as u32).wrapping_mul(c[5] as u32))
            .wrapping_add((w3 as u32).wrapping_mul(c[7] as u32));
        b3 = b3
            .wrapping_add((w3 as u32).wrapping_mul(c[5] as u32))
            .wrapping_add((-w1 as u32).wrapping_mul(c[7] as u32));
    }

    [
        (a0.wrapping_add(b0) as i32) >> shift,
        (a1.wrapping_add(b1) as i32) >> shift,
        (a2.wrapping_add(b2) as i32) >> shift,
        (a3.wrapping_add(b3) as i32) >> shift,
        (a3.wrapping_sub(b3) as i32) >> shift,
        (a2.wrapping_sub(b2) as i32) >> shift,
        (a1.wrapping_sub(b1) as i32) >> shift,
        (a0.wrapping_sub(b0) as i32) >> shift,
    ]
}

fn simple_idct_8x8_scalar(block: &[i16; 64], p: &SimpleIdctParams) -> [i32; 64] {
    let mut tmp = [0i16; 64];
    for r in 0..8 {
        let base = r * 8;
        if p.dc_shortcut != SimpleIdctDcShortcut::None
            && block[base + 1..base + 8].iter().all(|&v| v == 0)
        {
            let dc = i32::from(block[base]);
            let val = match p.dc_shortcut {
                SimpleIdctDcShortcut::ShiftLeft(sh) => dc.wrapping_shl(sh) as i16,
                SimpleIdctDcShortcut::Add1ShiftRight1 => ((dc + 1) >> 1) as i16,
                SimpleIdctDcShortcut::None => unreachable!(),
            };
            tmp[base..base + 8].fill(val);
        } else {
            let row = [
                i32::from(block[base]),
                i32::from(block[base + 1]),
                i32::from(block[base + 2]),
                i32::from(block[base + 3]),
                i32::from(block[base + 4]),
                i32::from(block[base + 5]),
                i32::from(block[base + 6]),
                i32::from(block[base + 7]),
            ];
            let bias_c0 = p.row_bias;
            let [w1, w2, w3, w4, w5, w6, w7] = p.w;
            let mut a0 = (w4 as u32)
                .wrapping_mul(row[0] as u32)
                .wrapping_add(bias_c0 as u32);
            let mut a1 = a0;
            let mut a2 = a0;
            let mut a3 = a0;

            let m_w2_c2 = (w2 as u32).wrapping_mul(row[2] as u32);
            let m_w6_c2 = (w6 as u32).wrapping_mul(row[2] as u32);
            a0 = a0.wrapping_add(m_w2_c2);
            a1 = a1.wrapping_add(m_w6_c2);
            a2 = a2.wrapping_sub(m_w6_c2);
            a3 = a3.wrapping_sub(m_w2_c2);

            let mut b0 = (w1 as u32)
                .wrapping_mul(row[1] as u32)
                .wrapping_add((w3 as u32).wrapping_mul(row[3] as u32));
            let mut b1 = (w3 as u32)
                .wrapping_mul(row[1] as u32)
                .wrapping_add((-w7 as u32).wrapping_mul(row[3] as u32));
            let mut b2 = (w5 as u32)
                .wrapping_mul(row[1] as u32)
                .wrapping_add((-w1 as u32).wrapping_mul(row[3] as u32));
            let mut b3 = (w7 as u32)
                .wrapping_mul(row[1] as u32)
                .wrapping_add((-w5 as u32).wrapping_mul(row[3] as u32));

            if row[4] != 0 || row[5] != 0 || row[6] != 0 || row[7] != 0 {
                let m_w4_c4 = (w4 as u32).wrapping_mul(row[4] as u32);
                let m_w6_c6 = (w6 as u32).wrapping_mul(row[6] as u32);
                let m_w2_c6 = (w2 as u32).wrapping_mul(row[6] as u32);
                a0 = a0.wrapping_add(m_w4_c4).wrapping_add(m_w6_c6);
                a1 = a1.wrapping_sub(m_w4_c4).wrapping_sub(m_w2_c6);
                a2 = a2.wrapping_sub(m_w4_c4).wrapping_add(m_w2_c6);
                a3 = a3.wrapping_add(m_w4_c4).wrapping_sub(m_w6_c6);

                b0 = b0
                    .wrapping_add((w5 as u32).wrapping_mul(row[5] as u32))
                    .wrapping_add((w7 as u32).wrapping_mul(row[7] as u32));
                b1 = b1
                    .wrapping_add((-w1 as u32).wrapping_mul(row[5] as u32))
                    .wrapping_add((-w5 as u32).wrapping_mul(row[7] as u32));
                b2 = b2
                    .wrapping_add((w7 as u32).wrapping_mul(row[5] as u32))
                    .wrapping_add((w3 as u32).wrapping_mul(row[7] as u32));
                b3 = b3
                    .wrapping_add((w3 as u32).wrapping_mul(row[5] as u32))
                    .wrapping_add((-w1 as u32).wrapping_mul(row[7] as u32));
            }

            let out_row = [
                (a0.wrapping_add(b0) as i32) >> p.row_shift,
                (a1.wrapping_add(b1) as i32) >> p.row_shift,
                (a2.wrapping_add(b2) as i32) >> p.row_shift,
                (a3.wrapping_add(b3) as i32) >> p.row_shift,
                (a3.wrapping_sub(b3) as i32) >> p.row_shift,
                (a2.wrapping_sub(b2) as i32) >> p.row_shift,
                (a1.wrapping_sub(b1) as i32) >> p.row_shift,
                (a0.wrapping_sub(b0) as i32) >> p.row_shift,
            ];
            for k in 0..8 {
                tmp[base + k] = if p.saturate_rows {
                    out_row[k].clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
                } else {
                    out_row[k] as i16
                };
            }
        }
    }

    let mut out = [0i32; 64];
    for x in 0..8 {
        let col = [
            i32::from(tmp[x].wrapping_add(p.col_c0_add_i16)),
            i32::from(tmp[8 + x]),
            i32::from(tmp[16 + x]),
            i32::from(tmp[24 + x]),
            i32::from(tmp[32 + x]),
            i32::from(tmp[40 + x]),
            i32::from(tmp[48 + x]),
            i32::from(tmp[56 + x]),
        ];
        let res = simple_idct_1d_scalar(col, p.col_bias, p.col_shift, p);
        for y in 0..8 {
            out[y * 8 + x] = res[y];
        }
    }
    out
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn transpose8x8_i32(r: [std::arch::x86_64::__m256i; 8]) -> [std::arch::x86_64::__m256i; 8] {
    use std::arch::x86_64::*;
    let t0 = _mm256_unpacklo_epi32(r[0], r[1]);
    let t1 = _mm256_unpackhi_epi32(r[0], r[1]);
    let t2 = _mm256_unpacklo_epi32(r[2], r[3]);
    let t3 = _mm256_unpackhi_epi32(r[2], r[3]);
    let t4 = _mm256_unpacklo_epi32(r[4], r[5]);
    let t5 = _mm256_unpackhi_epi32(r[4], r[5]);
    let t6 = _mm256_unpacklo_epi32(r[6], r[7]);
    let t7 = _mm256_unpackhi_epi32(r[6], r[7]);

    let u0 = _mm256_unpacklo_epi64(t0, t2);
    let u1 = _mm256_unpackhi_epi64(t0, t2);
    let u2 = _mm256_unpacklo_epi64(t1, t3);
    let u3 = _mm256_unpackhi_epi64(t1, t3);
    let u4 = _mm256_unpacklo_epi64(t4, t6);
    let u5 = _mm256_unpackhi_epi64(t4, t6);
    let u6 = _mm256_unpacklo_epi64(t5, t7);
    let u7 = _mm256_unpackhi_epi64(t5, t7);

    [
        _mm256_permute2x128_si256::<0x20>(u0, u4),
        _mm256_permute2x128_si256::<0x20>(u1, u5),
        _mm256_permute2x128_si256::<0x20>(u2, u6),
        _mm256_permute2x128_si256::<0x20>(u3, u7),
        _mm256_permute2x128_si256::<0x31>(u0, u4),
        _mm256_permute2x128_si256::<0x31>(u1, u5),
        _mm256_permute2x128_si256::<0x31>(u2, u6),
        _mm256_permute2x128_si256::<0x31>(u3, u7),
    ]
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn simple_idct_8x8_regs_avx2(
    block: &[i16; 64],
    p: &SimpleIdctParams,
) -> [std::arch::x86_64::__m256i; 8] {
    use std::arch::x86_64::*;

    let ptr = block.as_ptr();
    // SAFETY: `block` has 64 `i16` values (`8` rows of `8`), so `ptr.add(r * 8)` reads 16 bytes in bounds for `r < 8`.
    let rows: [__m256i; 8] = std::array::from_fn(|r| unsafe {
        _mm256_cvtepi16_epi32(_mm_loadu_si128(ptr.add(r * 8) as *const __m128i))
    });
    // SAFETY: Caller has AVX2 enabled and we are inside an AVX2 target-feature function.
    let mut c = unsafe { transpose8x8_i32(rows) };

    let w1 = _mm256_set1_epi32(p.w[0]);
    let w2 = _mm256_set1_epi32(p.w[1]);
    let w3 = _mm256_set1_epi32(p.w[2]);
    let w4 = _mm256_set1_epi32(p.w[3]);
    let w5 = _mm256_set1_epi32(p.w[4]);
    let w6 = _mm256_set1_epi32(p.w[5]);
    let w7 = _mm256_set1_epi32(p.w[6]);
    let mw1 = _mm256_set1_epi32(-p.w[0]);
    let mw5 = _mm256_set1_epi32(-p.w[4]);
    let mw7 = _mm256_set1_epi32(-p.w[6]);

    // Row pass (8 rows in parallel).
    let mut a0 = _mm256_add_epi32(_mm256_mullo_epi32(w4, c[0]), _mm256_set1_epi32(p.row_bias));
    let mut a1 = a0;
    let mut a2 = a0;
    let mut a3 = a0;

    let m_w2_c2 = _mm256_mullo_epi32(w2, c[2]);
    let m_w6_c2 = _mm256_mullo_epi32(w6, c[2]);
    a0 = _mm256_add_epi32(a0, m_w2_c2);
    a1 = _mm256_add_epi32(a1, m_w6_c2);
    a2 = _mm256_sub_epi32(a2, m_w6_c2);
    a3 = _mm256_sub_epi32(a3, m_w2_c2);

    let m_w4_c4 = _mm256_mullo_epi32(w4, c[4]);
    let m_w6_c6 = _mm256_mullo_epi32(w6, c[6]);
    let m_w2_c6 = _mm256_mullo_epi32(w2, c[6]);
    a0 = _mm256_add_epi32(_mm256_add_epi32(a0, m_w4_c4), m_w6_c6);
    a1 = _mm256_sub_epi32(_mm256_sub_epi32(a1, m_w4_c4), m_w2_c6);
    a2 = _mm256_add_epi32(_mm256_sub_epi32(a2, m_w4_c4), m_w2_c6);
    a3 = _mm256_sub_epi32(_mm256_add_epi32(a3, m_w4_c4), m_w6_c6);

    let b0 = _mm256_add_epi32(
        _mm256_add_epi32(_mm256_mullo_epi32(w1, c[1]), _mm256_mullo_epi32(w3, c[3])),
        _mm256_add_epi32(_mm256_mullo_epi32(w5, c[5]), _mm256_mullo_epi32(w7, c[7])),
    );
    let b1 = _mm256_add_epi32(
        _mm256_add_epi32(_mm256_mullo_epi32(w3, c[1]), _mm256_mullo_epi32(mw7, c[3])),
        _mm256_add_epi32(_mm256_mullo_epi32(mw1, c[5]), _mm256_mullo_epi32(mw5, c[7])),
    );
    let b2 = _mm256_add_epi32(
        _mm256_add_epi32(_mm256_mullo_epi32(w5, c[1]), _mm256_mullo_epi32(mw1, c[3])),
        _mm256_add_epi32(_mm256_mullo_epi32(w7, c[5]), _mm256_mullo_epi32(w3, c[7])),
    );
    let b3 = _mm256_add_epi32(
        _mm256_add_epi32(_mm256_mullo_epi32(w7, c[1]), _mm256_mullo_epi32(mw5, c[3])),
        _mm256_add_epi32(_mm256_mullo_epi32(w3, c[5]), _mm256_mullo_epi32(mw1, c[7])),
    );

    let rshift = _mm_cvtsi32_si128(p.row_shift as i32);
    let mut row_out = [
        _mm256_sra_epi32(_mm256_add_epi32(a0, b0), rshift),
        _mm256_sra_epi32(_mm256_add_epi32(a1, b1), rshift),
        _mm256_sra_epi32(_mm256_add_epi32(a2, b2), rshift),
        _mm256_sra_epi32(_mm256_add_epi32(a3, b3), rshift),
        _mm256_sra_epi32(_mm256_sub_epi32(a3, b3), rshift),
        _mm256_sra_epi32(_mm256_sub_epi32(a2, b2), rshift),
        _mm256_sra_epi32(_mm256_sub_epi32(a1, b1), rshift),
        _mm256_sra_epi32(_mm256_sub_epi32(a0, b0), rshift),
    ];

    if p.saturate_rows {
        let lo = _mm256_set1_epi32(i32::from(i16::MIN));
        let hi = _mm256_set1_epi32(i32::from(i16::MAX));
        for v in &mut row_out {
            *v = _mm256_min_epi32(_mm256_max_epi32(*v, lo), hi);
        }
    } else {
        for v in &mut row_out {
            *v = _mm256_srai_epi32::<16>(_mm256_slli_epi32::<16>(*v));
        }
    }

    if p.dc_shortcut != SimpleIdctDcShortcut::None {
        let ac_or = _mm256_or_si256(
            _mm256_or_si256(_mm256_or_si256(c[1], c[2]), _mm256_or_si256(c[3], c[4])),
            _mm256_or_si256(_mm256_or_si256(c[5], c[6]), c[7]),
        );
        let dc_mask = _mm256_cmpeq_epi32(ac_or, _mm256_setzero_si256());
        let dc_val = match p.dc_shortcut {
            SimpleIdctDcShortcut::ShiftLeft(sh) => {
                let shifted = _mm256_sll_epi32(c[0], _mm_cvtsi32_si128(sh as i32));
                _mm256_srai_epi32::<16>(_mm256_slli_epi32::<16>(shifted))
            }
            SimpleIdctDcShortcut::Add1ShiftRight1 => {
                let shifted = _mm256_srai_epi32::<1>(_mm256_add_epi32(c[0], _mm256_set1_epi32(1)));
                _mm256_srai_epi32::<16>(_mm256_slli_epi32::<16>(shifted))
            }
            SimpleIdctDcShortcut::None => unreachable!(),
        };
        for v in &mut row_out {
            *v = _mm256_blendv_epi8(*v, dc_val, dc_mask);
        }
    }

    // Column pass (8 columns in parallel).
    // SAFETY: Inside an AVX2 target-feature function.
    c = unsafe { transpose8x8_i32(row_out) };
    if p.col_c0_add_i16 != 0 {
        let added = _mm256_add_epi32(c[0], _mm256_set1_epi32(i32::from(p.col_c0_add_i16)));
        c[0] = _mm256_srai_epi32::<16>(_mm256_slli_epi32::<16>(added));
    }

    let c0_biased = _mm256_add_epi32(c[0], _mm256_set1_epi32(p.col_bias));
    let mut ca0 = _mm256_mullo_epi32(w4, c0_biased);
    let mut ca1 = ca0;
    let mut ca2 = ca0;
    let mut ca3 = ca0;

    let cm_w2_c2 = _mm256_mullo_epi32(w2, c[2]);
    let cm_w6_c2 = _mm256_mullo_epi32(w6, c[2]);
    ca0 = _mm256_add_epi32(ca0, cm_w2_c2);
    ca1 = _mm256_add_epi32(ca1, cm_w6_c2);
    ca2 = _mm256_sub_epi32(ca2, cm_w6_c2);
    ca3 = _mm256_sub_epi32(ca3, cm_w2_c2);

    let cm_w4_c4 = _mm256_mullo_epi32(w4, c[4]);
    let cm_w6_c6 = _mm256_mullo_epi32(w6, c[6]);
    let cm_w2_c6 = _mm256_mullo_epi32(w2, c[6]);
    ca0 = _mm256_add_epi32(_mm256_add_epi32(ca0, cm_w4_c4), cm_w6_c6);
    ca1 = _mm256_sub_epi32(_mm256_sub_epi32(ca1, cm_w4_c4), cm_w2_c6);
    ca2 = _mm256_add_epi32(_mm256_sub_epi32(ca2, cm_w4_c4), cm_w2_c6);
    ca3 = _mm256_sub_epi32(_mm256_add_epi32(ca3, cm_w4_c4), cm_w6_c6);

    let cb0 = _mm256_add_epi32(
        _mm256_add_epi32(_mm256_mullo_epi32(w1, c[1]), _mm256_mullo_epi32(w3, c[3])),
        _mm256_add_epi32(_mm256_mullo_epi32(w5, c[5]), _mm256_mullo_epi32(w7, c[7])),
    );
    let cb1 = _mm256_add_epi32(
        _mm256_add_epi32(_mm256_mullo_epi32(w3, c[1]), _mm256_mullo_epi32(mw7, c[3])),
        _mm256_add_epi32(_mm256_mullo_epi32(mw1, c[5]), _mm256_mullo_epi32(mw5, c[7])),
    );
    let cb2 = _mm256_add_epi32(
        _mm256_add_epi32(_mm256_mullo_epi32(w5, c[1]), _mm256_mullo_epi32(mw1, c[3])),
        _mm256_add_epi32(_mm256_mullo_epi32(w7, c[5]), _mm256_mullo_epi32(w3, c[7])),
    );
    let cb3 = _mm256_add_epi32(
        _mm256_add_epi32(_mm256_mullo_epi32(w7, c[1]), _mm256_mullo_epi32(mw5, c[3])),
        _mm256_add_epi32(_mm256_mullo_epi32(w3, c[5]), _mm256_mullo_epi32(mw1, c[7])),
    );

    let cshift = _mm_cvtsi32_si128(p.col_shift as i32);
    [
        _mm256_sra_epi32(_mm256_add_epi32(ca0, cb0), cshift),
        _mm256_sra_epi32(_mm256_add_epi32(ca1, cb1), cshift),
        _mm256_sra_epi32(_mm256_add_epi32(ca2, cb2), cshift),
        _mm256_sra_epi32(_mm256_add_epi32(ca3, cb3), cshift),
        _mm256_sra_epi32(_mm256_sub_epi32(ca3, cb3), cshift),
        _mm256_sra_epi32(_mm256_sub_epi32(ca2, cb2), cshift),
        _mm256_sra_epi32(_mm256_sub_epi32(ca1, cb1), cshift),
        _mm256_sra_epi32(_mm256_sub_epi32(ca0, cb0), cshift),
    ]
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn simple_idct_8x8_avx2(block: &[i16; 64], p: &SimpleIdctParams) -> [i32; 64] {
    use std::arch::x86_64::*;
    // SAFETY: Caller guarantees AVX2 is enabled; `block` is `[i16; 64]`.
    let cols = unsafe { simple_idct_8x8_regs_avx2(block, p) };
    let mut out = [0i32; 64];
    let optr = out.as_mut_ptr();
    for (y, row) in cols.into_iter().enumerate() {
        // SAFETY: `y < 8` and `out` has 64 `i32` slots (`8` rows of 8).
        unsafe { _mm256_storeu_si256(optr.add(y * 8) as *mut __m256i, row) };
    }
    out
}

/// Computes an exact 8x8 2D `simple_idct` with runtime AVX2 dispatch (`RPV_IDCT_SIMD=0` falls back to scalar).
#[inline]
pub fn simple_idct_8x8_with_simd(
    block: &[i16; 64],
    p: &SimpleIdctParams,
    allow_simd: bool,
) -> [i32; 64] {
    #[cfg(target_arch = "x86_64")]
    if allow_simd && idct_avx2_enabled() {
        // SAFETY: Runtime check verified AVX2 support; `block` is a fixed `[i16; 64]`.
        return unsafe { simple_idct_8x8_avx2(block, p) };
    }
    let _ = allow_simd;
    simple_idct_8x8_scalar(block, p)
}

/// Computes an exact 8x8 2D `simple_idct` with runtime AVX2 dispatch (`RPV_IDCT_SIMD=0` falls back to scalar).
#[inline]
pub fn simple_idct_8x8(block: &[i16; 64], p: &SimpleIdctParams) -> [i32; 64] {
    simple_idct_8x8_with_simd(block, p, true)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn simple_idct_put_u8_avx2(block: &[i16; 64], dest: &mut [u8], stride: usize) {
    use std::arch::x86_64::*;
    // SAFETY: Caller guarantees AVX2 is enabled and `dest.len() >= stride * 7 + 8` with `stride >= 8`.
    let cols = unsafe { simple_idct_8x8_regs_avx2(block, &SIMPLE_IDCT_8BIT) };
    let ptr = dest.as_mut_ptr();
    for (y, row) in cols.into_iter().enumerate() {
        let lo = _mm256_castsi256_si128(row);
        let hi = _mm256_extracti128_si256::<1>(row);
        let i16s = _mm_packs_epi32(lo, hi);
        let u8s = _mm_packus_epi16(i16s, i16s);
        // SAFETY: `y < 8` and caller checked `dest.len() >= stride * 7 + 8`.
        unsafe { _mm_storel_epi64(ptr.add(y * stride) as *mut __m128i, u8s) };
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn simple_idct_add_u8_avx2(block: &[i16; 64], dest: &mut [u8], stride: usize) {
    use std::arch::x86_64::*;
    // SAFETY: Caller guarantees AVX2 is enabled and `dest.len() >= stride * 7 + 8` with `stride >= 8`.
    let cols = unsafe { simple_idct_8x8_regs_avx2(block, &SIMPLE_IDCT_8BIT) };
    let ptr = dest.as_mut_ptr();
    for (y, row) in cols.into_iter().enumerate() {
        // SAFETY: `y < 8` and caller checked `dest.len() >= stride * 7 + 8`.
        unsafe {
            let dst_ptr = ptr.add(y * stride);
            let cur = _mm_loadl_epi64(dst_ptr as *const __m128i);
            let cur32 = _mm256_cvtepu8_epi32(cur);
            let sum = _mm256_add_epi32(cur32, row);
            let lo = _mm256_castsi256_si128(sum);
            let hi = _mm256_extracti128_si256::<1>(sum);
            let i16s = _mm_packs_epi32(lo, hi);
            let u8s = _mm_packus_epi16(i16s, i16s);
            _mm_storel_epi64(dst_ptr as *mut __m128i, u8s);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn simple_idct_put_u16_clipped_avx2(
    block: &[i16; 64],
    p: &SimpleIdctParams,
    dest: &mut [u16],
    stride: usize,
    min: i32,
    max: i32,
    wrap_i16_before_clamp: bool,
) {
    use std::arch::x86_64::*;
    // SAFETY: Caller guarantees AVX2 is enabled and `dest.len() >= stride * 7 + 8` with `stride >= 8`.
    let cols = unsafe { simple_idct_8x8_regs_avx2(block, p) };
    let vmin = _mm256_set1_epi32(min);
    let vmax = _mm256_set1_epi32(max);
    let ptr = dest.as_mut_ptr();
    for (y, mut row) in cols.into_iter().enumerate() {
        if wrap_i16_before_clamp {
            row = _mm256_srai_epi32::<16>(_mm256_slli_epi32::<16>(row));
        }
        let clamped = _mm256_min_epi32(_mm256_max_epi32(row, vmin), vmax);
        let lo = _mm256_castsi256_si128(clamped);
        let hi = _mm256_extracti128_si256::<1>(clamped);
        let packed = _mm_packus_epi32(lo, hi);
        // SAFETY: `y < 8` and caller checked `dest.len() >= stride * 7 + 8`.
        unsafe { _mm_storeu_si128(ptr.add(y * stride) as *mut __m128i, packed) };
    }
}

/// Runs `SIMPLE_IDCT_8BIT` and overwrites an 8x8 `u8` block clipped to `[0, 255]`.
#[inline]
pub fn simple_idct_put_u8_with_simd(
    block: &[i16; 64],
    dest: &mut [u8],
    stride: usize,
    allow_simd: bool,
) {
    let needed = stride
        .checked_mul(7)
        .and_then(|v| v.checked_add(8))
        .expect("block stride overflows usize");
    assert!(stride >= 8 && dest.len() >= needed);
    #[cfg(target_arch = "x86_64")]
    if allow_simd && idct_avx2_enabled() {
        // SAFETY: `stride >= 8 && dest.len() >= needed` ensures each row's 8-byte store is in bounds, and AVX2 was verified.
        unsafe { simple_idct_put_u8_avx2(block, dest, stride) };
        return;
    }
    let _ = allow_simd;
    let out = simple_idct_8x8_scalar(block, &SIMPLE_IDCT_8BIT);
    for y in 0..8 {
        let row = &mut dest[y * stride..y * stride + 8];
        for x in 0..8 {
            row[x] = out[y * 8 + x].clamp(0, 255) as u8;
        }
    }
}

/// Runs `SIMPLE_IDCT_8BIT` and overwrites an 8x8 `u8` block clipped to `[0, 255]`.
#[inline]
pub fn simple_idct_put_u8(block: &[i16; 64], dest: &mut [u8], stride: usize) {
    simple_idct_put_u8_with_simd(block, dest, stride, true);
}

/// Runs `SIMPLE_IDCT_8BIT` and adds the residual to an 8x8 `u8` block clipped to `[0, 255]`.
#[inline]
pub fn simple_idct_add_u8_with_simd(
    block: &[i16; 64],
    dest: &mut [u8],
    stride: usize,
    allow_simd: bool,
) {
    let needed = stride
        .checked_mul(7)
        .and_then(|v| v.checked_add(8))
        .expect("block stride overflows usize");
    assert!(stride >= 8 && dest.len() >= needed);
    #[cfg(target_arch = "x86_64")]
    if allow_simd && idct_avx2_enabled() {
        // SAFETY: `stride >= 8 && dest.len() >= needed` ensures each row's 8-byte load/store is in bounds, and AVX2 was verified.
        unsafe { simple_idct_add_u8_avx2(block, dest, stride) };
        return;
    }
    let _ = allow_simd;
    let out = simple_idct_8x8_scalar(block, &SIMPLE_IDCT_8BIT);
    for y in 0..8 {
        let row = &mut dest[y * stride..y * stride + 8];
        for x in 0..8 {
            row[x] = (i32::from(row[x]) + out[y * 8 + x]).clamp(0, 255) as u8;
        }
    }
}

/// Runs `SIMPLE_IDCT_8BIT` and adds the residual to an 8x8 `u8` block clipped to `[0, 255]`.
#[inline]
pub fn simple_idct_add_u8(block: &[i16; 64], dest: &mut [u8], stride: usize) {
    simple_idct_add_u8_with_simd(block, dest, stride, true);
}

/// Runs `simple_idct` with `p`, optionally wraps outputs through `i16`, clamps to `[min, max]` (`0 <= min <= max <= 65535`),
/// and writes the 8x8 `u16` block to `dest` with `stride`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn simple_idct_put_u16_clipped_with_simd(
    block: &[i16; 64],
    p: &SimpleIdctParams,
    dest: &mut [u16],
    stride: usize,
    min: i32,
    max: i32,
    wrap_i16_before_clamp: bool,
    allow_simd: bool,
) {
    assert!(min >= 0 && max <= i32::from(u16::MAX) && min <= max);
    let needed = stride
        .checked_mul(7)
        .and_then(|v| v.checked_add(8))
        .expect("block stride overflows usize");
    assert!(stride >= 8 && dest.len() >= needed);
    #[cfg(target_arch = "x86_64")]
    if allow_simd && idct_avx2_enabled() {
        // SAFETY: `stride >= 8 && dest.len() >= needed` ensures each row's 16-byte store is in bounds, `[min, max]` fits `u16`, and AVX2 was verified.
        unsafe {
            simple_idct_put_u16_clipped_avx2(
                block,
                p,
                dest,
                stride,
                min,
                max,
                wrap_i16_before_clamp,
            )
        };
        return;
    }
    let _ = allow_simd;
    let out = simple_idct_8x8_scalar(block, p);
    for y in 0..8 {
        let row = &mut dest[y * stride..y * stride + 8];
        for x in 0..8 {
            let v = out[y * 8 + x];
            let v = if wrap_i16_before_clamp {
                i32::from(v as i16)
            } else {
                v
            };
            row[x] = v.clamp(min, max) as u16;
        }
    }
}

/// Runs `simple_idct` with `p`, optionally wraps outputs through `i16`, clamps to `[min, max]`, and stores 8x8 `u16`.
#[inline]
pub fn simple_idct_put_u16_clipped(
    block: &[i16; 64],
    p: &SimpleIdctParams,
    dest: &mut [u16],
    stride: usize,
    min: i32,
    max: i32,
    wrap_i16_before_clamp: bool,
) {
    simple_idct_put_u16_clipped_with_simd(
        block,
        p,
        dest,
        stride,
        min,
        max,
        wrap_i16_before_clamp,
        true,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_plane_row_matches_scalar_across_lengths_and_extremes() {
        let extremes = [0u16, 1, 255, 256, 511, 1023, 4095, 32767, 32768, u16::MAX];
        for len in 0..=65 {
            let src: Vec<u16> = (0..len)
                .map(|i| extremes[i % extremes.len()].wrapping_add(i as u16))
                .collect();

            let mut dst1_simd = vec![0xAAu8; len + 7];
            let mut dst1_scalar = vec![0xAAu8; len + 7];
            pack_plane_row_with_simd(&src, &mut dst1_simd, 1, true);
            pack_plane_row_with_simd(&src, &mut dst1_scalar, 1, false);
            assert_eq!(dst1_simd, dst1_scalar, "8-bit mismatch at len={len}");

            let mut vec1_simd = vec![0x55u8];
            let mut vec1_scalar = vec![0x55u8];
            append_packed_row_with_simd(&src, &mut vec1_simd, 1, true);
            append_packed_row_with_simd(&src, &mut vec1_scalar, 1, false);
            assert_eq!(vec1_simd, vec1_scalar, "8-bit append mismatch at len={len}");

            let mut dst2_simd = vec![0xAAu8; len * 2 + 5];
            let mut dst2_scalar = vec![0xAAu8; len * 2 + 5];
            pack_plane_row_with_simd(&src, &mut dst2_simd, 2, true);
            pack_plane_row_with_simd(&src, &mut dst2_scalar, 2, false);
            assert_eq!(dst2_simd, dst2_scalar, "16-bit mismatch at len={len}");

            let mut vec2_simd = vec![0x55u8];
            let mut vec2_scalar = vec![0x55u8];
            append_packed_row_with_simd(&src, &mut vec2_simd, 2, true);
            append_packed_row_with_simd(&src, &mut vec2_scalar, 2, false);
            assert_eq!(
                vec2_simd, vec2_scalar,
                "16-bit append mismatch at len={len}"
            );
        }
    }

    #[test]
    fn simple_idct_8x8_avx2_matches_scalar_bit_for_bit_across_all_profiles() {
        let profiles = [
            ("bit8", SIMPLE_IDCT_8BIT),
            ("dnxhd_10", SIMPLE_IDCT_DNXHD_10),
            ("dnxhd_12", SIMPLE_IDCT_DNXHD_12),
            ("prores_10", SIMPLE_IDCT_PRORES_10),
            ("prores_12", SIMPLE_IDCT_PRORES_12),
        ];
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        let mut next_i16 = || -> i16 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as i16
        };

        for (name, params) in profiles {
            // 1. All-zero block and DC-only extremes (including wrapping around i16 bounds).
            for dc in [
                0i16,
                1,
                -1,
                1023,
                -1024,
                4095,
                -4096,
                8192,
                -8192,
                i16::MAX,
                i16::MIN,
            ] {
                let mut blk = [0i16; 64];
                blk[0] = dc;
                let simd = simple_idct_8x8_with_simd(&blk, &params, true);
                let scalar = simple_idct_8x8_with_simd(&blk, &params, false);
                assert_eq!(simd, scalar, "{name} DC={dc} mismatch");

                // Single row with DC-only + other rows with AC.
                blk[9] = dc;
                blk[63] = -dc.wrapping_sub(1);
                let simd = simple_idct_8x8_with_simd(&blk, &params, true);
                let scalar = simple_idct_8x8_with_simd(&blk, &params, false);
                assert_eq!(simd, scalar, "{name} mixed DC/AC={dc} mismatch");
            }

            // 2. Single-coefficient impulses at every position (positive & negative).
            for pos in 0..64 {
                for val in [2047i16, -2048, i16::MAX, i16::MIN] {
                    let mut blk = [0i16; 64];
                    blk[pos] = val;
                    let simd = simple_idct_8x8_with_simd(&blk, &params, true);
                    let scalar = simple_idct_8x8_with_simd(&blk, &params, false);
                    assert_eq!(simd, scalar, "{name} impulse pos={pos} val={val} mismatch");
                }
            }

            // 3. 200 dense/sparse random coefficient blocks.
            for case in 0..200 {
                let mut blk = [0i16; 64];
                for v in &mut blk {
                    let raw = next_i16();
                    *v = match case % 4 {
                        0 => raw >> 4,
                        1 => raw,
                        2 => {
                            if (raw & 3) == 0 {
                                raw >> 3
                            } else {
                                0
                            }
                        }
                        _ => {
                            if (raw & 1) == 0 {
                                i16::MAX
                            } else {
                                i16::MIN
                            }
                        }
                    };
                }
                let simd = simple_idct_8x8_with_simd(&blk, &params, true);
                let scalar = simple_idct_8x8_with_simd(&blk, &params, false);
                assert_eq!(simd, scalar, "{name} random case={case} mismatch");
            }
        }
    }

    #[test]
    fn simple_idct_put_and_add_helpers_match_scalar_bit_for_bit() {
        let mut seed = 0xCAFE_BABE_1357_2468u64;
        let mut next_u16 = || -> u16 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u16
        };
        for case in 0..66 {
            let mut blk = if case == 64 {
                [i16::MAX; 64]
            } else if case == 65 {
                [i16::MIN; 64]
            } else {
                [0i16; 64]
            };
            if case < 64 {
                for v in &mut blk {
                    *v = (next_u16() as i16) >> (case % 5);
                }
            }
            let stride = 12;
            let mut simd_u8 = vec![0xAAu8; stride * 8];
            let mut scalar_u8 = simd_u8.clone();
            simple_idct_put_u8_with_simd(&blk, &mut simd_u8, stride, true);
            simple_idct_put_u8_with_simd(&blk, &mut scalar_u8, stride, false);
            assert_eq!(simd_u8, scalar_u8, "put_u8 case={case}");

            let mut simd_add = (0..stride * 8).map(|i| (i * 17) as u8).collect::<Vec<_>>();
            let mut scalar_add = simd_add.clone();
            simple_idct_add_u8_with_simd(&blk, &mut simd_add, stride, true);
            simple_idct_add_u8_with_simd(&blk, &mut scalar_add, stride, false);
            assert_eq!(simd_add, scalar_add, "add_u8 case={case}");

            for &(params, min, max, wrap) in &[
                (&SIMPLE_IDCT_8BIT, 0, 255, true),
                (&SIMPLE_IDCT_DNXHD_10, 0, 1023, true),
                (&SIMPLE_IDCT_DNXHD_12, 0, 4095, true),
                (&SIMPLE_IDCT_PRORES_10, 4, 1019, true),
                (&SIMPLE_IDCT_PRORES_12, 4, 4091, true),
            ] {
                let mut simd_u16 = vec![7u16; stride * 8];
                let mut scalar_u16 = simd_u16.clone();
                simple_idct_put_u16_clipped_with_simd(
                    &blk,
                    params,
                    &mut simd_u16,
                    stride,
                    min,
                    max,
                    wrap,
                    true,
                );
                simple_idct_put_u16_clipped_with_simd(
                    &blk,
                    params,
                    &mut scalar_u16,
                    stride,
                    min,
                    max,
                    wrap,
                    false,
                );
                assert_eq!(simd_u16, scalar_u16, "put_u16 case={case}");
            }
        }
    }
}
