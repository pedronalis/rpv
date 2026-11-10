//! Inverse transforms and dequantisation for 8-bit HEVC.
#![allow(clippy::needless_range_loop)]

const T4: [[i16; 4]; 4] = [
    [64, 64, 64, 64],
    [83, 36, -36, -83],
    [64, -64, -64, 64],
    [36, -83, 83, -36],
];
const T8: [[i16; 8]; 8] = [
    [64, 64, 64, 64, 64, 64, 64, 64],
    [89, 75, 50, 18, -18, -50, -75, -89],
    [83, 36, -36, -83, -83, -36, 36, 83],
    [75, -18, -89, -50, 50, 89, 18, -75],
    [64, -64, -64, 64, 64, -64, -64, 64],
    [50, -89, 18, 75, -75, -18, 89, -50],
    [36, -83, 83, -36, -36, 83, -83, 36],
    [18, -50, 75, -89, 89, -75, 50, -18],
];
const T16: [[i16; 16]; 16] = [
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
const T32: [[i16; 32]; 32] = include!("t32.rs");
const DST4: [[i16; 4]; 4] = [
    [29, 55, 74, 84],
    [74, 74, 0, -74],
    [84, -29, -74, 55],
    [55, -84, 74, -29],
];

pub const INV_QUANT: [i32; 6] = [40, 45, 51, 57, 64, 72];

fn clip(v: i64, lo: i64, hi: i64) -> i64 {
    v.clamp(lo, hi)
}

fn matrix(n: usize, dst: bool) -> &'static [i16] {
    match (n, dst) {
        (4, true) => DST4.as_flattened(),
        (4, false) => T4.as_flattened(),
        (8, _) => T8.as_flattened(),
        (16, _) => T16.as_flattened(),
        (32, _) => T32.as_flattened(),
        _ => unreachable!(),
    }
}

/// Dequantises one transform block with an optional HEVC scaling list.
///
/// `matrix` holds the 8x8 scaling factors (in scaling-list scan order) and the
/// DC scaling factor used for 16x16 and 32x32 blocks. A flat list is the
/// default and keeps the original fast path. The shift follows
/// `15 - BitDepth - log2(size)`; for 4:2:2 chroma the height defines the
/// equivalent transform size (HM `GetEquivalentLog2TrSize`).
pub fn dequant_scaled(
    coeff: &[i32],
    n: usize,
    qp: i32,
    matrix: Option<([u8; 64], i32)>,
    bit_depth: u8,
) -> Vec<i32> {
    dequant_dims(coeff, n, n, qp, matrix, bit_depth)
}

/// Rectangular variant used by 4:2:2 chroma transform blocks.
pub fn dequant_rect(
    coeff: &[i32],
    w: usize,
    h: usize,
    qp: i32,
    matrix: Option<([u8; 64], i32)>,
    bit_depth: u8,
) -> Vec<i32> {
    dequant_dims(coeff, w, h, qp, matrix, bit_depth)
}

fn dequant_dims(
    coeff: &[i32],
    w: usize,
    h: usize,
    qp: i32,
    matrix: Option<([u8; 64], i32)>,
    bit_depth: u8,
) -> Vec<i32> {
    let per = qp.div_euclid(6);
    let rem = qp.rem_euclid(6) as usize;
    let log2 = h.trailing_zeros() as i32;
    // The dequantised level is bit-depth independent: HM adds QpBdOffset to the
    // QP, which cancels the bit-depth term of iTransformShift. This decoder
    // keeps the un-offset QP, so the shift stays at the 8-bit value and only
    // the inverse transform absorbs the extra precision.
    let transform_shift = 15 - i32::from(bit_depth) - log2;
    let right_shift = 6 - (transform_shift + per);
    let scale = i64::from(INV_QUANT[rem]);
    let mut out = Vec::with_capacity(w * h);
    for (i, &v) in coeff.iter().enumerate() {
        // Most levels are zero, and a zero level dequantises to zero.
        if v == 0 {
            out.push(0);
            continue;
        }
        let q = i64::from(v);
        // The default scaling factor is 16. Mapping the 8x8 list onto larger
        // blocks follows the specification's sub-sampled positions.
        let sm = match &matrix {
            None => 16i64,
            Some((m, dc)) => {
                let (y, x) = (i / w, i % w);
                if y == 0 && x == 0 && h >= 16 {
                    i64::from(*dc)
                } else {
                    let pos = match h {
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
pub fn skip_scale(coeff: &[i32], n: usize, bit_depth: u8) -> Vec<i32> {
    // Transform skip bypasses the inverse transform, so it keeps the
    // bit-depth term of iTransformShift (HM xITransformSkip).
    let shift = 15 - i32::from(bit_depth) - n.trailing_zeros() as i32;
    let add = if shift <= 0 {
        0i64
    } else {
        1i64 << (shift - 1)
    };
    coeff
        .iter()
        .map(|&v| {
            if shift >= 0 {
                ((i64::from(v) + add) >> shift) as i32
            } else {
                (i64::from(v) << -shift) as i32
            }
        })
        .collect()
}

/// Inverse transform of one square block. Returns `n*n` residual samples.
pub fn inverse(coeff: &[i32], n: usize, dst: bool, bit_depth: u8) -> Vec<i32> {
    inverse_dims(coeff, n, n, dst, bit_depth)
}

/// Inverse transform of a rectangular (4:2:2 chroma) block. The vertical
/// pass uses the height matrix and the horizontal pass the width matrix, as
/// HM `xITrMxN`.
pub fn inverse_rect(coeff: &[i32], w: usize, h: usize, bit_depth: u8) -> Vec<i32> {
    inverse_dims(coeff, w, h, false, bit_depth)
}

fn inverse_dims(coeff: &[i32], w: usize, h: usize, dst: bool, bit_depth: u8) -> Vec<i32> {
    let square = |m| inverse_square(coeff, m, bit_depth);
    match (w, h) {
        (4, 4) => return square(matrix(4, dst)),
        (8, 8) => return square(matrix(8, false)),
        (16, 16) => return square(matrix(16, false)),
        (32, 32) => return square(matrix(32, false)),
        _ => {}
    }
    let mh = matrix(h, dst && h == 4 && w == 4);
    let mw = matrix(w, dst && h == 4 && w == 4);
    let shift1 = 7u32;
    let shift2 = 20u32 - u32::from(bit_depth);
    let add1 = 1i32 << (shift1 - 1);
    let add2 = 1i32 << (shift2 - 1);
    // Accumulate one destination row at a time: the coefficient row is read
    // sequentially and the multiply-accumulate over `x` vectorises. The sum
    // is an exact integer, so the order of the additions does not change a
    // single output sample.
    // Columns right of the last non-zero coefficient stay zero through the
    // vertical pass, so both passes only visit the first `cols` columns.
    let cols = coeff
        .chunks_exact(w)
        .map(|row| row.iter().rposition(|&v| v != 0).map_or(0, |x| x + 1))
        .max()
        .unwrap_or(0);
    // Every operand fits 16 bits (coefficients and the intermediate are
    // clipped to it, matrix entries are at most 90), so the products are
    // 16x16->32-bit multiplies the compiler vectorises on baseline x86-64.
    let mut acc = vec![0i32; w * h];
    if cols > 0 {
        let mut row16 = [0i16; 32];
        for c in 0..h {
            let row = &coeff[c * w..c * w + cols];
            if row.iter().all(|&v| v == 0) {
                continue;
            }
            for (d, &v) in row16.iter_mut().zip(row) {
                *d = v as i16;
            }
            let row = &row16[..cols];
            for r in 0..h {
                let m = mh[c * h + r];
                if m == 0 {
                    continue;
                }
                let out = &mut acc[r * w..r * w + cols];
                for (o, &v) in out.iter_mut().zip(row) {
                    *o += i32::from(v) * i32::from(m);
                }
            }
        }
    }
    let mut tmp = vec![0i16; w * h];
    for (t, a) in tmp.iter_mut().zip(acc) {
        *t = ((a + add1) >> shift1).clamp(-32768, 32767) as i16;
    }
    let mut out = vec![0i32; w * h];
    for y in 0..h {
        let src = &tmp[y * w..y * w + w];
        let dst_row = &mut out[y * w..y * w + w];
        for c in 0..cols {
            let v = src[c];
            if v == 0 {
                continue;
            }
            let mrow = &mw[c * w..c * w + w];
            for (d, &m) in dst_row.iter_mut().zip(mrow) {
                *d += i32::from(v) * i32::from(m);
            }
        }
        for d in dst_row.iter_mut() {
            *d = ((*d + add2) >> shift2).clamp(-32768, 32767);
        }
    }
    out
}

/// Square inverse transform with compile-time size: the same exact integer
/// sums as the generic path, on stack arrays. Only the leading `cols`
/// columns (rounded up to four) can be non-zero after the vertical pass.
fn inverse_square(coeff: &[i32], m: &[i16], bit_depth: u8) -> Vec<i32> {
    match m.len() {
        16 => inverse_n::<4>(coeff, m, bit_depth),
        64 => inverse_n::<8>(coeff, m, bit_depth),
        256 => inverse_n::<16>(coeff, m, bit_depth),
        _ => inverse_n::<32>(coeff, m, bit_depth),
    }
}

fn inverse_n<const N: usize>(coeff: &[i32], m: &[i16], bit_depth: u8) -> Vec<i32> {
    let shift2 = 20u32 - u32::from(bit_depth);
    let add2 = 1i32 << (shift2 - 1);
    let coeff = &coeff[..N * N];
    let mut out = vec![0i32; N * N];
    // Non-zero coefficient rows and the column bound (rounded up to four).
    let mut nz = [0usize; N];
    let mut count = 0;
    let mut cols = 0;
    let mut c16 = [[0i16; N]; N];
    for (c, row) in coeff.as_chunks::<N>().0.iter().enumerate() {
        if let Some(x) = row.iter().rposition(|&v| v != 0) {
            nz[count] = c;
            count += 1;
            cols = cols.max(x + 1);
            // Dequantised coefficients are clipped to 16 bits.
            for (d, &v) in c16[c].iter_mut().zip(row) {
                *d = v as i16;
            }
        }
    }
    if count == 0 {
        return out;
    }
    let cols = cols.next_multiple_of(4).min(N);
    let zero = [0i16; N];
    // Vertical pass: tmp[r][x] = clip((sum_c m[c][r] * coeff[c][x] + 64) >> 7),
    // over the non-zero rows only, two at a time.
    let mut tmp = [[0i16; N]; N];
    for (r, t) in tmp.iter_mut().enumerate() {
        let mut acc = [0i32; N];
        for pair in nz[..count].chunks(2) {
            let (a, wa) = (&c16[pair[0]][..cols], m[pair[0] * N + r]);
            let (b, wb) = match pair.get(1) {
                Some(&c) => (&c16[c][..cols], m[c * N + r]),
                None => (&zero[..cols], 0),
            };
            mac2(&mut acc[..cols], a, b, wa, wb);
        }
        for (t, &a) in t[..cols].iter_mut().zip(&acc) {
            *t = ((a + 64) >> 7).clamp(-32768, 32767) as i16;
        }
    }
    // Horizontal pass over the non-zero intermediate values, two at a time.
    for (t, o) in tmp.iter().zip(out.as_chunks_mut::<N>().0.iter_mut()) {
        let mut acc = [0i32; N];
        let mut pending: Option<usize> = None;
        for c in 0..cols {
            if t[c] == 0 {
                continue;
            }
            match pending.take() {
                None => pending = Some(c),
                Some(p) => mac2(
                    &mut acc,
                    &m[p * N..p * N + N],
                    &m[c * N..c * N + N],
                    t[p],
                    t[c],
                ),
            }
        }
        if let Some(p) = pending {
            mac2(&mut acc, &m[p * N..p * N + N], &zero, t[p], 0);
        }
        for (o, &a) in o.iter_mut().zip(&acc) {
            *o = ((a + add2) >> shift2).clamp(-32768, 32767);
        }
    }
    out
}

/// `acc[x] += a[x] * wa + b[x] * wb` with 16-bit operands: vectorised across
/// `x` as `pmaddwd` on baseline x86-64. Exact integer arithmetic.
#[inline(always)]
fn mac2(acc: &mut [i32], a: &[i16], b: &[i16], wa: i16, wb: i16) {
    let n = acc.len();
    let (a, b) = (&a[..n], &b[..n]);
    for (x, s) in acc.iter_mut().enumerate() {
        *s += i32::from(a[x]) * i32::from(wa) + i32::from(b[x]) * i32::from(wb);
    }
}
