//! VC-3 (DNxHD/DNxHR) integer 8x8 inverse DCT, backed by `rpv_core::simd::simple_idct`.

use rpv_core::simd::{
    SIMPLE_IDCT_8BIT, SIMPLE_IDCT_DNXHD_10, SIMPLE_IDCT_DNXHD_12, simple_idct_put_u16_clipped,
};

pub(crate) fn put(
    out: &mut [u16],
    stride: usize,
    row_width: usize,
    x: usize,
    y: usize,
    block: &mut [i16; 64],
    depth: u8,
) {
    let (params, max) = match depth {
        8 => (&SIMPLE_IDCT_8BIT, 255),
        10 => (&SIMPLE_IDCT_DNXHD_10, 1023),
        12 => (&SIMPLE_IDCT_DNXHD_12, 4095),
        _ => unreachable!("unsupported dnxhd bit depth {depth}"),
    };
    let base = y * row_width + x;
    simple_idct_put_u16_clipped(block, params, &mut out[base..], stride, 0, max, true);
}
