//! The integer inverse transform ProRes uses, written from the published
//! integer description of the simple IDCT. ProRes 422 is 10-bit; 4444 is
//! 12-bit. The two variants use the same structure with different weights,
//! shifts and clipping range.

const W1_10: i32 = 22725;
const W2_10: i32 = 21407;
const W3_10: i32 = 19265;
const W4_10: i32 = 16384;
const W5_10: i32 = 12873;
const W6_10: i32 = 8867;
const W7_10: i32 = 4520;

const W1_12: i32 = 45451;
const W2_12: i32 = 42813;
const W3_12: i32 = 38531;
const W4_12: i32 = 32767;
const W5_12: i32 = 25746;
const W6_12: i32 = 17734;
const W7_12: i32 = 9041;

#[derive(Clone, Copy)]
struct Params {
    w1: i32,
    w2: i32,
    w3: i32,
    w4: i32,
    w5: i32,
    w6: i32,
    w7: i32,
    row_shift: i32,
    row_bias: u32,
    col_shift: i32,
    col_bias: i32,
    min: i32,
    max: i32,
}

const P10: Params = Params {
    w1: W1_10,
    w2: W2_10,
    w3: W3_10,
    w4: W4_10,
    w5: W5_10,
    w6: W6_10,
    w7: W7_10,
    row_shift: 15,
    row_bias: 1 << 14,
    col_shift: 18,
    col_bias: (1 << 17) / W4_10,
    min: 4,
    max: (1 << 10) - 4 - 1,
};

const P12: Params = Params {
    w1: W1_12,
    w2: W2_12,
    w3: W3_12,
    w4: W4_12,
    w5: W5_12,
    w6: W6_12,
    w7: W7_12,
    row_shift: 16,
    row_bias: 1 << 15,
    col_shift: 17,
    col_bias: (1 << 16) / W4_12,
    min: 4,
    max: (1 << 12) - 4 - 1,
};

#[inline]
fn mul(weight: i32, value: i16) -> u32 {
    weight.wrapping_mul(i32::from(value)) as u32
}

#[inline]
fn mac(acc: u32, weight: i32, value: i16) -> u32 {
    acc.wrapping_add(mul(weight, value))
}

fn row(row: &mut [i16; 8], p: Params) {
    // With only a DC coefficient the reference takes its special path, whose
    // result for both ProRes depths is `(dc + 1) >> 1` in every position.
    if row[1..].iter().all(|&value| value == 0) {
        let value = ((i32::from(row[0]) + 1) >> 1) as u16;
        row.fill(value as i16);
        return;
    }

    let mut a0 = mul(p.w4, row[0]).wrapping_add(p.row_bias);
    let mut a1 = a0;
    let mut a2 = a0;
    let mut a3 = a0;

    a0 = mac(a0, p.w2, row[2]);
    a1 = mac(a1, p.w6, row[2]);
    a2 = a2.wrapping_sub(mul(p.w6, row[2]));
    a3 = a3.wrapping_sub(mul(p.w2, row[2]));

    let mut b0 = mul(p.w1, row[1]);
    b0 = mac(b0, p.w3, row[3]);
    let mut b1 = mul(p.w3, row[1]);
    b1 = mac(b1, -p.w7, row[3]);
    let mut b2 = mul(p.w5, row[1]);
    b2 = mac(b2, -p.w1, row[3]);
    let mut b3 = mul(p.w7, row[1]);
    b3 = mac(b3, -p.w5, row[3]);

    if row[4..].iter().any(|&value| value != 0) {
        a0 = mac(a0, p.w4, row[4]);
        a0 = mac(a0, p.w6, row[6]);
        a1 = a1.wrapping_sub(mul(p.w4, row[4]));
        a1 = a1.wrapping_sub(mul(p.w2, row[6]));
        a2 = a2.wrapping_sub(mul(p.w4, row[4]));
        a2 = mac(a2, p.w2, row[6]);
        a3 = mac(a3, p.w4, row[4]);
        a3 = a3.wrapping_sub(mul(p.w6, row[6]));

        b0 = mac(b0, p.w5, row[5]);
        b0 = mac(b0, p.w7, row[7]);
        b1 = mac(b1, -p.w1, row[5]);
        b1 = mac(b1, -p.w5, row[7]);
        b2 = mac(b2, p.w7, row[5]);
        b2 = mac(b2, p.w3, row[7]);
        b3 = mac(b3, p.w3, row[5]);
        b3 = mac(b3, -p.w1, row[7]);
    }

    let out = [
        (a0.wrapping_add(b0) as i32) >> p.row_shift,
        (a1.wrapping_add(b1) as i32) >> p.row_shift,
        (a2.wrapping_add(b2) as i32) >> p.row_shift,
        (a3.wrapping_add(b3) as i32) >> p.row_shift,
        (a3.wrapping_sub(b3) as i32) >> p.row_shift,
        (a2.wrapping_sub(b2) as i32) >> p.row_shift,
        (a1.wrapping_sub(b1) as i32) >> p.row_shift,
        (a0.wrapping_sub(b0) as i32) >> p.row_shift,
    ];
    *row = out.map(|value| value as i16);
}

fn column(block: &mut [i16; 64], x: usize, p: Params) {
    let c0 = i32::from(block[x].wrapping_add(8192));
    let c1 = i32::from(block[8 + x]);
    let c2 = i32::from(block[16 + x]);
    let c3 = i32::from(block[24 + x]);
    let c4 = i32::from(block[32 + x]);
    let c5 = i32::from(block[40 + x]);
    let c6 = i32::from(block[48 + x]);
    let c7 = i32::from(block[56 + x]);

    let mut a0 = p.w4.wrapping_mul(c0 + p.col_bias) as u32;
    let mut a1 = a0;
    let mut a2 = a0;
    let mut a3 = a0;

    a0 = a0.wrapping_add((p.w2.wrapping_mul(c2)) as u32);
    a1 = a1.wrapping_add((p.w6.wrapping_mul(c2)) as u32);
    a2 = a2.wrapping_sub((p.w6.wrapping_mul(c2)) as u32);
    a3 = a3.wrapping_sub((p.w2.wrapping_mul(c2)) as u32);

    let mut b0 = p.w1.wrapping_mul(c1) as u32;
    let mut b1 = p.w3.wrapping_mul(c1) as u32;
    let mut b2 = p.w5.wrapping_mul(c1) as u32;
    let mut b3 = p.w7.wrapping_mul(c1) as u32;

    b0 = b0.wrapping_add((p.w3.wrapping_mul(c3)) as u32);
    b1 = b1.wrapping_sub((p.w7.wrapping_mul(c3)) as u32);
    b2 = b2.wrapping_sub((p.w1.wrapping_mul(c3)) as u32);
    b3 = b3.wrapping_sub((p.w5.wrapping_mul(c3)) as u32);

    if c4 != 0 {
        a0 = a0.wrapping_add((p.w4.wrapping_mul(c4)) as u32);
        a1 = a1.wrapping_sub((p.w4.wrapping_mul(c4)) as u32);
        a2 = a2.wrapping_sub((p.w4.wrapping_mul(c4)) as u32);
        a3 = a3.wrapping_add((p.w4.wrapping_mul(c4)) as u32);
    }
    if c5 != 0 {
        b0 = b0.wrapping_add((p.w5.wrapping_mul(c5)) as u32);
        b1 = b1.wrapping_sub((p.w1.wrapping_mul(c5)) as u32);
        b2 = b2.wrapping_add((p.w7.wrapping_mul(c5)) as u32);
        b3 = b3.wrapping_add((p.w3.wrapping_mul(c5)) as u32);
    }
    if c6 != 0 {
        a0 = a0.wrapping_add((p.w6.wrapping_mul(c6)) as u32);
        a1 = a1.wrapping_sub((p.w2.wrapping_mul(c6)) as u32);
        a2 = a2.wrapping_add((p.w2.wrapping_mul(c6)) as u32);
        a3 = a3.wrapping_sub((p.w6.wrapping_mul(c6)) as u32);
    }
    if c7 != 0 {
        b0 = b0.wrapping_add((p.w7.wrapping_mul(c7)) as u32);
        b1 = b1.wrapping_sub((p.w5.wrapping_mul(c7)) as u32);
        b2 = b2.wrapping_add((p.w3.wrapping_mul(c7)) as u32);
        b3 = b3.wrapping_sub((p.w1.wrapping_mul(c7)) as u32);
    }

    block[x] = ((a0.wrapping_add(b0) as i32) >> p.col_shift) as i16;
    block[8 + x] = ((a1.wrapping_add(b1) as i32) >> p.col_shift) as i16;
    block[16 + x] = ((a2.wrapping_add(b2) as i32) >> p.col_shift) as i16;
    block[24 + x] = ((a3.wrapping_add(b3) as i32) >> p.col_shift) as i16;
    block[32 + x] = ((a3.wrapping_sub(b3) as i32) >> p.col_shift) as i16;
    block[40 + x] = ((a2.wrapping_sub(b2) as i32) >> p.col_shift) as i16;
    block[48 + x] = ((a1.wrapping_sub(b1) as i32) >> p.col_shift) as i16;
    block[56 + x] = ((a0.wrapping_sub(b0) as i32) >> p.col_shift) as i16;
}

/// Dequantizes and transforms one block, clipping the samples into the
/// destination at `(x, y)`.
pub(crate) fn put(
    out: &mut [u16],
    stride: usize,
    x: usize,
    y: usize,
    block: &mut [i16; 64],
    qmat: &[i16; 64],
    twelve_bit: bool,
) {
    let p = if twelve_bit { P12 } else { P10 };
    for index in 0..64 {
        block[index] = block[index].wrapping_mul(qmat[index]);
    }
    for index in 0..8 {
        let mut r = [
            block[index * 8],
            block[index * 8 + 1],
            block[index * 8 + 2],
            block[index * 8 + 3],
            block[index * 8 + 4],
            block[index * 8 + 5],
            block[index * 8 + 6],
            block[index * 8 + 7],
        ];
        row(&mut r, p);
        block[index * 8..index * 8 + 8].copy_from_slice(&r);
    }
    for index in 0..8 {
        column(block, index, p);
    }
    for row in 0..8 {
        let base = (y + row) * stride + x;
        for col in 0..8 {
            let value = i32::from(block[row * 8 + col]);
            out[base + col] = value.clamp(p.min, p.max) as u16;
        }
    }
}
