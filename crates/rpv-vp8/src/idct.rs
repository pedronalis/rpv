//! VP8 inverse transforms (RFC 6386 sections 14.3 and 14.4).
use crate::tables as t;

const COS: i32 = 20091;
const SIN: i32 = 35468;

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn mul_cos(v: i16) -> i32 {
    ((i32::from(v) * COS) >> 16) + i32::from(v)
}

#[inline]
fn mul_sin(v: i16) -> i32 {
    (i32::from(v) * SIN) >> 16
}

/// Inverse Walsh-Hadamard used for the Y2 block, including its final divide by 8.
pub(crate) fn walsh(input: &[i16; 16]) -> [i16; 16] {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let a1 = i32::from(input[i]) + i32::from(input[12 + i]);
        let b1 = i32::from(input[4 + i]) + i32::from(input[8 + i]);
        let c1 = i32::from(input[4 + i]) - i32::from(input[8 + i]);
        let d1 = i32::from(input[i]) - i32::from(input[12 + i]);
        tmp[i] = a1 + b1;
        tmp[4 + i] = c1 + d1;
        tmp[8 + i] = a1 - b1;
        tmp[12 + i] = d1 - c1;
    }
    let mut out = [0i16; 16];
    for i in 0..4 {
        let a1 = tmp[4 * i] + tmp[4 * i + 3];
        let b1 = tmp[4 * i + 1] + tmp[4 * i + 2];
        let c1 = tmp[4 * i + 1] - tmp[4 * i + 2];
        let d1 = tmp[4 * i] - tmp[4 * i + 3];
        out[4 * i] = ((a1 + b1 + 3) >> 3) as i16;
        out[4 * i + 1] = ((c1 + d1 + 3) >> 3) as i16;
        out[4 * i + 2] = ((a1 - b1 + 3) >> 3) as i16;
        out[4 * i + 3] = ((d1 - c1 + 3) >> 3) as i16;
    }
    out
}

/// Adds the inverse transform of `block` to `predict`, writing to `dst`.
pub(crate) fn idct_add(
    dst: &mut [u8],
    dst_stride: usize,
    predict: &[u8],
    predict_stride: usize,
    block: &[i16; 16],
) {
    let mut tmp = [0i16; 16];
    for i in 0..4 {
        let a1 = i32::from(block[i]) + i32::from(block[8 + i]);
        let b1 = i32::from(block[i]) - i32::from(block[8 + i]);
        let c1 = mul_sin(block[4 + i]) - mul_cos(block[12 + i]);
        let d1 = mul_cos(block[4 + i]) + mul_sin(block[12 + i]);
        tmp[i * 4] = (a1 + d1) as i16;
        tmp[i * 4 + 1] = (b1 + c1) as i16;
        tmp[i * 4 + 2] = (b1 - c1) as i16;
        tmp[i * 4 + 3] = (a1 - d1) as i16;
    }
    for y in 0..4 {
        let a1 = i32::from(tmp[y]) + i32::from(tmp[8 + y]);
        let b1 = i32::from(tmp[y]) - i32::from(tmp[8 + y]);
        let c1 = mul_sin(tmp[4 + y]) - mul_cos(tmp[12 + y]);
        let d1 = mul_cos(tmp[4 + y]) + mul_sin(tmp[12 + y]);
        let values = [
            (a1 + d1 + 4) >> 3,
            (b1 + c1 + 4) >> 3,
            (b1 - c1 + 4) >> 3,
            (a1 - d1 + 4) >> 3,
        ];
        for x in 0..4 {
            dst[y * dst_stride + x] =
                clamp_u8(i32::from(predict[y * predict_stride + x]) + values[x]);
        }
    }
}

/// Adds a DC-only residual in place.
pub(crate) fn dc_add(dst: &mut [u8], stride: usize, block: &[i16; 16]) {
    let dc = (i32::from(block[0]) + 4) >> 3;
    for y in 0..4 {
        for x in 0..4 {
            dst[y * stride + x] = clamp_u8(i32::from(dst[y * stride + x]) + dc);
        }
    }
}

#[inline]
pub(crate) fn quant_clamp(q: i32) -> usize {
    q.clamp(0, 127) as usize
}

pub(crate) fn dequant_factors(
    seg: &crate::header::Segmentation,
    q: &crate::header::Quant,
    id: usize,
) -> [[i32; 2]; 3] {
    let base = if seg.enabled {
        if seg.absolute {
            seg.quant[id]
        } else {
            i32::from(q.base) + seg.quant[id]
        }
    } else {
        i32::from(q.base)
    };
    let dc = i32::from(t::DC_Q_LOOKUP[quant_clamp(base + q.y1_dc)]);
    let ac = i32::from(t::AC_Q_LOOKUP[quant_clamp(base)]);
    let y2dc = i32::from(t::DC_Q_LOOKUP[quant_clamp(base + q.y2_dc)]) * 2;
    let mut y2ac = i32::from(t::AC_Q_LOOKUP[quant_clamp(base + q.y2_ac)]) * 155 / 100;
    if y2ac < 8 {
        y2ac = 8;
    }
    let mut uvdc = i32::from(t::DC_Q_LOOKUP[quant_clamp(base + q.uv_dc)]);
    if uvdc > 132 {
        uvdc = 132;
    }
    let uvac = i32::from(t::AC_Q_LOOKUP[quant_clamp(base + q.uv_ac)]);
    [[dc, ac], [y2dc, y2ac], [uvdc, uvac]]
}

/// Adds the inverse transform of `block` to the pixels already in `dst`.
pub(crate) fn idct_add_inplace(dst: &mut [u8], stride: usize, block: &[i16; 16]) {
    let mut tmp = [0i16; 16];
    for i in 0..4 {
        let a1 = i32::from(block[i]) + i32::from(block[8 + i]);
        let b1 = i32::from(block[i]) - i32::from(block[8 + i]);
        let c1 = mul_sin(block[4 + i]) - mul_cos(block[12 + i]);
        let d1 = mul_cos(block[4 + i]) + mul_sin(block[12 + i]);
        tmp[i * 4] = (a1 + d1) as i16;
        tmp[i * 4 + 1] = (b1 + c1) as i16;
        tmp[i * 4 + 2] = (b1 - c1) as i16;
        tmp[i * 4 + 3] = (a1 - d1) as i16;
    }
    for y in 0..4 {
        let a1 = i32::from(tmp[y]) + i32::from(tmp[8 + y]);
        let b1 = i32::from(tmp[y]) - i32::from(tmp[8 + y]);
        let c1 = mul_sin(tmp[4 + y]) - mul_cos(tmp[12 + y]);
        let d1 = mul_cos(tmp[4 + y]) + mul_sin(tmp[12 + y]);
        let values = [
            (a1 + d1 + 4) >> 3,
            (b1 + c1 + 4) >> 3,
            (b1 - c1 + 4) >> 3,
            (a1 - d1 + 4) >> 3,
        ];
        for x in 0..4 {
            let p = y * stride + x;
            dst[p] = clamp_u8(i32::from(dst[p]) + values[x]);
        }
    }
}
