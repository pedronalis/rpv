//! The integer inverse transform ProRes uses, backed by `rpv_core::simd::simple_idct`.

use rpv_core::simd::{SIMPLE_IDCT_PRORES_10, SIMPLE_IDCT_PRORES_12, simple_idct_put_u16_clipped};

pub(crate) fn put(
    out: &mut [u16],
    stride: usize,
    x: usize,
    y: usize,
    block: &mut [i16; 64],
    qmat: &[i16; 64],
    twelve_bit: bool,
) {
    for index in 0..64 {
        block[index] = block[index].wrapping_mul(qmat[index]);
    }
    let (params, max) = if twelve_bit {
        (&SIMPLE_IDCT_PRORES_12, (1 << 12) - 4 - 1)
    } else {
        (&SIMPLE_IDCT_PRORES_10, (1 << 10) - 4 - 1)
    };
    let base = y * stride + x;
    simple_idct_put_u16_clipped(block, params, &mut out[base..], stride, 4, max, true);
}
