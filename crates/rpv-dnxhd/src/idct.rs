//! The integer inverse transform of the VC-3 reference decoder, written from
//! the published integer description of the simple IDCT. The same structure
//! serves 8-, 10- and 12-bit DNxHD/DNxHR with the reference weights, shifts
//! and clipping range.

#[derive(Clone, Copy)]
struct Params {
    w1: u32,
    w2: u32,
    w3: u32,
    w4: u32,
    w5: u32,
    w6: u32,
    w7: u32,
    row_shift: u32,
    col_shift: u32,
    row_bias: u32,
    dc_shift: i32,
    dc_shortcut: bool,
    saturate_rows: bool,
    max: i32,
}

const P8: Params = Params {
    w1: 22725,
    w2: 21407,
    w3: 19266,
    w4: 16383,
    w5: 12873,
    w6: 8867,
    w7: 4520,
    row_shift: 11,
    col_shift: 20,
    row_bias: 1 << 10,
    dc_shift: 3,
    dc_shortcut: true,
    saturate_rows: false,
    max: 255,
};

const P10: Params = Params {
    w1: 22725,
    w2: 21407,
    w3: 19265,
    w4: 16384,
    w5: 12873,
    w6: 8867,
    w7: 4520,
    row_shift: 12,
    col_shift: 19,
    row_bias: 1 << 11,
    dc_shift: 2,
    dc_shortcut: true,
    saturate_rows: false,
    max: 1023,
};

/// The 12-bit transform the reference selects on x86: the 10-bit weights and
/// rounded shifts keep 12-bit coefficients inside 16 bits, and the column bias
/// is folded into the DC coefficient. This is the reference's default output
/// for this depth; its portable C 12-bit transform differs by one LSB (measured
/// on the FATE 12-bit vector).
const P12: Params = Params {
    w1: 22725,
    w2: 21407,
    w3: 19265,
    w4: 16384,
    w5: 12873,
    w6: 8867,
    w7: 4520,
    row_shift: 15,
    col_shift: 16,
    row_bias: 1 << 14,
    dc_shift: -1,
    dc_shortcut: false,
    saturate_rows: true,
    max: 4095,
};

#[inline]
fn mul(weight: u32, value: i16) -> u32 {
    weight.wrapping_mul(i32::from(value) as u32)
}

fn row_idct(row: &mut [i16; 8], p: Params) {
    if p.dc_shortcut && row[1..].iter().all(|&value| value == 0) {
        let dc = i32::from(row[0]);
        let value = if p.dc_shift >= 0 {
            dc.wrapping_mul(1 << p.dc_shift) as u16
        } else {
            ((dc + 1) >> 1) as u16
        };
        row.fill(value as i16);
        return;
    }

    let mut a0 = mul(p.w4, row[0]).wrapping_add(p.row_bias);
    let mut a1 = a0;
    let mut a2 = a0;
    let mut a3 = a0;

    a0 = a0.wrapping_add(mul(p.w2, row[2]));
    a1 = a1.wrapping_add(mul(p.w6, row[2]));
    a2 = a2.wrapping_sub(mul(p.w6, row[2]));
    a3 = a3.wrapping_sub(mul(p.w2, row[2]));

    let mut b0 = mul(p.w1, row[1]);
    b0 = b0.wrapping_add(mul(p.w3, row[3]));
    let mut b1 = mul(p.w3, row[1]);
    b1 = b1.wrapping_sub(mul(p.w7, row[3]));
    let mut b2 = mul(p.w5, row[1]);
    b2 = b2.wrapping_sub(mul(p.w1, row[3]));
    let mut b3 = mul(p.w7, row[1]);
    b3 = b3.wrapping_sub(mul(p.w5, row[3]));

    if row[4..].iter().any(|&value| value != 0) {
        a0 = a0
            .wrapping_add(mul(p.w4, row[4]))
            .wrapping_add(mul(p.w6, row[6]));
        a1 = a1
            .wrapping_sub(mul(p.w4, row[4]))
            .wrapping_sub(mul(p.w2, row[6]));
        a2 = a2
            .wrapping_sub(mul(p.w4, row[4]))
            .wrapping_add(mul(p.w2, row[6]));
        a3 = a3
            .wrapping_add(mul(p.w4, row[4]))
            .wrapping_sub(mul(p.w6, row[6]));

        b0 = b0
            .wrapping_add(mul(p.w5, row[5]))
            .wrapping_add(mul(p.w7, row[7]));
        b1 = b1
            .wrapping_sub(mul(p.w1, row[5]))
            .wrapping_sub(mul(p.w5, row[7]));
        b2 = b2
            .wrapping_add(mul(p.w7, row[5]))
            .wrapping_add(mul(p.w3, row[7]));
        b3 = b3
            .wrapping_add(mul(p.w3, row[5]))
            .wrapping_sub(mul(p.w1, row[7]));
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
    *row = out.map(|value| {
        if p.saturate_rows {
            value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
        } else {
            value as i16
        }
    });
}

fn column(block: &mut [i16; 64], x: usize, p: Params) {
    let c0 = i32::from(block[x]);
    let c1 = i32::from(block[8 + x]);
    let c2 = i32::from(block[16 + x]);
    let c3 = i32::from(block[24 + x]);
    let c4 = i32::from(block[32 + x]);
    let c5 = i32::from(block[40 + x]);
    let c6 = i32::from(block[48 + x]);
    let c7 = i32::from(block[56 + x]);

    let bias = (1i32 << (p.col_shift - 1)) / p.w4 as i32;
    let mut a0 = p.w4.wrapping_mul((c0 + bias) as u32);
    let mut a1 = a0;
    let mut a2 = a0;
    let mut a3 = a0;

    a0 = a0.wrapping_add(mul(p.w2, c2 as i16));
    a1 = a1.wrapping_add(mul(p.w6, c2 as i16));
    a2 = a2.wrapping_sub(mul(p.w6, c2 as i16));
    a3 = a3.wrapping_sub(mul(p.w2, c2 as i16));

    let mut b0 = mul(p.w1, c1 as i16);
    let mut b1 = mul(p.w3, c1 as i16);
    let mut b2 = mul(p.w5, c1 as i16);
    let mut b3 = mul(p.w7, c1 as i16);

    b0 = b0.wrapping_add(mul(p.w3, c3 as i16));
    b1 = b1.wrapping_sub(mul(p.w7, c3 as i16));
    b2 = b2.wrapping_sub(mul(p.w1, c3 as i16));
    b3 = b3.wrapping_sub(mul(p.w5, c3 as i16));

    if c4 != 0 {
        a0 = a0.wrapping_add(mul(p.w4, c4 as i16));
        a1 = a1.wrapping_sub(mul(p.w4, c4 as i16));
        a2 = a2.wrapping_sub(mul(p.w4, c4 as i16));
        a3 = a3.wrapping_add(mul(p.w4, c4 as i16));
    }
    if c5 != 0 {
        b0 = b0.wrapping_add(mul(p.w5, c5 as i16));
        b1 = b1.wrapping_sub(mul(p.w1, c5 as i16));
        b2 = b2.wrapping_add(mul(p.w7, c5 as i16));
        b3 = b3.wrapping_add(mul(p.w3, c5 as i16));
    }
    if c6 != 0 {
        a0 = a0.wrapping_add(mul(p.w6, c6 as i16));
        a1 = a1.wrapping_sub(mul(p.w2, c6 as i16));
        a2 = a2.wrapping_add(mul(p.w2, c6 as i16));
        a3 = a3.wrapping_sub(mul(p.w6, c6 as i16));
    }
    if c7 != 0 {
        b0 = b0.wrapping_add(mul(p.w7, c7 as i16));
        b1 = b1.wrapping_sub(mul(p.w5, c7 as i16));
        b2 = b2.wrapping_add(mul(p.w3, c7 as i16));
        b3 = b3.wrapping_sub(mul(p.w1, c7 as i16));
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

/// Transforms one block and writes the clipped samples into `out`.
pub(crate) fn put(
    out: &mut [u16],
    stride: usize,
    row_width: usize,
    x: usize,
    y: usize,
    block: &mut [i16; 64],
    depth: u8,
) {
    let p = match depth {
        8 => P8,
        10 => P10,
        12 => P12,
        _ => P8,
    };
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
        row_idct(&mut r, p);
        block[index * 8..index * 8 + 8].copy_from_slice(&r);
    }
    for index in 0..8 {
        column(block, index, p);
    }
    for row in 0..8 {
        let base = y * row_width + x + row * stride;
        for col in 0..8 {
            let value = i32::from(block[row * 8 + col]).clamp(0, p.max);
            if let Some(sample) = out.get_mut(base + col) {
                *sample = value as u16;
            }
        }
    }
}
