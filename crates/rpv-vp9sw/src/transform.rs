//! Normative VP9 inverse transforms (specification section 8.7).
//!
//! All stages follow the bit-exact butterfly formulation of the specification.

const COS64: [i32; 33] = [
    16384, 16364, 16305, 16207, 16069, 15893, 15679, 15426, 15137, 14811, 14449, 14053, 13623,
    13160, 12665, 12140, 11585, 11003, 10394, 9760, 9102, 8423, 7723, 7005, 6270, 5520, 4756, 3981,
    3196, 2404, 1606, 804, 0,
];

/// Cosine for every phase of the circle (angle modulo 128), built once at
/// compile time so the butterfly has no branches.
const fn make_cos128() -> [i32; 128] {
    let mut t = [0i32; 128];
    let mut a = 0usize;
    while a < 128 {
        t[a] = if a <= 32 {
            COS64[a]
        } else if a <= 64 {
            -COS64[64 - a]
        } else if a <= 96 {
            -COS64[a - 64]
        } else {
            COS64[128 - a]
        };
        a += 1;
    }
    t
}
const COS128: [i32; 128] = make_cos128();

const fn brev_const(n: u32, x: u32) -> usize {
    let mut t = 0u32;
    let mut i = 0;
    while i < n {
        t += ((x >> i) & 1) << (n - 1 - i);
        i += 1;
    }
    t as usize
}

const fn make_brev_table() -> [[usize; 32]; 6] {
    let mut t = [[0usize; 32]; 6];
    let mut n = 0usize;
    while n < 6 {
        let mut i = 0usize;
        while i < 32 {
            t[n][i] = brev_const(n as u32, i as u32);
            i += 1;
        }
        n += 1;
    }
    t
}
const BREV: [[usize; 32]; 6] = make_brev_table();

const SINPI_1_9: i64 = 5283;
const SINPI_2_9: i64 = 9929;
const SINPI_3_9: i64 = 13377;
const SINPI_4_9: i64 = 15212;

pub(crate) const DCT_DCT: u8 = 0;
pub(crate) const DCT_ADST: u8 = 1;
pub(crate) const ADST_DCT: u8 = 2;
#[allow(dead_code)]
pub(crate) const ADST_ADST: u8 = 3;

#[inline]
fn cos64(angle: i32) -> i32 {
    COS128[(angle & 127) as usize]
}

#[inline]
fn sin64(angle: i32) -> i32 {
    COS128[((angle - 32) & 127) as usize]
}

#[inline]
fn round2(x: i64, n: u32) -> i32 {
    ((x + (1i64 << (n - 1))) >> n) as i32
}

#[inline]
fn butterfly(t: &mut [i32], a: usize, b: usize, angle: i32, flip: bool) {
    let (ta, tb) = (i64::from(t[a]), i64::from(t[b]));
    let c = i64::from(cos64(angle));
    let s = i64::from(sin64(angle));
    let x = ta * c - tb * s;
    let y = ta * s + tb * c;
    t[a] = round2(x, 14);
    t[b] = round2(y, 14);
    if flip {
        t.swap(a, b);
    }
}

#[inline]
fn hadamard(t: &mut [i32], a: usize, b: usize, flip: bool) {
    let (a_i, b_i) = if flip { (b, a) } else { (a, b) };
    let x = t[a_i];
    let y = t[b_i];
    t[a_i] = x + y;
    t[b_i] = x - y;
}

fn dct_core(t: &mut [i32], n: u32) {
    let n0 = 1usize << n;
    if n == 2 {
        butterfly(t, 0, 1, 16, true);
    } else {
        let n1 = 1usize << (n - 1);
        dct_core(&mut t[..n1], n - 1);
    }
    let n1 = 1usize << (n - 1);
    let n2 = 1usize << (n - 2);
    for i in 0..n2 {
        let a = n1 + i;
        butterfly(t, a, n0 - 1 - i, 32 - BREV[5][a] as i32, false);
    }
    if n >= 3 {
        let n3 = 1usize << (n - 3);
        for i in 0..n3 {
            for j in 0..2 {
                hadamard(t, n1 + 4 * i + 2 * j, n1 + 1 + 4 * i + 2 * j, j == 1);
            }
        }
    }
    if n == 5 {
        for i in 0..2 {
            for j in 0..2 {
                butterfly(
                    t,
                    n0 - n as usize + 3 - n2 * j - 4 * i,
                    n1 + n as usize - 4 + n2 * j + 4 * i,
                    28 - 16 * i as i32 + 56 * j as i32,
                    true,
                );
            }
        }
        for i in 0..2 {
            for j in 0..4 {
                hadamard(
                    t,
                    n1 + (1usize << (n - 3)) * j + i,
                    n1 + n2 - 5 + (1usize << (n - 3)) * j - i,
                    j & 1 == 1,
                );
            }
        }
    }
    if n >= 4 {
        for i in 0..=usize::from(n == 5) {
            for j in 0..2 {
                butterfly(
                    t,
                    n0 - n as usize + 2 - i - n2 * j,
                    n1 + n as usize - 3 + i + n2 * j,
                    24 + 48 * j as i32,
                    true,
                );
            }
        }
        for i in 0..=(2 * n as usize - 7) {
            for j in 0..2 {
                hadamard(t, n1 + n2 * j + i, n1 + n2 - 1 + n2 * j - i, j & 1 == 1);
            }
        }
    }
    if n >= 3 {
        let n3 = 1usize << (n - 3);
        for i in 0..n3 {
            butterfly(t, n0 - n3 - 1 - i, n1 + n3 + i, 16, true);
        }
    }
    for i in 0..n1 {
        hadamard(t, i, n0 - 1 - i, false);
    }
}

pub(crate) fn dct_1d(t: &mut [i32], n: u32) {
    let n0 = 1usize << n;
    let mut copy = [0i32; 32];
    copy[..n0].copy_from_slice(&t[..n0]);
    for i in 0..n0 {
        t[i] = copy[BREV[n as usize][i]];
    }
    dct_core(t, n);
}

fn adst_input_permute(t: &mut [i32], n: u32) {
    let n0 = 1usize << n;
    let n1 = 1usize << (n - 1);
    let mut copy = [0i32; 32];
    copy[..n0].copy_from_slice(&t[..n0]);
    for i in 0..n1 {
        t[2 * i] = copy[n0 - 1 - 2 * i];
        t[2 * i + 1] = copy[2 * i];
    }
}

fn adst_output_permute(t: &mut [i32], n: u32) {
    let n0 = 1usize << n;
    let mut copy = [0i32; 32];
    copy[..n0].copy_from_slice(&t[..n0]);
    if n == 4 {
        for a in 0..2 {
            for b in 0..2 {
                for c in 0..2 {
                    for d in 0..2 {
                        t[8 * a + 4 * b + 2 * c + d] =
                            copy[8 * (d ^ c) + 4 * (c ^ b) + 2 * (b ^ a) + a];
                    }
                }
            }
        }
    } else {
        for a in 0..2 {
            for b in 0..2 {
                for c in 0..2 {
                    t[4 * a + 2 * b + c] = copy[4 * (c ^ b) + 2 * (b ^ a) + a];
                }
            }
        }
    }
}

fn adst4(t: &mut [i32]) {
    let t0 = i64::from(t[0]);
    let t1 = i64::from(t[1]);
    let t2 = i64::from(t[2]);
    let t3 = i64::from(t[3]);
    let s0 = SINPI_1_9 * t0;
    let s1 = SINPI_2_9 * t0;
    let s2 = SINPI_3_9 * t1;
    let s3 = SINPI_4_9 * t2;
    let s4 = SINPI_1_9 * t2;
    let s5 = SINPI_2_9 * t3;
    let s6 = SINPI_4_9 * t3;
    let v = t0 - t2 + t3;
    let s7 = SINPI_3_9 * v;
    let x0 = s0 + s3 + s5;
    let x1 = s1 - s4 - s6;
    let x2 = s7;
    let x3 = s2;
    let o0 = x0 + x3;
    let o1 = x1 + x3;
    let o2 = x2;
    let o3 = x0 + x1 - x3;
    t[0] = round2(o0, 14);
    t[1] = round2(o1, 14);
    t[2] = round2(o2, 14);
    t[3] = round2(o3, 14);
}

#[inline]
fn sb(t: &[i32], s: &mut [i64], a: usize, b: usize, angle: i32, flip: bool) {
    let (ta, tb) = (i64::from(t[a]), i64::from(t[b]));
    let c = i64::from(cos64(angle));
    let sn = i64::from(sin64(angle));
    // Section 8.7.1.1 requires 24 + BitDepth bits of precision for the ADST
    // intermediate array; 64 bits keeps 12-bit streams from overflowing.
    s[a] = ta * c - tb * sn;
    s[b] = ta * sn + tb * c;
    if flip {
        s.swap(a, b);
    }
}

#[inline]
fn sh(t: &mut [i32], s: &[i64], a: usize, b: usize) {
    t[a] = round2(s[a] + s[b], 14);
    t[b] = round2(s[a] - s[b], 14);
}

fn adst8(t: &mut [i32]) {
    adst_input_permute(t, 3);
    let mut s = [0i64; 8];
    for i in 0..4 {
        sb(t, &mut s, 2 * i, 1 + 2 * i, 30 - 8 * i as i32, true);
    }
    for i in 0..4 {
        sh(t, &s, i, 4 + i);
    }
    for i in 0..2 {
        sb(t, &mut s, 4 + 3 * i, 5 + i, 24 - 16 * i as i32, true);
    }
    for i in 0..2 {
        sh(t, &s, 4 + i, 6 + i);
    }
    for i in 0..2 {
        hadamard(t, i, 2 + i, false);
    }
    for i in 0..2 {
        butterfly(t, 2 + 4 * i, 3 + 4 * i, 16, true);
    }
    adst_output_permute(t, 3);
    for i in 0..4 {
        t[1 + 2 * i] = -t[1 + 2 * i];
    }
}

fn adst16(t: &mut [i32]) {
    adst_input_permute(t, 4);
    let mut s = [0i64; 16];
    for i in 0..8 {
        sb(t, &mut s, 2 * i, 1 + 2 * i, 31 - 4 * i as i32, true);
    }
    for i in 0..8 {
        sh(t, &s, i, 8 + i);
    }
    for i in 0..4 {
        sb(t, &mut s, 8 + 2 * i, 9 + 2 * i, 28 - 16 * i as i32, true);
    }
    for i in 0..4 {
        sh(t, &s, 8 + i, 12 + i);
    }
    for i in 0..4 {
        hadamard(t, i, 4 + i, false);
    }
    for i in 0..2 {
        for j in 0..2 {
            sb(
                t,
                &mut s,
                4 + 8 * i + 3 * j,
                5 + 8 * i + j,
                24 - 16 * j as i32,
                true,
            );
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            sh(t, &s, 4 + 8 * j + i, 6 + 8 * j + i);
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            hadamard(t, 8 * j + i, 2 + 8 * j + i, false);
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            butterfly(
                t,
                2 + 4 * j + 8 * i,
                3 + 4 * j + 8 * i,
                48 + 64 * ((i ^ j) as i32),
                false,
            );
        }
    }
    adst_output_permute(t, 4);
    for i in 0..2 {
        for j in 0..2 {
            t[1 + 12 * j + 2 * i] = -t[1 + 12 * j + 2 * i];
        }
    }
}

pub(crate) fn adst(t: &mut [i32], n: u32) {
    match n {
        2 => adst4(t),
        3 => adst8(t),
        _ => adst16(t),
    }
}

fn wht(t: &mut [i32], shift: u32) {
    let mut a = t[0] >> shift;
    let mut c = t[1] >> shift;
    let mut d = t[2] >> shift;
    let mut b = t[3] >> shift;
    a += c;
    d -= b;
    let e = (a - d) >> 1;
    b = e - b;
    c = e - c;
    a -= b;
    d += c;
    t[0] = a;
    t[1] = b;
    t[2] = c;
    t[3] = d;
}

/// Applies the 2D inverse transform in place. `coef` holds dequantized
/// coefficients in raster order.
pub(crate) fn inverse(coef: &mut [i32], n: u32, tx_type: u8, lossless: bool) {
    let n0 = 1usize << n;
    let mut t = [0i32; 32];
    for row in 0..n0 {
        let slice = &mut coef[row * n0..row * n0 + n0];
        if !slice.iter().any(|&c| c != 0) {
            continue;
        }
        t[..n0].copy_from_slice(slice);
        if lossless {
            wht(&mut t[..4], 2);
        } else if tx_type == DCT_DCT || tx_type == ADST_DCT {
            dct_1d(&mut t[..n0], n);
        } else {
            adst(&mut t[..n0], n);
        }
        slice.copy_from_slice(&t[..n0]);
    }
    if !lossless && n >= 3 {
        let kind = u8::from(tx_type != DCT_DCT && tx_type != DCT_ADST);
        let shift = (n + 2).min(6);
        if crate::simd::col_inv_shift(coef, n, kind, Some(shift)) {
            return;
        }
    }
    for col in 0..n0 {
        for row in 0..n0 {
            t[row] = coef[row * n0 + col];
        }
        if lossless {
            wht(&mut t[..4], 0);
        } else if tx_type == DCT_DCT || tx_type == DCT_ADST {
            dct_1d(&mut t[..n0], n);
        } else {
            adst(&mut t[..n0], n);
        }
        if lossless {
            for row in 0..n0 {
                coef[row * n0 + col] = t[row];
            }
        } else {
            let shift = (n + 2).min(6);
            for row in 0..n0 {
                coef[row * n0 + col] = round2(i64::from(t[row]), shift);
            }
        }
    }
}

/// Adds a DC-only DCT_DCT non-lossless transform block directly to `dst`.
pub(crate) fn add_block_dc(dst: &mut [u16], stride: usize, n0: usize, dc_coef: i32, max: i32) {
    let shift = (n0.trailing_zeros() + 2).min(6);
    let c16 = i64::from(cos64(16));
    let v1 = round2(i64::from(dc_coef) * c16, 14);
    let v2 = round2(i64::from(v1) * c16, 14);
    let dc_val = round2(i64::from(v2), shift);
    crate::simd::add_block_dc(dst, stride, n0, dc_val, max);
}

/// Adds a transformed block to `dst`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_block(
    dst: &mut [u16],
    stride: usize,
    coef: &[i32],
    n: u32,
    tx_type: u8,
    lossless: bool,
    max: i32,
    tmp: &mut [i32],
) {
    let n0 = 1usize << n;
    // Coefficient scan positions use the specification's column-major
    // raster order while the reconstruction buffer is row-major.
    for y in 0..n0 {
        for x in 0..n0 {
            tmp[y * n0 + x] = coef[x * n0 + y];
        }
    }
    inverse(&mut tmp[..n0 * n0], n, tx_type, lossless);
    // Interior blocks cover `(n0 - 1) * stride + n0` samples; the padded
    // frame storage guarantees that much. Only the bottom/right frame edge
    // needs the per-sample clipping path.
    crate::simd::add_residual(dst, stride, &tmp[..n0 * n0], n0, max);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_block_dc_matches_full_inverse() {
        for n in 2..=5u32 {
            let n0 = 1usize << n;
            let stride = n0 + 7;
            let mut coef = vec![0i32; n0 * n0];
            let mut tmp = vec![0i32; n0 * n0];
            for &dc in &[0, 1, -1, 37, -1234, 16384, -16384, 32767, -32768] {
                coef[0] = dc;
                for &max in &[255i32, 1023, 4095] {
                    for &len in &[n0 * stride, (n0 - 1) * stride + 3] {
                        let base: Vec<u16> = (0..len)
                            .map(|i| ((i * 73 + 19) % (max as usize + 1)) as u16)
                            .collect();
                        let mut full = base.clone();
                        let mut fast = base;
                        add_block(&mut full, stride, &coef, n, DCT_DCT, false, max, &mut tmp);
                        add_block_dc(&mut fast, stride, n0, dc, max);
                        assert_eq!(fast, full, "n={n} dc={dc} max={max} len={len}");
                    }
                }
            }
        }
    }
}
