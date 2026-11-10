//! Film grain synthesis (7.18.3), applied to a copy of the output planes.
use crate::decode::{clip3, round2};
use crate::frame::{Plane, RefFrame};
use crate::tables::GAUSSIAN_SEQUENCE;

struct Rng(u32);

impl Rng {
    fn bits(&mut self, bits: u32) -> i32 {
        let r = self.0;
        let bit = (r ^ (r >> 1) ^ (r >> 3) ^ (r >> 12)) & 1;
        let r = (r >> 1) | (bit << 15);
        self.0 = r;
        ((r >> (16 - bits)) & ((1 << bits) - 1)) as i32
    }
}

fn coeff(v: i8) -> i32 {
    v as u8 as i32 - 128
}

/// Returns the output planes with film grain noise added.
pub fn apply(f: &RefFrame, mc_identity: bool) -> [Plane; 3] {
    let g = &f.header.grain;
    let mut out: [Plane; 3] = std::array::from_fn(|p| {
        if p < f.num_planes {
            f.planes[p].to_plane()
        } else {
            Plane::default()
        }
    });
    let bd = f.bit_depth as u32;
    let (sx, sy) = (f.sub_x as usize, f.sub_y as usize);
    let (w, h) = (f.upscaled_width, f.frame_height);
    let num_planes = f.num_planes;
    let center = 128 << (bd - 8);
    let gmin = -center;
    let gmax = (256 << (bd - 8)) - 1 - center;
    let from_luma = g.flags.chroma_scaling_from_luma() != 0;
    let overlap = g.flags.overlap_flag() != 0;
    let (ny, ncb, ncr) = (
        g.num_y_points as usize,
        g.num_cb_points as usize,
        g.num_cr_points as usize,
    );
    let seed = g.grain_seed as u32;

    // 7.18.3.3 generate grain.
    let shift = 12 - bd + g.grain_scale_shift as u32;
    let mut rng = Rng(seed);
    let mut luma = vec![[0i32; 82]; 73];
    for row in luma.iter_mut() {
        for v in row.iter_mut() {
            let gv = if ny > 0 {
                GAUSSIAN_SEQUENCE[rng.bits(11) as usize] as i32
            } else {
                0
            };
            *v = round2(gv, shift);
        }
    }
    let lag = g.ar_coeff_lag as i32;
    let ar_shift = g.ar_coeff_shift_minus_6 as u32 + 6;
    for y in 3..73 {
        for x in 3..82 - 3 {
            let mut s = 0;
            let mut pos = 0;
            'rows: for dr in -lag..=0 {
                for dc in -lag..=lag {
                    if dr == 0 && dc == 0 {
                        break 'rows;
                    }
                    let c = coeff(g.ar_coeffs_y_plus_128[pos]);
                    s += luma[(y as i32 + dr) as usize][(x as i32 + dc) as usize] * c;
                    pos += 1;
                }
            }
            luma[y][x] = clip3(gmin, gmax, luma[y][x] + round2(s, ar_shift));
        }
    }
    let cw = if sx != 0 { 44 } else { 82 };
    let ch = if sy != 0 { 38 } else { 73 };
    let mut cb = vec![vec![0i32; cw]; ch];
    let mut cr = vec![vec![0i32; cw]; ch];
    if num_planes > 1 {
        for (arr, xor, n) in [(&mut cb, 0xb524, ncb), (&mut cr, 0x49d8, ncr)] {
            let mut rng = Rng(seed ^ xor);
            for row in arr.iter_mut() {
                for v in row.iter_mut() {
                    let gv = if n > 0 || from_luma {
                        GAUSSIAN_SEQUENCE[rng.bits(11) as usize] as i32
                    } else {
                        0
                    };
                    *v = round2(gv, shift);
                }
            }
        }
        for y in 3..ch {
            for x in 3..cw - 3 {
                let (mut s0, mut s1) = (0, 0);
                let mut pos = 0;
                'rows: for dr in -lag..=0 {
                    for dc in -lag..=lag {
                        let c0 = coeff(g.ar_coeffs_cb_plus_128[pos]);
                        let c1 = coeff(g.ar_coeffs_cr_plus_128[pos]);
                        if dr == 0 && dc == 0 {
                            if ny > 0 {
                                let lx = ((x - 3) << sx) + 3;
                                let ly = ((y - 3) << sy) + 3;
                                let mut l = 0;
                                for i in 0..=sy {
                                    for j in 0..=sx {
                                        l += luma[ly + i][lx + j];
                                    }
                                }
                                let l = round2(l, (sx + sy) as u32);
                                s0 += l * c0;
                                s1 += l * c1;
                            }
                            break 'rows;
                        }
                        let yy = (y as i32 + dr) as usize;
                        let xx = (x as i32 + dc) as usize;
                        s0 += cb[yy][xx] * c0;
                        s1 += cr[yy][xx] * c1;
                        pos += 1;
                    }
                }
                cb[y][x] = clip3(gmin, gmax, cb[y][x] + round2(s0, ar_shift));
                cr[y][x] = clip3(gmin, gmax, cr[y][x] + round2(s1, ar_shift));
            }
        }
    }

    // 7.18.3.4 scaling lookup.
    let mut lut = [[0i32; 256]; 3];
    for (plane, l) in lut.iter_mut().enumerate().take(num_planes) {
        let (vals, scal, n): (&[u8], &[u8], usize) = if plane == 0 || from_luma {
            (&g.point_y_value[..], &g.point_y_scaling[..], ny)
        } else if plane == 1 {
            (&g.point_cb_value[..], &g.point_cb_scaling[..], ncb)
        } else {
            (&g.point_cr_value[..], &g.point_cr_scaling[..], ncr)
        };
        if n == 0 {
            continue;
        }
        for x in 0..vals[0] as usize {
            l[x] = scal[0] as i32;
        }
        for i in 0..n - 1 {
            let dy = scal[i + 1] as i32 - scal[i] as i32;
            let dx = vals[i + 1] as i32 - vals[i] as i32;
            let delta = dy * ((65536 + (dx >> 1)) / dx);
            for x in 0..dx {
                l[vals[i] as usize + x as usize] = scal[i] as i32 + ((x * delta + 32768) >> 16);
            }
        }
        for x in vals[n - 1] as usize..256 {
            l[x] = scal[n - 1] as i32;
        }
    }
    let scale_lut = |plane: usize, index: i32| -> i32 {
        let shift = bd - 8;
        let x = index >> shift;
        let rem = index - (x << shift);
        if bd == 8 || x == 255 {
            lut[plane][x as usize]
        } else {
            let start = lut[plane][x as usize];
            let end = lut[plane][x as usize + 1];
            start + round2((end - start) * rem, shift)
        }
    };

    // 7.18.3.5 noise stripes.
    let stripes = (h + 1) / 2 / 16 + 1;
    let sw = [w + 64, ((w + sx) >> sx) + 64, ((w + sx) >> sx) + 64];
    let mut noise: Vec<[Vec<i32>; 3]> = Vec::with_capacity(stripes);
    let mut luma_num = 0u32;
    let mut y = 0;
    while y < (h + 1) / 2 {
        let mut st: [Vec<i32>; 3] = [
            vec![0; 34 * sw[0]],
            vec![0; (34 >> sy) * sw[1]],
            vec![0; (34 >> sy) * sw[2]],
        ];
        let mut rng =
            Rng(seed ^ (((luma_num * 37 + 178) & 255) << 8) ^ ((luma_num * 173 + 105) & 255));
        let mut x = 0;
        while x < (w + 1) / 2 {
            let r = rng.bits(8) as usize;
            let (ox, oy) = (r >> 4, r & 15);
            for (plane, s) in st.iter_mut().enumerate().take(num_planes) {
                let (psx, psy) = if plane > 0 { (sx, sy) } else { (0, 0) };
                let pox = if psx != 0 { 6 + ox } else { 9 + ox * 2 };
                let poy = if psy != 0 { 6 + oy } else { 9 + oy * 2 };
                let stride = sw[plane];
                for i in 0..34 >> psy {
                    for j in 0..34 >> psx {
                        let mut gv = match plane {
                            0 => luma[poy + i][pox + j],
                            1 => cb[poy + i][pox + j],
                            _ => cr[poy + i][pox + j],
                        };
                        if psx == 0 {
                            let idx = i * stride + x * 2 + j;
                            if j < 2 && overlap && x > 0 {
                                let old = s[idx];
                                gv = if j == 0 {
                                    old * 27 + gv * 17
                                } else {
                                    old * 17 + gv * 27
                                };
                                gv = clip3(gmin, gmax, round2(gv, 5));
                            }
                            s[idx] = gv;
                        } else {
                            let idx = i * stride + x + j;
                            if j == 0 && overlap && x > 0 {
                                let old = s[idx];
                                gv = clip3(gmin, gmax, round2(old * 23 + gv * 22, 5));
                            }
                            s[idx] = gv;
                        }
                    }
                }
            }
            x += 16;
        }
        noise.push(st);
        luma_num += 1;
        y += 16;
    }
    let noise_at = |plane: usize, yy: usize, xx: usize| -> i32 {
        let psy = if plane > 0 { sy } else { 0 };
        let ln = yy >> (5 - psy);
        let i = yy - (ln << (5 - psy));
        let stride = sw[plane];
        let mut gv = noise[ln][plane][i * stride + xx];
        if psy == 0 {
            if i < 2 && ln > 0 && overlap {
                let old = noise[ln - 1][plane][(i + 32) * stride + xx];
                gv = if i == 0 {
                    old * 27 + gv * 17
                } else {
                    old * 17 + gv * 27
                };
                gv = clip3(gmin, gmax, round2(gv, 5));
            }
        } else if i < 1 && ln > 0 && overlap {
            let old = noise[ln - 1][plane][(i + 16) * stride + xx];
            gv = clip3(gmin, gmax, round2(old * 23 + gv * 22, 5));
        }
        gv
    };

    // Blend.
    let (min_v, max_luma, max_chroma) = if g.flags.clip_to_restricted_range() != 0 {
        let ml = 235 << (bd - 8);
        (
            16 << (bd - 8),
            ml,
            if mc_identity { ml } else { 240 << (bd - 8) },
        )
    } else {
        let m = (256 << (bd - 8)) - 1;
        (0, m, m)
    };
    let pix_max = (1i32 << bd) - 1;
    let scaling_shift = g.grain_scaling_minus_8 as u32 + 8;
    let src = &f.planes;
    if num_planes > 1 {
        let chroma = [
            (1, ncb, g.cb_mult, g.cb_luma_mult, g.cb_offset),
            (2, ncr, g.cr_mult, g.cr_luma_mult, g.cr_offset),
        ];
        for yy in 0..(h + sy) >> sy {
            for xx in 0..(w + sx) >> sx {
                let lx = xx << sx;
                let ly = yy << sy;
                let lnx = (lx + 1).min(w - 1);
                let avg = if sx != 0 {
                    round2(src[0].at(lx, ly) as i32 + src[0].at(lnx, ly) as i32, 1)
                } else {
                    src[0].at(lx, ly) as i32
                };
                for &(plane, n, mult, luma_mult, offset) in &chroma {
                    if n == 0 && !from_luma {
                        continue;
                    }
                    let orig = src[plane].at(xx, yy) as i32;
                    let merged = if from_luma {
                        avg
                    } else {
                        let combined = avg * (luma_mult as i32 - 128) + orig * (mult as i32 - 128);
                        clip3(
                            0,
                            pix_max,
                            (combined >> 6) + ((offset as i32 - 256) << (bd - 8)),
                        )
                    };
                    let nz = round2(
                        scale_lut(plane, merged) * noise_at(plane, yy, xx),
                        scaling_shift,
                    );
                    out[plane].set(xx, yy, clip3(min_v, max_chroma, orig + nz) as u16);
                }
            }
        }
    }
    if ny > 0 {
        for yy in 0..h {
            for xx in 0..w {
                let orig = src[0].at(xx, yy) as i32;
                let nz = round2(scale_lut(0, orig) * noise_at(0, yy, xx), scaling_shift);
                out[0].set(xx, yy, clip3(min_v, max_luma, orig + nz) as u16);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_register_follows_the_spec_lfsr() {
        let mut r = Rng(1);
        // bit = 1, r = 0x8000, top 8 bits = 0x80.
        assert_eq!(r.bits(8), 0x80);
        assert_eq!(r.0, 0x8000);
    }
}
