#![allow(unsafe_code, unsafe_op_in_unsafe_fn)]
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
        i = pack_u16_to_u8_avx2(src, dst);
    }
    let _ = allow_simd;
    while i < len {
        // SAFETY: `i < len` and `dst` is valid for `len` bytes of unaligned writes.
        dst.add(i).write(src[i] as u8);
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
        i = copy_u16_le_avx2(src, dst);
    }
    let _ = allow_simd;
    if i < len {
        #[cfg(target_endian = "little")]
        // SAFETY: little-endian `u16` matches `to_le_bytes`, and `dst` has `(len - i) * 2` writable bytes at `i * 2`.
        std::ptr::copy_nonoverlapping(
            src.as_ptr().add(i) as *const u8,
            dst.add(i * 2),
            (len - i) * 2,
        );
        #[cfg(not(target_endian = "little"))]
        for (idx, &s) in src[i..].iter().enumerate() {
            let b = s.to_le_bytes();
            std::ptr::copy_nonoverlapping(b.as_ptr(), dst.add((i + idx) * 2), 2);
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
        let v = _mm256_loadu_si256(src.as_ptr().add(i) as *const __m256i);
        _mm256_storeu_si256(dst.add(i * 2) as *mut __m256i, v);
        i += 16;
    }
    i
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
}
