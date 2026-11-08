//! The integer IDCT FFmpeg selects for MPEG-2 (`-idct simple`), reimplemented from the
//! transform's published integer description so decoded samples match bit for bit.

const W1: i32 = 22725;
const W2: i32 = 21407;
const W3: i32 = 19266;
const W4: i32 = 16383;
const W5: i32 = 12873;
const W6: i32 = 8867;
const W7: i32 = 4520;

const ROW_SHIFT: i32 = 11;
const COL_SHIFT: i32 = 20;
const DC_SHIFT: i32 = 3;

#[inline]
fn mul(w: i32, v: i16) -> u32 {
    w.wrapping_mul(i32::from(v)) as u32
}

#[inline]
fn mac(acc: u32, w: i32, v: i16) -> u32 {
    acc.wrapping_add(mul(w, v))
}

#[inline]
fn clip(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// DC-only inverse transform, matching the full integer path exactly. The value is
/// unclipped so that `add` can combine it with the destination before clipping.
#[inline]
fn dc_only(block: &[i16; 64]) -> Option<i32> {
    if block[1..].iter().any(|&value| value != 0) {
        return None;
    }
    let c0 = i32::from(block[0]).wrapping_shl(DC_SHIFT as u32) as i16 as i32;
    let a0 = W4.wrapping_mul(c0 + ((1 << (COL_SHIFT - 1)) / W4)) as u32;
    Some((a0 as i32) >> COL_SHIFT)
}

fn row(row: &mut [i16; 8]) {
    if row[1] == 0
        && row[2] == 0
        && row[3] == 0
        && row[4] == 0
        && row[5] == 0
        && row[6] == 0
        && row[7] == 0
    {
        let temp = i32::from(row[0]).wrapping_shl(DC_SHIFT as u32) as i16;
        *row = [temp; 8];
        return;
    }

    let mut a0 = mul(W4, row[0]).wrapping_add(1 << (ROW_SHIFT - 1));
    let mut a1 = a0;
    let mut a2 = a0;
    let mut a3 = a0;

    a0 = mac(a0, W2, row[2]);
    a1 = mac(a1, W6, row[2]);
    a2 = a2.wrapping_sub(mul(W6, row[2]));
    a3 = a3.wrapping_sub(mul(W2, row[2]));

    let mut b0 = mul(W1, row[1]);
    b0 = mac(b0, W3, row[3]);
    let mut b1 = mul(W3, row[1]);
    b1 = mac(b1, -W7, row[3]);
    let mut b2 = mul(W5, row[1]);
    b2 = mac(b2, -W1, row[3]);
    let mut b3 = mul(W7, row[1]);
    b3 = mac(b3, -W5, row[3]);

    if row[4] != 0 || row[5] != 0 || row[6] != 0 || row[7] != 0 {
        a0 = mac(a0, W4, row[4]);
        a0 = mac(a0, W6, row[6]);
        a1 = a1.wrapping_sub(mul(W4, row[4]));
        a1 = a1.wrapping_sub(mul(W2, row[6]));
        a2 = a2.wrapping_sub(mul(W4, row[4]));
        a2 = mac(a2, W2, row[6]);
        a3 = mac(a3, W4, row[4]);
        a3 = a3.wrapping_sub(mul(W6, row[6]));

        b0 = mac(b0, W5, row[5]);
        b0 = mac(b0, W7, row[7]);
        b1 = mac(b1, -W1, row[5]);
        b1 = mac(b1, -W5, row[7]);
        b2 = mac(b2, W7, row[5]);
        b2 = mac(b2, W3, row[7]);
        b3 = mac(b3, W3, row[5]);
        b3 = mac(b3, -W1, row[7]);
    }

    let out = [
        (a0.wrapping_add(b0) as i32) >> ROW_SHIFT,
        (a1.wrapping_add(b1) as i32) >> ROW_SHIFT,
        (a2.wrapping_add(b2) as i32) >> ROW_SHIFT,
        (a3.wrapping_add(b3) as i32) >> ROW_SHIFT,
        (a3.wrapping_sub(b3) as i32) >> ROW_SHIFT,
        (a2.wrapping_sub(b2) as i32) >> ROW_SHIFT,
        (a1.wrapping_sub(b1) as i32) >> ROW_SHIFT,
        (a0.wrapping_sub(b0) as i32) >> ROW_SHIFT,
    ];
    *row = out.map(|value| value as i16);
}

fn column(block: &[i16; 64], x: usize) -> [i32; 8] {
    let c0 = i32::from(block[x]);
    let c1 = i32::from(block[8 + x]);
    if c1 == 0
        && block[16 + x] == 0
        && block[24 + x] == 0
        && block[32 + x] == 0
        && block[40 + x] == 0
        && block[48 + x] == 0
        && block[56 + x] == 0
    {
        let a0 = W4.wrapping_mul(c0 + ((1 << (COL_SHIFT - 1)) / W4)) as u32;
        return [(a0 as i32) >> COL_SHIFT; 8];
    }
    let c2 = i32::from(block[16 + x]);
    let c3 = i32::from(block[24 + x]);
    let c4 = i32::from(block[32 + x]);
    let c5 = i32::from(block[40 + x]);
    let c6 = i32::from(block[48 + x]);
    let c7 = i32::from(block[56 + x]);

    let mut a0 = W4.wrapping_mul(c0 + ((1 << (COL_SHIFT - 1)) / W4)) as u32;
    let mut a1 = a0;
    let mut a2 = a0;
    let mut a3 = a0;

    a0 = a0.wrapping_add(W2.wrapping_mul(c2) as u32);
    a1 = a1.wrapping_add(W6.wrapping_mul(c2) as u32);
    a2 = a2.wrapping_sub(W6.wrapping_mul(c2) as u32);
    a3 = a3.wrapping_sub(W2.wrapping_mul(c2) as u32);

    let mut b0 = W1.wrapping_mul(c1) as u32;
    let mut b1 = W3.wrapping_mul(c1) as u32;
    let mut b2 = W5.wrapping_mul(c1) as u32;
    let mut b3 = W7.wrapping_mul(c1) as u32;

    b0 = b0.wrapping_add(W3.wrapping_mul(c3) as u32);
    b1 = b1.wrapping_sub(W7.wrapping_mul(c3) as u32);
    b2 = b2.wrapping_sub(W1.wrapping_mul(c3) as u32);
    b3 = b3.wrapping_sub(W5.wrapping_mul(c3) as u32);

    if c4 != 0 {
        a0 = a0.wrapping_add(W4.wrapping_mul(c4) as u32);
        a1 = a1.wrapping_sub(W4.wrapping_mul(c4) as u32);
        a2 = a2.wrapping_sub(W4.wrapping_mul(c4) as u32);
        a3 = a3.wrapping_add(W4.wrapping_mul(c4) as u32);
    }
    if c5 != 0 {
        b0 = b0.wrapping_add(W5.wrapping_mul(c5) as u32);
        b1 = b1.wrapping_sub(W1.wrapping_mul(c5) as u32);
        b2 = b2.wrapping_add(W7.wrapping_mul(c5) as u32);
        b3 = b3.wrapping_add(W3.wrapping_mul(c5) as u32);
    }
    if c6 != 0 {
        a0 = a0.wrapping_add(W6.wrapping_mul(c6) as u32);
        a1 = a1.wrapping_sub(W2.wrapping_mul(c6) as u32);
        a2 = a2.wrapping_add(W2.wrapping_mul(c6) as u32);
        a3 = a3.wrapping_sub(W6.wrapping_mul(c6) as u32);
    }
    if c7 != 0 {
        b0 = b0.wrapping_add(W7.wrapping_mul(c7) as u32);
        b1 = b1.wrapping_sub(W5.wrapping_mul(c7) as u32);
        b2 = b2.wrapping_add(W3.wrapping_mul(c7) as u32);
        b3 = b3.wrapping_sub(W1.wrapping_mul(c7) as u32);
    }

    [
        (a0.wrapping_add(b0) as i32) >> COL_SHIFT,
        (a1.wrapping_add(b1) as i32) >> COL_SHIFT,
        (a2.wrapping_add(b2) as i32) >> COL_SHIFT,
        (a3.wrapping_add(b3) as i32) >> COL_SHIFT,
        (a3.wrapping_sub(b3) as i32) >> COL_SHIFT,
        (a2.wrapping_sub(b2) as i32) >> COL_SHIFT,
        (a1.wrapping_sub(b1) as i32) >> COL_SHIFT,
        (a0.wrapping_sub(b0) as i32) >> COL_SHIFT,
    ]
}

#[inline]
fn transform(block: &[i16; 64]) -> [i32; 64] {
    let mut tmp = [0i16; 64];
    for i in 0..8 {
        let mut r = [
            block[i * 8],
            block[i * 8 + 1],
            block[i * 8 + 2],
            block[i * 8 + 3],
            block[i * 8 + 4],
            block[i * 8 + 5],
            block[i * 8 + 6],
            block[i * 8 + 7],
        ];
        row(&mut r);
        tmp[i * 8..i * 8 + 8].copy_from_slice(&r);
    }
    let mut out = [0i32; 64];
    for x in 0..8 {
        let c = column(&tmp, x);
        for y in 0..8 {
            out[y * 8 + x] = c[y];
        }
    }
    out
}

/// IDCT into `dest` (rows separated by `stride`), overwriting the destination.
pub fn put(block: &mut [i16; 64], dest: &mut [u8], stride: usize) {
    if let Some(value) = dc_only(block) {
        let value = clip(value);
        for y in 0..8 {
            dest[y * stride..y * stride + 8].fill(value);
        }
        return;
    }
    let out = transform(block);
    for y in 0..8 {
        let row = &mut dest[y * stride..y * stride + 8];
        for x in 0..8 {
            row[x] = clip(out[y * 8 + x]);
        }
    }
}

/// IDCT added to the destination.
pub fn add(block: &mut [i16; 64], dest: &mut [u8], stride: usize) {
    if let Some(value) = dc_only(block) {
        for y in 0..8 {
            let row = &mut dest[y * stride..y * stride + 8];
            for pixel in row {
                *pixel = clip(i32::from(*pixel) + value);
            }
        }
        return;
    }
    let out = transform(block);
    for y in 0..8 {
        let row = &mut dest[y * stride..y * stride + 8];
        for x in 0..8 {
            row[x] = clip(i32::from(row[x]) + out[y * 8 + x]);
        }
    }
}
