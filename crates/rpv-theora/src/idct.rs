//! VP3 integer inverse DCT, bit-exact with the portable reference path.

const C1S7: i32 = 64277;
const C2S6: i32 = 60547;
const C3S5: i32 = 54491;
const C4S4: i32 = 46341;
const C5S3: i32 = 36410;
const C6S2: i32 = 25080;
const C7S1: i32 = 12785;

#[inline]
fn m(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b) >> 16
}

#[inline]
fn clip8(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// Transform in place (matching the reference int16 storage), then either
/// place (`put`) or add to the destination block.
fn transform(block: &mut [i16; 64], dst: &mut [u8], base: usize, step: isize, put: bool) {
    // Rows.
    for col in 0..8 {
        let mut ip = [0i32; 8];
        for row in 0..8 {
            ip[row] = block[row * 8 + col] as i32;
        }
        if ip[0] | ip[1] | ip[2] | ip[3] | ip[4] | ip[5] | ip[6] | ip[7] == 0 {
            continue;
        }
        let a = m(C1S7, ip[1]) + m(C7S1, ip[7]);
        let b = m(C7S1, ip[1]) - m(C1S7, ip[7]);
        let c = m(C3S5, ip[3]) + m(C5S3, ip[5]);
        let d = m(C3S5, ip[5]) - m(C5S3, ip[3]);
        let ad = m(C4S4, a - c);
        let bd = m(C4S4, b - d);
        let cd = a + c;
        let dd = b + d;
        let e = m(C4S4, ip[0] + ip[4]);
        let f = m(C4S4, ip[0] - ip[4]);
        let g = m(C2S6, ip[2]) + m(C6S2, ip[6]);
        let h = m(C6S2, ip[2]) - m(C2S6, ip[6]);
        let ed = e - g;
        let gd = e + g;
        let add = f + ad;
        let bdd = bd - h;
        let fd = f - ad;
        let hd = bd + h;
        let out = [
            gd + cd,
            add + hd,
            add - hd,
            ed + dd,
            ed - dd,
            fd + bdd,
            fd - bdd,
            gd - cd,
        ];
        for row in 0..8 {
            block[row * 8 + col] = out[row] as i16;
        }
    }
    static IDCT_DEBUG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *IDCT_DEBUG.get_or_init(|| std::env::var_os("IDCTDEBUG").is_some()) {
        eprintln!("AFTERROW: {:?}", block);
    }
    // Columns, also the vertical transform feeding the pixels.
    for row in 0..8 {
        let ip = &block[row * 8..row * 8 + 8];
        let dc_only = ip[1] | ip[2] | ip[3] | ip[4] | ip[5] | ip[6] | ip[7] == 0;
        if dc_only {
            if put {
                let value = clip8(128 + ((C4S4 * ip[0] as i32 + (8 << 16)) >> 20));
                for k in 0..8 {
                    dst[(base as isize + k as isize * step + row as isize) as usize] = value;
                }
            } else if ip[0] != 0 {
                let value = (C4S4 * ip[0] as i32 + (8 << 16)) >> 20;
                for k in 0..8 {
                    let at = (base as isize + k as isize * step + row as isize) as usize;
                    dst[at] = clip8(dst[at] as i32 + value);
                }
            }
            continue;
        }
        let a = m(C1S7, ip[1] as i32) + m(C7S1, ip[7] as i32);
        let b = m(C7S1, ip[1] as i32) - m(C1S7, ip[7] as i32);
        let c = m(C3S5, ip[3] as i32) + m(C5S3, ip[5] as i32);
        let d = m(C3S5, ip[5] as i32) - m(C5S3, ip[3] as i32);
        let ad = m(C4S4, a - c);
        let bd = m(C4S4, b - d);
        let cd = a + c;
        let dd = b + d;
        let mut e = m(C4S4, ip[0] as i32 + ip[4] as i32) + 8;
        let mut f = m(C4S4, ip[0] as i32 - ip[4] as i32) + 8;
        if put {
            e += 16 * 128;
            f += 16 * 128;
        }
        let g = m(C2S6, ip[2] as i32) + m(C6S2, ip[6] as i32);
        let h = m(C6S2, ip[2] as i32) - m(C2S6, ip[6] as i32);
        let ed = e - g;
        let gd = e + g;
        let add = f + ad;
        let bdd = bd - h;
        let fd = f - ad;
        let hd = bd + h;
        let out = [
            gd + cd,
            add + hd,
            add - hd,
            ed + dd,
            ed - dd,
            fd + bdd,
            fd - bdd,
            gd - cd,
        ];
        for (k, &raw) in out.iter().enumerate() {
            let value = raw >> 4;
            let at = (base as isize + k as isize * step + row as isize) as usize;
            dst[at] = if put {
                clip8(value)
            } else {
                clip8(dst[at] as i32 + value)
            };
        }
    }
}

pub fn idct_put(block: &mut [i16; 64], dst: &mut [u8], base: usize, step: isize) {
    transform(block, dst, base, step, true);
    block.fill(0);
}

pub fn idct_add(block: &mut [i16; 64], dst: &mut [u8], base: usize, step: isize) {
    transform(block, dst, base, step, false);
    block.fill(0);
}

pub fn idct_dc_add(block: &mut [i16; 64], dst: &mut [u8], base: usize, step: isize) {
    let dc = (block[0] as i32 + 15) >> 5;
    for row in 0..8 {
        for col in 0..8 {
            let at = (base as isize + row as isize * step + col as isize) as usize;
            dst[at] = clip8(dst[at] as i32 + dc);
        }
    }
    block[0] = 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dc_only_put_is_flat() {
        let mut block = [0i16; 64];
        block[0] = 8 << 3; // dc * qmat[0] for an intra block
        let mut dst = [0u8; 64];
        idct_put(&mut block, &mut dst, 0, 8);
        assert!(dst.iter().all(|&v| v == 130));
    }
}

#[cfg(test)]
mod vp3_block_tests {
    use super::*;

    #[test]
    fn matches_oracle_block() {
        let mut block: [i16; 64] = [
            -2240, -120, 28, 0, 40, 0, 0, 0, 504, -120, 28, 0, 0, 0, 0, 0, 20, 56, 36, 0, 0, 0, 0,
            0, -108, -200, 0, 0, 0, 0, 0, 0, 156, -112, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut dst = [0u8; 64];
        idct_put(&mut block, &mut dst, 0, 8);
        assert_eq!(&dst[..8], &[63, 74, 79, 62, 36, 27, 41, 59]);
    }
}
