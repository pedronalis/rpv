//! Inverse DCT via the shared `rpv-core` MPEG-2/4 simple IDCT kernel.

/// IDCT into `dest` (rows separated by `stride`), overwriting the destination.
#[inline]
pub fn put(block: &mut [i16; 64], dest: &mut [u8], stride: usize) {
    rpv_core::simd::simple_idct_put_u8(block, dest, stride);
}

/// IDCT added to the destination.
#[inline]
pub fn add(block: &mut [i16; 64], dest: &mut [u8], stride: usize) {
    rpv_core::simd::simple_idct_add_u8(block, dest, stride);
}
