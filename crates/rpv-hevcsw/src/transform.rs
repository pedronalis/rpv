//! Inverse transforms and dequantisation for 8-bit HEVC.
#![allow(clippy::needless_range_loop)]

pub(crate) const T4: [[i16; 4]; 4] = [
    [64, 64, 64, 64],
    [83, 36, -36, -83],
    [64, -64, -64, 64],
    [36, -83, 83, -36],
];
pub(crate) const T8: [[i16; 8]; 8] = [
    [64, 64, 64, 64, 64, 64, 64, 64],
    [89, 75, 50, 18, -18, -50, -75, -89],
    [83, 36, -36, -83, -83, -36, 36, 83],
    [75, -18, -89, -50, 50, 89, 18, -75],
    [64, -64, -64, 64, 64, -64, -64, 64],
    [50, -89, 18, 75, -75, -18, 89, -50],
    [36, -83, 83, -36, -36, 83, -83, 36],
    [18, -50, 75, -89, 89, -75, 50, -18],
];
pub(crate) const T16: [[i16; 16]; 16] = [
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
pub(crate) const T32: [[i16; 32]; 32] = include!("t32.rs");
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
pub fn dequant_into(
    coeff: &[i32],
    w: usize,
    h: usize,
    qp: i32,
    matrix: Option<([u8; 64], i32)>,
    bit_depth: u8,
    out: &mut [i32],
) {
    dequant_dims_into(coeff, w, h, qp, matrix, bit_depth, &mut out[..w * h]);
}

fn dequant_dims_into(
    coeff: &[i32],
    w: usize,
    h: usize,
    qp: i32,
    matrix: Option<([u8; 64], i32)>,
    bit_depth: u8,
    out: &mut [i32],
) {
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
    let len = w * h;
    match matrix {
        None => {
            if right_shift > 0 {
                let add = 1i64 << (right_shift - 1);
                for (d, &v) in out[..len].iter_mut().zip(&coeff[..len]) {
                    if v == 0 {
                        *d = 0;
                    } else {
                        *d = ((i64::from(v) * scale + add) >> right_shift).clamp(-32768, 32767)
                            as i32;
                    }
                }
            } else {
                let sh = -right_shift;
                for (d, &v) in out[..len].iter_mut().zip(&coeff[..len]) {
                    if v == 0 {
                        *d = 0;
                    } else {
                        *d = ((i64::from(v) * scale) << sh).clamp(-32768, 32767) as i32;
                    }
                }
            }
        }
        Some((m, dc)) => {
            for (i, (&v, d)) in coeff[..len].iter().zip(out[..len].iter_mut()).enumerate() {
                if v == 0 {
                    *d = 0;
                    continue;
                }
                let q = i64::from(v);
                let (y, x) = (i / w, i % w);
                let sm = if y == 0 && x == 0 && h >= 16 {
                    i64::from(dc)
                } else {
                    let pos = match h {
                        4 => y * 4 + x,
                        8 => y * 8 + x,
                        16 => ((y >> 1) << 3) + (x >> 1),
                        32 => ((y >> 2) << 3) + (x >> 2),
                        _ => y * 8 + x,
                    };
                    i64::from(m[pos.min(63)])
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
                *d = clip(value, -32768, 32767) as i32;
            }
        }
    }
}

/// Transform-skipped residual: dequantised coefficients rounded down by the
/// transform shift that the inverse transform would otherwise absorb.
pub fn skip_scale_into(coeff: &[i32], n: usize, bit_depth: u8, out: &mut [i32]) {
    // Transform skip bypasses the inverse transform, so it keeps the
    // bit-depth term of iTransformShift (HM xITransformSkip).
    let shift = 15 - i32::from(bit_depth) - n.trailing_zeros() as i32;
    let add = if shift <= 0 {
        0i64
    } else {
        1i64 << (shift - 1)
    };
    if shift >= 0 {
        for (d, &v) in out[..coeff.len()].iter_mut().zip(coeff) {
            *d = ((i64::from(v) + add) >> shift) as i32;
        }
    } else {
        let sh = -shift;
        for (d, &v) in out[..coeff.len()].iter_mut().zip(coeff) {
            *d = (i64::from(v) << sh) as i32;
        }
    }
}

/// Inverse transform of one square block. Returns `n*n` residual samples.
#[cfg(test)]
pub fn inverse(coeff: &[i32], n: usize, dst: bool, bit_depth: u8) -> Vec<i32> {
    let mut out = vec![0i32; n * n];
    inverse_into(coeff, n, dst, bit_depth, &mut out);
    out
}

pub fn inverse_into(coeff: &[i32], n: usize, dst: bool, bit_depth: u8, out: &mut [i32]) {
    inverse_dims_into(coeff, n, n, dst, bit_depth, out);
}

/// Inverse transform of a rectangular (4:2:2 chroma) block. The vertical
/// pass uses the height matrix and the horizontal pass the width matrix, as
/// HM `xITrMxN`.
pub fn inverse_rect_into(coeff: &[i32], w: usize, h: usize, bit_depth: u8, out: &mut [i32]) {
    inverse_dims_into(coeff, w, h, false, bit_depth, out);
}

fn inverse_dims_into(coeff: &[i32], w: usize, h: usize, dst: bool, bit_depth: u8, out: &mut [i32]) {
    let out = &mut out[..w * h];
    match (w, h, dst) {
        (4, 4, true) => {
            inverse_square_ref::<4>(coeff, matrix(4, true), bit_depth, out);
            return;
        }
        (4, 4, false) => {
            inverse_square_butterfly::<4>(coeff, bit_depth, out);
            return;
        }
        (8, 8, _) => {
            inverse_square_butterfly::<8>(coeff, bit_depth, out);
            return;
        }
        (16, 16, _) => {
            inverse_square_butterfly::<16>(coeff, bit_depth, out);
            return;
        }
        (32, 32, _) => {
            inverse_square_butterfly::<32>(coeff, bit_depth, out);
            return;
        }
        _ => {}
    }
    let mh = matrix(h, dst && h == 4 && w == 4);
    let mw = matrix(w, dst && h == 4 && w == 4);
    let shift1 = 7u32;
    let shift2 = 20u32 - u32::from(bit_depth);
    let add1 = 1i32 << (shift1 - 1);
    let add2 = 1i32 << (shift2 - 1);
    let mut cols = 0usize;
    let mut nz_count = 0usize;
    let mut c16 = [0i16; 1024];
    for c in 0..h {
        let row = &coeff[c * w..c * w + w];
        if let Some(x) = row.iter().rposition(|&v| v != 0) {
            nz_count += 1;
            cols = cols.max(x + 1);
            for (d, &v) in c16[c * w..c * w + x + 1].iter_mut().zip(&row[..x + 1]) {
                *d = v as i16;
            }
        }
    }
    if nz_count == 0 {
        out.fill(0);
        return;
    }
    if !dst && nz_count == 1 && cols == 1 && coeff[0] != 0 {
        let tmp0 = ((64 * i32::from(c16[0]) + add1) >> shift1).clamp(-32768, 32767);
        let dc = ((64 * tmp0 + add2) >> shift2).clamp(-32768, 32767);
        out.fill(dc);
        return;
    }
    let mut acc = [0i32; 1024];
    for c in 0..h {
        let row = &c16[c * w..c * w + cols];
        if row.iter().all(|&v| v == 0) {
            continue;
        }
        for r in 0..h {
            let m = mh[c * h + r];
            if m == 0 {
                continue;
            }
            let out_row = &mut acc[r * w..r * w + cols];
            for (o, &v) in out_row.iter_mut().zip(row) {
                *o += i32::from(v) * i32::from(m);
            }
        }
    }
    let mut tmp = [0i16; 1024];
    for y in 0..h {
        for x in 0..cols {
            tmp[y * w + x] = ((acc[y * w + x] + add1) >> shift1).clamp(-32768, 32767) as i16;
        }
    }
    for y in 0..h {
        let src = &tmp[y * w..y * w + w];
        let dst_row = &mut out[y * w..y * w + w];
        let mut dacc = [0i32; 32];
        for c in 0..cols {
            let v = src[c];
            if v == 0 {
                continue;
            }
            let mrow = &mw[c * w..c * w + w];
            for (d, &m) in dacc[..w].iter_mut().zip(mrow) {
                *d += i32::from(v) * i32::from(m);
            }
        }
        for (d, &a) in dst_row.iter_mut().zip(&dacc[..w]) {
            *d = ((a + add2) >> shift2).clamp(-32768, 32767);
        }
    }
}

#[inline(always)]
fn idct4_1d(s: [i32; 4]) -> [i32; 4] {
    let e0 = 64 * (s[0] + s[2]);
    let e1 = 64 * (s[0] - s[2]);
    let o0 = 83 * s[1] + 36 * s[3];
    let o1 = 36 * s[1] - 83 * s[3];
    [e0 + o0, e1 + o1, e1 - o1, e0 - o0]
}

#[inline(always)]
fn idct8_1d(s: [i32; 8]) -> [i32; 8] {
    let e = idct4_1d([s[0], s[2], s[4], s[6]]);
    let mut o = [0i32; 4];
    for k in 0..4 {
        let v = s[2 * k + 1];
        if v != 0 {
            let row = &T8[2 * k + 1];
            o[0] += v * i32::from(row[0]);
            o[1] += v * i32::from(row[1]);
            o[2] += v * i32::from(row[2]);
            o[3] += v * i32::from(row[3]);
        }
    }
    let mut out = [0i32; 8];
    for j in 0..4 {
        out[j] = e[j] + o[j];
        out[7 - j] = e[j] - o[j];
    }
    out
}

#[inline(always)]
fn idct16_1d(s: [i32; 16]) -> [i32; 16] {
    let e = idct8_1d([s[0], s[2], s[4], s[6], s[8], s[10], s[12], s[14]]);
    let mut o = [0i32; 8];
    let mut any_odd = false;
    for k in 0..8 {
        let v = s[2 * k + 1];
        if v != 0 {
            any_odd = true;
            let row = &T16[2 * k + 1];
            for j in 0..8 {
                o[j] += v * i32::from(row[j]);
            }
        }
    }
    let mut out = [0i32; 16];
    if any_odd {
        for j in 0..8 {
            out[j] = e[j] + o[j];
            out[15 - j] = e[j] - o[j];
        }
    } else {
        for j in 0..8 {
            out[j] = e[j];
            out[15 - j] = e[j];
        }
    }
    out
}

#[inline(always)]
fn idct32_1d(s: [i32; 32]) -> [i32; 32] {
    let e = idct16_1d([
        s[0], s[2], s[4], s[6], s[8], s[10], s[12], s[14], s[16], s[18], s[20], s[22], s[24],
        s[26], s[28], s[30],
    ]);
    let mut o = [0i32; 16];
    let mut any_odd = false;
    for k in 0..16 {
        let v = s[2 * k + 1];
        if v != 0 {
            any_odd = true;
            let row = &T32[2 * k + 1];
            for j in 0..16 {
                o[j] += v * i32::from(row[j]);
            }
        }
    }
    let mut out = [0i32; 32];
    if any_odd {
        for j in 0..16 {
            out[j] = e[j] + o[j];
            out[31 - j] = e[j] - o[j];
        }
    } else {
        for j in 0..16 {
            out[j] = e[j];
            out[31 - j] = e[j];
        }
    }
    out
}

fn inverse_square_butterfly<const N: usize>(coeff: &[i32], bit_depth: u8, out: &mut [i32]) {
    let shift2 = 20u32 - u32::from(bit_depth);
    let add2 = 1i32 << (shift2 - 1);
    let coeff = &coeff[..N * N];
    let mut nz = [0usize; N];
    let mut count = 0usize;
    let mut cols = 0usize;
    let mut c16 = [[0i16; N]; N];
    for (c, row) in coeff.as_chunks::<N>().0.iter().enumerate() {
        if let Some(x) = row.iter().rposition(|&v| v != 0) {
            nz[count] = c;
            count += 1;
            cols = cols.max(x + 1);
            for (d, &v) in c16[c][..x + 1].iter_mut().zip(&row[..x + 1]) {
                *d = v as i16;
            }
        }
    }
    if count == 0 {
        out.fill(0);
        return;
    }
    // DC-only DCT block: identical constant output for all N*N samples.
    if count == 1 && nz[0] == 0 && cols == 1 && c16[0][0] != 0 {
        let tmp0 = ((64 * i32::from(c16[0][0]) + 64) >> 7).clamp(-32768, 32767);
        let dc = ((64 * tmp0 + add2) >> shift2).clamp(-32768, 32767);
        out.fill(dc);
        return;
    }
    if crate::simd::inverse_idct_square(N, c16.as_flattened(), cols, shift2, add2, out) {
        return;
    }
    let mut tmp = [[0i32; N]; N];
    let mut col_buf = [0i32; N];
    for x in 0..cols {
        let mut any = false;
        for &c in &nz[..count] {
            let v = i32::from(c16[c][x]);
            col_buf[c] = v;
            any |= v != 0;
        }
        if !any {
            continue;
        }
        match N {
            4 => {
                let s = [col_buf[0], col_buf[1], col_buf[2], col_buf[3]];
                let res = idct4_1d(s);
                for r in 0..4 {
                    tmp[r][x] = ((res[r] + 64) >> 7).clamp(-32768, 32767);
                }
            }
            8 => {
                let mut s = [0i32; 8];
                s.copy_from_slice(&col_buf);
                let res = idct8_1d(s);
                for r in 0..8 {
                    tmp[r][x] = ((res[r] + 64) >> 7).clamp(-32768, 32767);
                }
            }
            16 => {
                let mut s = [0i32; 16];
                s.copy_from_slice(&col_buf);
                let res = idct16_1d(s);
                for r in 0..16 {
                    tmp[r][x] = ((res[r] + 64) >> 7).clamp(-32768, 32767);
                }
            }
            _ => {
                let mut s = [0i32; 32];
                s.copy_from_slice(&col_buf);
                let res = idct32_1d(s);
                for r in 0..32 {
                    tmp[r][x] = ((res[r] + 64) >> 7).clamp(-32768, 32767);
                }
            }
        }
        for &c in &nz[..count] {
            col_buf[c] = 0;
        }
    }
    for (r, o) in out.as_chunks_mut::<N>().0.iter_mut().enumerate() {
        let trow = &tmp[r];
        if trow[..cols].iter().all(|&v| v == 0) {
            o.fill(0);
            continue;
        }
        match N {
            4 => {
                let s = [trow[0], trow[1], trow[2], trow[3]];
                let res = idct4_1d(s);
                for x in 0..4 {
                    o[x] = ((res[x] + add2) >> shift2).clamp(-32768, 32767);
                }
            }
            8 => {
                let mut s = [0i32; 8];
                s[..cols].copy_from_slice(&trow[..cols]);
                let res = idct8_1d(s);
                for x in 0..8 {
                    o[x] = ((res[x] + add2) >> shift2).clamp(-32768, 32767);
                }
            }
            16 => {
                let mut s = [0i32; 16];
                s[..cols].copy_from_slice(&trow[..cols]);
                let res = idct16_1d(s);
                for x in 0..16 {
                    o[x] = ((res[x] + add2) >> shift2).clamp(-32768, 32767);
                }
            }
            _ => {
                let mut s = [0i32; 32];
                s[..cols].copy_from_slice(&trow[..cols]);
                let res = idct32_1d(s);
                for x in 0..32 {
                    o[x] = ((res[x] + add2) >> shift2).clamp(-32768, 32767);
                }
            }
        }
    }
}

/// Matrix-based square inverse transform (used by DST-4 and reference tests).
fn inverse_square_ref<const N: usize>(coeff: &[i32], m: &[i16], bit_depth: u8, out: &mut [i32]) {
    let shift2 = 20u32 - u32::from(bit_depth);
    let add2 = 1i32 << (shift2 - 1);
    let coeff = &coeff[..N * N];
    out.fill(0);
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
        return;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn next_rand(state: &mut u64) -> i32 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((*state >> 32) as i16) as i32
    }

    #[test]
    fn butterfly_matches_matrix_across_sizes_and_bit_depths() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        for bd in [8u8, 10, 12] {
            for &n in &[4usize, 8, 16, 32] {
                let mut coeff = vec![0i32; n * n];
                // Dense random + extremes (-32768, 32767)
                for c in &mut coeff {
                    *c = next_rand(&mut seed);
                }
                coeff[0] = 32767;
                coeff[n * n - 1] = -32768;
                let got = inverse(&coeff, n, false, bd);
                let mut expected = vec![0i32; n * n];
                match n {
                    4 => inverse_square_ref::<4>(&coeff, matrix(4, false), bd, &mut expected),
                    8 => inverse_square_ref::<8>(&coeff, matrix(8, false), bd, &mut expected),
                    16 => inverse_square_ref::<16>(&coeff, matrix(16, false), bd, &mut expected),
                    32 => inverse_square_ref::<32>(&coeff, matrix(32, false), bd, &mut expected),
                    _ => unreachable!(),
                }
                assert_eq!(got, expected, "dense mismatch for n={n} bd={bd}");

                // DC-only extreme positive & negative
                for dc in [-32768i32, -1, 1, 32767] {
                    let mut dc_coeff = vec![0i32; n * n];
                    dc_coeff[0] = dc;
                    let got_dc = inverse(&dc_coeff, n, false, bd);
                    match n {
                        4 => {
                            inverse_square_ref::<4>(&dc_coeff, matrix(4, false), bd, &mut expected)
                        }
                        8 => {
                            inverse_square_ref::<8>(&dc_coeff, matrix(8, false), bd, &mut expected)
                        }
                        16 => inverse_square_ref::<16>(
                            &dc_coeff,
                            matrix(16, false),
                            bd,
                            &mut expected,
                        ),
                        32 => inverse_square_ref::<32>(
                            &dc_coeff,
                            matrix(32, false),
                            bd,
                            &mut expected,
                        ),
                        _ => unreachable!(),
                    }
                    assert_eq!(got_dc, expected, "DC mismatch for n={n} bd={bd} dc={dc}");
                }
            }
            // DST-4 must NOT collapse DC-only to constant
            let mut dst_dc = [0i32; 16];
            dst_dc[0] = 1000;
            let got_dst = inverse(&dst_dc, 4, true, bd);
            assert!(got_dst.iter().any(|&v| v != got_dst[0]));
        }
    }
}
