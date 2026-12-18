//! Inverse transforms (specification section 7.13).
use crate::decode::{clip3, round2_64};
use crate::tables::*;

fn cos128(angle: i32) -> i64 {
    let a = angle & 255;
    (if a <= 64 {
        COS128_LOOKUP[a as usize] as i32
    } else if a <= 128 {
        -(COS128_LOOKUP[(128 - a) as usize] as i32)
    } else if a <= 192 {
        -(COS128_LOOKUP[(a - 128) as usize] as i32)
    } else {
        COS128_LOOKUP[(256 - a) as usize] as i32
    }) as i64
}
fn sin128(angle: i32) -> i64 {
    cos128(angle - 64)
}

fn brev(bits: u32, x: usize) -> usize {
    let mut t = 0;
    for i in 0..bits {
        let bit = (x >> i) & 1;
        t += bit << (bits - 1 - i);
    }
    t
}

struct T<'a> {
    t: &'a mut [i32; 64],
    r: u32,
}

impl T<'_> {
    #[inline(always)]
    fn b(&mut self, a: usize, b: usize, angle: i32, flip: bool) {
        let x = self.t[a] as i64 * cos128(angle) - self.t[b] as i64 * sin128(angle);
        let y = self.t[a] as i64 * sin128(angle) + self.t[b] as i64 * cos128(angle);
        self.t[a] = round2_64(x, 12) as i32;
        self.t[b] = round2_64(y, 12) as i32;
        if flip {
            self.t.swap(a, b);
        }
    }
    #[inline(always)]
    fn h(&mut self, a: usize, b: usize, flip: bool) {
        let (a, b) = if flip { (b, a) } else { (a, b) };
        let x = self.t[a] as i64;
        let y = self.t[b] as i64;
        let lo = -(1i64 << (self.r - 1));
        let hi = (1i64 << (self.r - 1)) - 1;
        self.t[a] = clip3(lo, hi, x + y) as i32;
        self.t[b] = clip3(lo, hi, x - y) as i32;
    }

    fn dct(&mut self, n: u32) {
        match n {
            2 => self.dct_n::<2>(),
            3 => self.dct_n::<3>(),
            4 => self.dct_n::<4>(),
            5 => self.dct_n::<5>(),
            _ => self.dct_n::<6>(),
        }
    }

    /// The inverse DCT butterfly network of 7.13.2.3 for 2^N points; the
    /// constant size lets the bit reversals and cosines fold away.
    #[inline(always)]
    fn dct_n<const N: u32>(&mut self) {
        let n = N;
        let n0 = 1usize << n;
        let copy = *self.t;
        for i in 0..n0 {
            self.t[i] = copy[brev(n, i)];
        }
        let n = n as i32;
        let br = |b: u32, x: usize| brev(b, x) as i32;
        if n == 6 {
            for i in 0..16 {
                self.b(32 + i, 63 - i, 63 - 4 * br(4, i), false);
            }
        }
        if n >= 5 {
            for i in 0..8 {
                self.b(16 + i, 31 - i, 6 + (br(3, 7 - i) << 3), false);
            }
        }
        if n == 6 {
            for i in 0..16 {
                self.h(32 + i * 2, 33 + i * 2, i & 1 != 0);
            }
        }
        if n >= 4 {
            for i in 0..4 {
                self.b(8 + i, 15 - i, 12 + (br(2, 3 - i) << 4), false);
            }
        }
        if n >= 5 {
            for i in 0..8 {
                self.h(16 + 2 * i, 17 + 2 * i, i & 1 != 0);
            }
        }
        if n == 6 {
            for i in 0..4 {
                for j in 0..2 {
                    self.b(
                        62 - i * 4 - j,
                        33 + i * 4 + j,
                        60 - 16 * br(2, i) + 64 * j as i32,
                        true,
                    );
                }
            }
        }
        if n >= 3 {
            for i in 0..2 {
                self.b(4 + i, 7 - i, 56 - 32 * i as i32, false);
            }
        }
        if n >= 4 {
            for i in 0..4 {
                self.h(8 + 2 * i, 9 + 2 * i, i & 1 != 0);
            }
        }
        if n >= 5 {
            for i in 0..2 {
                for j in 0..2 {
                    self.b(
                        30 - 4 * i - j,
                        17 + 4 * i + j,
                        24 + ((j as i32) << 6) + ((1 - i as i32) << 5),
                        true,
                    );
                }
            }
        }
        if n == 6 {
            for i in 0..8 {
                for j in 0..2 {
                    self.h(32 + i * 4 + j, 35 + i * 4 - j, i & 1 != 0);
                }
            }
        }
        for i in 0..2 {
            self.b(2 * i, 2 * i + 1, 32 + 16 * i as i32, i == 0);
        }
        if n >= 3 {
            for i in 0..2 {
                self.h(4 + 2 * i, 5 + 2 * i, i != 0);
            }
        }
        if n >= 4 {
            for i in 0..2 {
                self.b(14 - i, 9 + i, 48 + 64 * i as i32, true);
            }
        }
        if n >= 5 {
            for i in 0..4 {
                for j in 0..2 {
                    self.h(16 + 4 * i + j, 19 + 4 * i - j, i & 1 != 0);
                }
            }
        }
        if n == 6 {
            for i in 0..2 {
                for j in 0..4 {
                    self.b(
                        61 - i * 8 - j,
                        34 + i * 8 + j,
                        56 - i as i32 * 32 + (j as i32 >> 1) * 64,
                        true,
                    );
                }
            }
        }
        for i in 0..2 {
            self.h(i, 3 - i, false);
        }
        if n >= 3 {
            self.b(6, 5, 32, true);
        }
        if n >= 4 {
            for i in 0..2 {
                for j in 0..2 {
                    self.h(8 + 4 * i + j, 11 + 4 * i - j, i != 0);
                }
            }
        }
        if n >= 5 {
            for i in 0..4 {
                self.b(29 - i, 18 + i, 48 + (i as i32 >> 1) * 64, true);
            }
        }
        if n == 6 {
            for i in 0..4 {
                for j in 0..4 {
                    self.h(32 + 8 * i + j, 39 + 8 * i - j, i & 1 != 0);
                }
            }
        }
        if n >= 3 {
            for i in 0..4 {
                self.h(i, 7 - i, false);
            }
        }
        if n >= 4 {
            for i in 0..2 {
                self.b(13 - i, 10 + i, 32, true);
            }
        }
        if n >= 5 {
            for i in 0..2 {
                for j in 0..4 {
                    self.h(16 + i * 8 + j, 23 + i * 8 - j, i != 0);
                }
            }
        }
        if n == 6 {
            for i in 0..8 {
                self.b(59 - i, 36 + i, if i < 4 { 48 } else { 112 }, true);
            }
        }
        if n >= 4 {
            for i in 0..8 {
                self.h(i, 15 - i, false);
            }
        }
        if n >= 5 {
            for i in 0..4 {
                self.b(27 - i, 20 + i, 32, true);
            }
        }
        if n == 6 {
            for i in 0..8 {
                self.h(32 + i, 47 - i, false);
                self.h(48 + i, 63 - i, true);
            }
        }
        if n >= 5 {
            for i in 0..16 {
                self.h(i, 31 - i, false);
            }
        }
        if n == 6 {
            for i in 0..8 {
                self.b(55 - i, 40 + i, 32, true);
            }
        }
        if n == 6 {
            for i in 0..32 {
                self.h(i, 63 - i, false);
            }
        }
    }

    fn adst_in_perm(&mut self, n: u32) {
        let n0 = 1usize << n;
        let copy = *self.t;
        for i in 0..n0 {
            let idx = if i & 1 != 0 { i - 1 } else { n0 - i - 1 };
            self.t[i] = copy[idx];
        }
    }

    fn adst_out_perm(&mut self, n: u32) {
        let n0 = 1usize << n;
        let copy = *self.t;
        for i in 0..n0 {
            let a = (i >> 3) & 1;
            let b = ((i >> 2) & 1) ^ ((i >> 3) & 1);
            let c = ((i >> 1) & 1) ^ ((i >> 2) & 1);
            let d = (i & 1) ^ ((i >> 1) & 1);
            let idx = ((d << 3) | (c << 2) | (b << 1) | a) >> (4 - n);
            self.t[i] = if i & 1 != 0 { -copy[idx] } else { copy[idx] };
        }
    }

    fn adst4(&mut self) {
        let t: [i64; 4] = [
            self.t[0] as i64,
            self.t[1] as i64,
            self.t[2] as i64,
            self.t[3] as i64,
        ];
        let (s1, s2, s3, s4) = (
            SINPI_1_9 as i64,
            SINPI_2_9 as i64,
            SINPI_3_9 as i64,
            SINPI_4_9 as i64,
        );
        let mut s = [0i64; 7];
        s[0] = s1 * t[0];
        s[1] = s2 * t[0];
        s[2] = s3 * t[1];
        s[3] = s4 * t[2];
        s[4] = s1 * t[2];
        s[5] = s2 * t[3];
        s[6] = s4 * t[3];
        let a7 = t[0] - t[2];
        let b7 = a7 + t[3];
        s[0] += s[3];
        s[1] -= s[4];
        s[3] = s[2];
        s[2] = s3 * b7;
        s[0] += s[5];
        s[1] -= s[6];
        let x0 = s[0] + s[3];
        let x1 = s[1] + s[3];
        let x2 = s[2];
        let x3 = s[0] + s[1] - s[3];
        self.t[0] = round2_64(x0, 12) as i32;
        self.t[1] = round2_64(x1, 12) as i32;
        self.t[2] = round2_64(x2, 12) as i32;
        self.t[3] = round2_64(x3, 12) as i32;
    }

    fn adst8(&mut self) {
        self.adst_in_perm(3);
        for i in 0..4 {
            self.b(2 * i, 2 * i + 1, 60 - 16 * i as i32, true);
        }
        for i in 0..4 {
            self.h(i, 4 + i, false);
        }
        for i in 0..2 {
            self.b(4 + 3 * i, 5 + i, 48 - 32 * i as i32, true);
        }
        for i in 0..2 {
            for j in 0..2 {
                self.h(4 * j + i, 2 + 4 * j + i, false);
            }
        }
        for i in 0..2 {
            self.b(2 + 4 * i, 3 + 4 * i, 32, true);
        }
        self.adst_out_perm(3);
    }

    fn adst16(&mut self) {
        self.adst_in_perm(4);
        for i in 0..8 {
            self.b(2 * i, 2 * i + 1, 62 - 8 * i as i32, true);
        }
        for i in 0..8 {
            self.h(i, 8 + i, false);
        }
        for i in 0..2 {
            self.b(8 + 2 * i, 9 + 2 * i, 56 - 32 * i as i32, true);
            self.b(13 + 2 * i, 12 + 2 * i, 8 + 32 * i as i32, true);
        }
        for i in 0..4 {
            for j in 0..2 {
                self.h(8 * j + i, 4 + 8 * j + i, false);
            }
        }
        for i in 0..2 {
            for j in 0..2 {
                self.b(4 + 8 * j + 3 * i, 5 + 8 * j + i, 48 - 32 * i as i32, true);
            }
        }
        for i in 0..2 {
            for j in 0..4 {
                self.h(4 * j + i, 2 + 4 * j + i, false);
            }
        }
        for i in 0..4 {
            self.b(2 + 4 * i, 3 + 4 * i, 32, true);
        }
        self.adst_out_perm(4);
    }

    fn adst(&mut self, n: u32) {
        match n {
            2 => self.adst4(),
            3 => self.adst8(),
            _ => self.adst16(),
        }
    }

    fn identity(&mut self, n: u32) {
        let n0 = 1usize << n;
        for i in 0..n0 {
            let v = self.t[i] as i64;
            self.t[i] = match n {
                2 => round2_64(v * 5793, 12),
                3 => v * 2,
                4 => round2_64(v * 11586, 12),
                _ => v * 4,
            } as i32;
        }
    }

    fn wht(&mut self, shift: u32) {
        let mut a = self.t[0] >> shift;
        let mut c = self.t[1] >> shift;
        let mut d = self.t[2] >> shift;
        let mut b = self.t[3] >> shift;
        a += c;
        d -= b;
        let e = (a - d) >> 1;
        b = e - b;
        c = e - c;
        a -= b;
        d += c;
        self.t[0] = a;
        self.t[1] = b;
        self.t[2] = c;
        self.t[3] = d;
    }
}

fn row_kind(t: i32) -> u8 {
    if t == DCT_DCT || t == ADST_DCT || t == FLIPADST_DCT || t == H_DCT {
        0
    } else if t == DCT_ADST
        || t == ADST_ADST
        || t == DCT_FLIPADST
        || t == FLIPADST_FLIPADST
        || t == ADST_FLIPADST
        || t == FLIPADST_ADST
        || t == H_ADST
        || t == H_FLIPADST
    {
        1
    } else {
        2
    }
}

fn col_kind(t: i32) -> u8 {
    if t == DCT_DCT || t == DCT_ADST || t == DCT_FLIPADST || t == V_DCT {
        0
    } else if t == ADST_DCT
        || t == ADST_ADST
        || t == FLIPADST_DCT
        || t == FLIPADST_FLIPADST
        || t == ADST_FLIPADST
        || t == FLIPADST_ADST
        || t == V_ADST
        || t == V_FLIPADST
    {
        1
    } else {
        2
    }
}

/// 2D inverse transform of `dequant` (row stride 64) into `res`, row-major
/// with stride equal to the transform width. Only the first `rows` rows of
/// `dequant` may be non-zero: a zero row transforms to zero under every
/// kernel, so those rows are skipped, and a column equal to the previous one
/// reuses its result. Both shortcuts give exactly the specification's
/// output.
pub fn inverse_2d(
    dequant: &[i32],
    rows: usize,
    tx: usize,
    tx_type: u8,
    lossless: bool,
    bd: u32,
    res: &mut [i32],
) {
    let log2w = TX_WIDTH_LOG2[tx] as u32;
    let log2h = TX_HEIGHT_LOG2[tx] as u32;
    let w = 1usize << log2w;
    let h = 1usize << log2h;
    let row_shift = if lossless {
        0
    } else {
        TRANSFORM_ROW_SHIFT[tx] as u32
    };
    let col_shift = if lossless { 0 } else { 4 };
    let row_clamp = bd + 8;
    let col_clamp = (bd + 6).max(16);
    let t32 = tx_type as i32;
    let res = &mut res[..w * h];
    let mut buf = [0i32; 64];
    let rk = row_kind(t32);
    let ck = col_kind(t32);
    let lo = -(1i32 << (col_clamp - 1));
    let hi = (1i32 << (col_clamp - 1)) - 1;
    let in_w = w.min(32);
    let rect = (log2w as i32 - log2h as i32).abs() == 1;
    if rows == 0 {
        res.fill(0);
        return;
    }
    if !lossless && rows == 1 && rk == 0 && ck == 0 && dequant[1..in_w].iter().all(|&v| v == 0) {
        let mut v = dequant[0];
        if rect {
            v = round2_64(v as i64 * 2896, 12) as i32;
        }
        let rclip_lo = -(1i64 << (row_clamp - 1));
        let rclip_hi = (1i64 << (row_clamp - 1)) - 1;
        let row0 = clip3(rclip_lo, rclip_hi, round2_64(v as i64 * cos128(32), 12));
        let row0 = clip3(lo, hi, round2_64(row0, row_shift) as i32);
        let cclip_lo = -(1i64 << (col_clamp - 1));
        let cclip_hi = (1i64 << (col_clamp - 1)) - 1;
        let col0 = clip3(cclip_lo, cclip_hi, round2_64(row0 as i64 * cos128(32), 12));
        let out = round2_64(col0, col_shift) as i32;
        res.fill(out);
        return;
    }
    for i in 0..h {
        let out = &mut res[i * w..(i + 1) * w];
        if i >= rows.min(32) || dequant[i * 64..i * 64 + in_w].iter().all(|&v| v == 0) {
            out.fill(0);
            continue;
        }
        buf[..in_w].copy_from_slice(&dequant[i * 64..i * 64 + in_w]);
        buf[in_w..w].fill(0);
        if rect {
            for v in buf.iter_mut().take(w) {
                *v = round2_64(*v as i64 * 2896, 12) as i32;
            }
        }
        let mut t = T {
            t: &mut buf,
            r: row_clamp,
        };
        if lossless {
            t.wht(2);
        } else if rk == 0 {
            t.dct(log2w);
        } else if rk == 1 {
            t.adst(log2w);
        } else {
            t.identity(log2w);
        }
        for (o, &v) in out.iter_mut().zip(buf.iter()) {
            *o = clip3(lo, hi, round2_64(v as i64, row_shift) as i32);
        }
    }
    let mut prev = [0i32; 64];
    let mut prev_out = [0i32; 64];
    for j in 0..w {
        for i in 0..h {
            buf[i] = res[i * w + j];
        }
        if j > 0 && buf[..h] == prev[..h] {
            for i in 0..h {
                res[i * w + j] = prev_out[i];
            }
            continue;
        }
        prev[..h].copy_from_slice(&buf[..h]);
        let mut t = T {
            t: &mut buf,
            r: col_clamp,
        };
        if lossless {
            t.wht(0);
        } else if ck == 0 {
            t.dct(log2h);
        } else if ck == 1 {
            t.adst(log2h);
        } else {
            t.identity(log2h);
        }
        for i in 0..h {
            let v = round2_64(buf[i] as i64, col_shift) as i32;
            prev_out[i] = v;
            res[i * w + j] = v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inverse_2d_full_ref(
        dequant: &[i32],
        tx: usize,
        tx_type: u8,
        lossless: bool,
        bd: u32,
    ) -> Vec<i32> {
        let log2w = TX_WIDTH_LOG2[tx] as u32;
        let log2h = TX_HEIGHT_LOG2[tx] as u32;
        let w = 1usize << log2w;
        let h = 1usize << log2h;
        let row_shift = if lossless {
            0
        } else {
            TRANSFORM_ROW_SHIFT[tx] as u32
        };
        let col_shift = if lossless { 0 } else { 4 };
        let row_clamp = bd + 8;
        let col_clamp = (bd + 6).max(16);
        let t32 = tx_type as i32;
        let mut res = vec![0i32; w * h];
        let mut buf = [0i32; 64];
        let rk = row_kind(t32);
        let ck = col_kind(t32);
        let lo = -(1i32 << (col_clamp - 1));
        let hi = (1i32 << (col_clamp - 1)) - 1;
        let in_w = w.min(32);
        let rect = (log2w as i32 - log2h as i32).abs() == 1;
        for i in 0..h {
            if i < 32 {
                buf[..in_w].copy_from_slice(&dequant[i * 64..i * 64 + in_w]);
            } else {
                buf[..in_w].fill(0);
            }
            buf[in_w..w].fill(0);
            if rect {
                for v in buf.iter_mut().take(w) {
                    *v = round2_64(*v as i64 * 2896, 12) as i32;
                }
            }
            let mut t = T {
                t: &mut buf,
                r: row_clamp,
            };
            if lossless {
                t.wht(2);
            } else if rk == 0 {
                t.dct(log2w);
            } else if rk == 1 {
                t.adst(log2w);
            } else {
                t.identity(log2w);
            }
            for (o, &v) in res[i * w..(i + 1) * w].iter_mut().zip(buf.iter()) {
                *o = clip3(lo, hi, round2_64(v as i64, row_shift) as i32);
            }
        }
        for j in 0..w {
            for i in 0..h {
                buf[i] = res[i * w + j];
            }
            let mut t = T {
                t: &mut buf,
                r: col_clamp,
            };
            if lossless {
                t.wht(0);
            } else if ck == 0 {
                t.dct(log2h);
            } else if ck == 1 {
                t.adst(log2h);
            } else {
                t.identity(log2h);
            }
            for i in 0..h {
                res[i * w + j] = round2_64(buf[i] as i64, col_shift) as i32;
            }
        }
        res
    }

    #[test]
    fn dc_only_dct4_spreads_evenly() {
        let mut d = vec![0i32; 64 * 64];
        d[0] = 64;
        let mut r = vec![0i32; 16];
        inverse_2d(&d, 1, TX_4X4 as usize, DCT_DCT as u8, false, 8, &mut r);
        assert!(r.iter().all(|&v| v == r[0]), "{r:?}");
    }

    #[test]
    fn dc_only_fast_path_matches_full_across_all_tx_bd_types() {
        let mut d = vec![0i32; 64 * 64];
        let mut got = vec![0i32; 64 * 64];
        for bd in [8u32, 10, 12] {
            for tx in 0..TX_SIZES_ALL as usize {
                for tx_type in 0..16u8 {
                    for lossless in [false, true] {
                        if lossless && (tx != TX_4X4 as usize || tx_type != DCT_DCT as u8) {
                            continue;
                        }
                        for dc in [0, 1, -1, 1024, -1024, (1 << (bd + 6)) - 1, -(1 << (bd + 6))] {
                            d[0] = dc;
                            let rows = usize::from(dc != 0);
                            inverse_2d(&d, rows, tx, tx_type, lossless, bd, &mut got);
                            let exp = inverse_2d_full_ref(&d, tx, tx_type, lossless, bd);
                            let n = (1usize << TX_WIDTH_LOG2[tx]) * (1usize << TX_HEIGHT_LOG2[tx]);
                            assert_eq!(
                                &got[..n],
                                &exp[..n],
                                "mismatch tx={tx} tx_type={tx_type} lossless={lossless} bd={bd} dc={dc}"
                            );
                        }
                    }
                }
            }
        }
    }
}
