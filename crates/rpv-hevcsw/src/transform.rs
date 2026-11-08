//! Inverse transforms and dequantisation for 8-bit HEVC.
#![allow(clippy::needless_range_loop)]

const T4: [[i32; 4]; 4] = [
    [64, 64, 64, 64],
    [83, 36, -36, -83],
    [64, -64, -64, 64],
    [36, -83, 83, -36],
];
const T8: [[i32; 8]; 8] = [
    [64, 64, 64, 64, 64, 64, 64, 64],
    [89, 75, 50, 18, -18, -50, -75, -89],
    [83, 36, -36, -83, -83, -36, 36, 83],
    [75, -18, -89, -50, 50, 89, 18, -75],
    [64, -64, -64, 64, 64, -64, -64, 64],
    [50, -89, 18, 75, -75, -18, 89, -50],
    [36, -83, 83, -36, -36, 83, -83, 36],
    [18, -50, 75, -89, 89, -75, 50, -18],
];
const T16: [[i32; 16]; 16] = [
    [
        64, 64, 64, 64, 64, 64, 64, 64, 64, 64, 64, 64, 64, 64, 64, 64,
    ],
    [
        90, 87, 80, 70, 57, 43, 25, 9, -9, -25, -43, -57, -70, -80, -87, -90,
    ],
    [
        89, 75, 50, 18, -18, -50, -75, -89, -89, -75, -50, -18, 18, 50, 75, 89,
    ],
    [
        87, 57, 9, -43, -80, -90, -70, -25, 25, 70, 90, 80, 43, -9, -57, -87,
    ],
    [
        83, 36, -36, -83, -83, -36, 36, 83, 83, 36, -36, -83, -83, -36, 36, 83,
    ],
    [
        80, 9, -70, -87, -25, 57, 90, 43, -43, -90, -57, 25, 87, 70, -9, -80,
    ],
    [
        75, -18, -89, -50, 50, 89, 18, -75, -75, 18, 89, 50, -50, -89, -18, 75,
    ],
    [
        70, -43, -87, 9, 90, 25, -80, -57, 57, 80, -25, -90, -9, 87, 43, -70,
    ],
    [
        64, -64, -64, 64, 64, -64, -64, 64, 64, -64, -64, 64, 64, -64, -64, 64,
    ],
    [
        57, -80, -25, 90, -9, -87, 43, 70, -70, -43, 87, 9, -90, 25, 80, -57,
    ],
    [
        50, -89, 18, 75, -75, -18, 89, -50, -50, 89, -18, -75, 75, 18, -89, 50,
    ],
    [
        43, -90, 57, 25, -87, 70, 9, -80, 80, -9, -70, 87, -25, -57, 90, -43,
    ],
    [
        36, -83, 83, -36, -36, 83, -83, 36, 36, -83, 83, -36, -36, 83, -83, 36,
    ],
    [
        25, -70, 90, -80, 43, 9, -57, 87, -87, 57, -9, -43, 80, -90, 70, -25,
    ],
    [
        18, -50, 75, -89, 89, -75, 50, -18, -18, 50, -75, 89, -89, 75, -50, 18,
    ],
    [
        9, -25, 43, -57, 70, -80, 87, -90, 90, -87, 80, -70, 57, -43, 25, -9,
    ],
];
const T32: [[i32; 32]; 32] = include!("t32.rs");
const DST4: [[i32; 4]; 4] = [
    [29, 55, 74, 84],
    [74, 74, 0, -74],
    [84, -29, -74, 55],
    [55, -84, 74, -29],
];

pub const INV_QUANT: [i32; 6] = [40, 45, 51, 57, 64, 72];

fn matrix(n: usize, dst: bool) -> &'static [i32] {
    match (n, dst) {
        (4, true) => DST4.as_flattened(),
        (4, false) => T4.as_flattened(),
        (8, _) => T8.as_flattened(),
        (16, _) => T16.as_flattened(),
        (32, _) => T32.as_flattened(),
        _ => unreachable!(),
    }
}

fn at(m: &[i32], n: usize, r: usize, c: usize) -> i64 {
    i64::from(m[r * n + c])
}

fn clip(v: i64, lo: i64, hi: i64) -> i64 {
    v.clamp(lo, hi)
}

/// Dequantises `n*n` coefficients with an optional HEVC scaling list.
///
/// `matrix` holds the 8x8 scaling factors (in scaling-list scan order) and the
/// DC scaling factor used for 16x16 and 32x32 blocks. A flat list is the
/// default and keeps the original fast path.
pub fn dequant_scaled(
    coeff: &[i32],
    n: usize,
    qp: i32,
    matrix: Option<([u8; 64], i32)>,
) -> Vec<i32> {
    let per = qp / 6;
    let rem = (qp % 6) as usize;
    let transform_shift = 15 - 8 - n.trailing_zeros() as i32;
    let right_shift = 6 - (transform_shift + per);
    let scale = i64::from(INV_QUANT[rem]);
    let mut out = Vec::with_capacity(n * n);
    for (i, &v) in coeff.iter().enumerate() {
        let q = i64::from(v);
        // The default scaling factor is 16. Mapping the 8x8 list onto larger
        // blocks follows the specification's sub-sampled positions.
        let sm = match &matrix {
            None => 16i64,
            Some((m, dc)) => {
                let (y, x) = (i / n, i % n);
                if y == 0 && x == 0 && n >= 16 {
                    i64::from(*dc)
                } else {
                    let pos = match n {
                        4 => y * 4 + x,
                        8 => y * 8 + x,
                        16 => ((y >> 1) << 3) + (x >> 1),
                        32 => ((y >> 2) << 3) + (x >> 2),
                        _ => y * 8 + x,
                    };
                    i64::from(m[pos.min(63)])
                }
            }
        };
        let value = if sm == 16 {
            if right_shift > 0 {
                (q * scale + (1 << (right_shift - 1))) >> right_shift
            } else {
                (q * scale) << (-right_shift)
            }
        } else {
            let numerator = q * scale * sm;
            if right_shift + 4 > 0 {
                let sh = right_shift + 4;
                (numerator + (1 << (sh - 1))) >> sh
            } else {
                numerator << (-(right_shift + 4))
            }
        };
        out.push(clip(value, -32768, 32767) as i32);
    }
    out
}

/// Transform-skipped residual: dequantised coefficients rounded down by the
/// transform shift that the inverse transform would otherwise absorb.
pub fn skip_scale(coeff: &[i32], n: usize) -> Vec<i32> {
    let shift = 15 - 8 - n.trailing_zeros() as i32;
    let add = if shift == 0 {
        0i64
    } else {
        1i64 << (shift - 1)
    };
    coeff
        .iter()
        .map(|&v| ((i64::from(v) + add) >> shift) as i32)
        .collect()
}

/// Inverse transform of one block. Returns `n*n` residual samples.
pub fn inverse(coeff: &[i32], n: usize, dst: bool) -> Vec<i32> {
    let m = matrix(n, dst);
    let shift1 = 7u32;
    let shift2 = 12u32;
    let add1 = 1i64 << (shift1 - 1);
    let add2 = 1i64 << (shift2 - 1);
    let mut tmp = vec![0i64; n * n];
    for x in 0..n {
        for r in 0..n {
            let mut sum = 0i64;
            for c in 0..n {
                sum += i64::from(coeff[c * n + x]) * at(m, n, c, r);
            }
            tmp[r * n + x] = clip((sum + add1) >> shift1, -32768, 32767);
        }
    }
    let mut out = vec![0i32; n * n];
    for y in 0..n {
        for x in 0..n {
            let mut sum = 0i64;
            for c in 0..n {
                sum += tmp[y * n + c] * at(m, n, c, x);
            }
            out[y * n + x] = clip((sum + add2) >> shift2, -32768, 32767) as i32;
        }
    }
    out
}
