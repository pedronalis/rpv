//! Shared AV1 7.18.3 synthesis, extracted from the software decoder.
use crate::restore::grain::Model;
use gaussian::GAUSSIAN_SEQUENCE;
mod gaussian;
fn clip3(lo: i32, hi: i32, v: i32) -> i32 {
    v.clamp(lo, hi)
}
fn round2(x: i32, n: u32) -> i32 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}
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

pub struct Templates {
    luma: [[i32; 82]; 73],
    cb: [[i32; 82]; 73],
    cr: [[i32; 82]; 73],
    lut: [[i32; 256]; 3],
}
impl Templates {
    pub fn new(g: &Model, bd: u32, sub: [usize; 2], num_planes: usize) -> Self {
        let [sx, sy] = sub;
        let center = 128 << (bd - 8);
        let gmin = -center;
        let gmax = center - 1;
        let from_luma = g.flags.chroma_scaling_from_luma() != 0;
        let (ny, ncb, ncr) = (
            g.num_y_points as usize,
            g.num_cb_points as usize,
            g.num_cr_points as usize,
        );
        let seed = g.grain_seed as u32;

        // 7.18.3.3 generate grain.
        let shift = 12 - bd + g.grain_scale_shift as u32;
        let mut rng = Rng(seed);
        let mut luma = [[0i32; 82]; 73];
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
        let mut cb = [[0i32; 82]; 73];
        let mut cr = [[0i32; 82]; 73];
        if num_planes > 1 {
            for (arr, xor, n) in [(&mut cb, 0xb524, ncb), (&mut cr, 0x49d8, ncr)] {
                let mut rng = Rng(seed ^ xor);
                for row in arr[..ch].iter_mut() {
                    for v in row[..cw].iter_mut() {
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
            l[..vals[0] as usize].fill(scal[0] as i32);
            for i in 0..n - 1 {
                let dy = scal[i + 1] as i32 - scal[i] as i32;
                let dx = vals[i + 1] as i32 - vals[i] as i32;
                let delta = dy * ((65536 + (dx >> 1)) / dx);
                for x in 0..dx {
                    l[vals[i] as usize + x as usize] = scal[i] as i32 + ((x * delta + 32768) >> 16);
                }
            }
            l[vals[n - 1] as usize..].fill(scal[n - 1] as i32);
        }
        Self { luma, cb, cr, lut }
    }
    /// Number of `u32` words needed by [`Self::words420_into`].
    pub fn words420_len(width: usize, height: usize) -> usize {
        10200 + width.div_ceil(32) * height.div_ceil(32)
    }
    /// Writes the compute shader's 4:2:0 template/LUT/block-offset layout directly into `s`.
    pub fn words420_into(&self, g: &Model, width: usize, height: usize, s: &mut [u32]) {
        let cols = width.div_ceil(32);
        let rows = height.div_ceil(32);
        let total = Self::words420_len(width, height);
        assert!(s.len() >= total, "av1 grain scratch buffer too small");
        for (p, base) in [(0, 0), (1, 6000), (2, 7680)] {
            if p == 0 {
                for (y, row) in self.luma.iter().enumerate() {
                    for (x, v) in row.iter().enumerate() {
                        s[base + y * 82 + x] = *v as u32;
                    }
                }
            } else {
                let plane = if p == 1 { &self.cb } else { &self.cr };
                for (y, row) in plane[..38].iter().enumerate() {
                    for (x, v) in row[..44].iter().enumerate() {
                        s[base + y * 44 + x] = *v as u32;
                    }
                }
            }
            for (x, v) in self.lut[p].iter().enumerate() {
                s[9400 + p * 256 + x] = *v as u32;
            }
        }
        s[73 * 82..6000].fill(0);
        s[6000 + 38 * 44..7680].fill(0);
        s[7680 + 38 * 44..9400].fill(0);
        s[9400 + 3 * 256..10200].fill(0);
        for row in 0..rows {
            let row = row as u32;
            let mut rng = Rng(u32::from(g.grain_seed)
                ^ (((row * 37 + 178) & 255) << 8)
                ^ ((row * 173 + 105) & 255));
            for col in 0..cols {
                s[10200 + row as usize * cols + col] = rng.bits(8) as u32;
            }
        }
    }
    /// The existing compute shader's template/LUT/block-offset layout, in 4:2:0.
    pub fn words420(&self, g: &Model, width: usize, height: usize) -> Vec<u32> {
        let mut s = vec![0u32; Self::words420_len(width, height)];
        self.words420_into(g, width, height, &mut s);
        s
    }
}
/// Exact integer AV1 output; the decoder retains reference images without grain.
pub fn apply(
    g: &Model,
    bd: u32,
    size: [usize; 2],
    sub: [usize; 2],
    num_planes: usize,
    mc_identity: bool,
    sample: impl Fn(usize, usize, usize) -> u16,
) -> [Vec<u16>; 3] {
    let [w, h] = size;
    let [sx, sy] = sub;
    let mut out = std::array::from_fn(|p| {
        if p >= num_planes {
            return Vec::new();
        }
        let pw = if p == 0 { w } else { (w + sx) >> sx };
        let ph = if p == 0 { h } else { (h + sy) >> sy };
        (0..ph)
            .flat_map(|y| {
                (0..pw).map({
                    let sample = &sample;
                    move |x| sample(p, x, y)
                })
            })
            .collect()
    });
    let center = 128 << (bd - 8);
    let gmin = -center;
    let gmax = center - 1;
    let from_luma = g.flags.chroma_scaling_from_luma() != 0;
    let overlap = g.flags.overlap_flag() != 0;
    let ny = g.num_y_points as usize;
    let ncb = g.num_cb_points as usize;
    let ncr = g.num_cr_points as usize;
    let seed = u32::from(g.grain_seed);
    let Templates { luma, cb, cr, lut } = Templates::new(g, bd, sub, num_planes);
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
    let stripes = h.div_ceil(2) / 16 + 1;
    let sw = [w + 64, ((w + sx) >> sx) + 64, ((w + sx) >> sx) + 64];
    let mut noise: Vec<[Vec<i32>; 3]> = Vec::with_capacity(stripes);
    let mut luma_num = 0u32;
    let mut y = 0;
    while y < h.div_ceil(2) {
        let mut st: [Vec<i32>; 3] = [
            vec![0; 34 * sw[0]],
            vec![0; (34 >> sy) * sw[1]],
            vec![0; (34 >> sy) * sw[2]],
        ];
        let mut rng =
            Rng(seed ^ (((luma_num * 37 + 178) & 255) << 8) ^ ((luma_num * 173 + 105) & 255));
        let mut x = 0;
        while x < w.div_ceil(2) {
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
                    round2(sample(0, lx, ly) as i32 + sample(0, lnx, ly) as i32, 1)
                } else {
                    sample(0, lx, ly) as i32
                };
                for &(plane, n, mult, luma_mult, offset) in &chroma {
                    if n == 0 && !from_luma {
                        continue;
                    }
                    let orig = sample(plane, xx, yy) as i32;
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
                    out[plane][yy * ((w + sx) >> sx) + xx] =
                        clip3(min_v, max_chroma, orig + nz) as u16;
                }
            }
        }
    }
    if ny > 0 {
        for yy in 0..h {
            for xx in 0..w {
                let orig = sample(0, xx, yy) as i32;
                let nz = round2(scale_lut(0, orig) * noise_at(0, yy, xx), scaling_shift);
                out[0][yy * w + xx] = clip3(min_v, max_luma, orig + nz) as u16;
            }
        }
    }
    out
}

pub fn parameters_array(width: u32, height: u32, depth: u8, matrix: u8, g: &Model) -> [u32; 180] {
    let mut p = [0i32; 180];
    let bytes = if depth == 8 { 1 } else { 2 };
    let uv = (width * height * bytes).next_multiple_of(4);
    p[..25].copy_from_slice(&[
        width as i32,
        height as i32,
        i32::from(depth),
        g.grain_seed as i32,
        g.ar_coeff_lag as i32,
        g.ar_coeff_shift_minus_6 as i32 + 6,
        g.grain_scale_shift as i32,
        g.grain_scaling_minus_8 as i32 + 8,
        g.flags.overlap_flag() as i32,
        g.flags.clip_to_restricted_range() as i32,
        g.flags.chroma_scaling_from_luma() as i32,
        i32::from(matrix),
        g.num_y_points as i32,
        g.num_cb_points as i32,
        g.num_cr_points as i32,
        g.cb_mult as i32,
        g.cb_luma_mult as i32,
        g.cb_offset as i32,
        g.cr_mult as i32,
        g.cr_luma_mult as i32,
        g.cr_offset as i32,
        height.div_ceil(32) as i32,
        width.div_ceil(32) as i32,
        uv as i32,
        (uv + width.div_ceil(2) * height.div_ceil(2) * 2 * bytes) as i32,
    ]);
    for (start, coeffs) in [
        (32, g.ar_coeffs_y_plus_128.as_slice()),
        (56, g.ar_coeffs_cb_plus_128.as_slice()),
        (81, g.ar_coeffs_cr_plus_128.as_slice()),
    ] {
        for (i, &v) in coeffs.iter().enumerate() {
            p[start + i] = v as u8 as i32 - 128;
        }
    }
    for (start, x, y) in [
        (
            112,
            g.point_y_value.as_slice(),
            g.point_y_scaling.as_slice(),
        ),
        (
            140,
            g.point_cb_value.as_slice(),
            g.point_cb_scaling.as_slice(),
        ),
        (
            160,
            g.point_cr_value.as_slice(),
            g.point_cr_scaling.as_slice(),
        ),
    ] {
        for (i, (&x, &y)) in x.iter().zip(y).enumerate() {
            p[start + i * 2] = x as i32;
            p[start + i * 2 + 1] = y as i32;
        }
    }
    p.map(|v| v as u32)
}

pub fn parameters(width: u32, height: u32, depth: u8, matrix: u8, g: &Model) -> Vec<u32> {
    parameters_array(width, height, depth, matrix, g).to_vec()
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

    #[test]
    fn stack_templates_and_words420_into_match_reference_layout() {
        let mut g = crate::restore::grain::empty();
        g.grain_seed = 0x1234;
        g.ar_coeff_lag = 3;
        g.ar_coeff_shift_minus_6 = 2;
        g.grain_scale_shift = 1;
        g.grain_scaling_minus_8 = 1;
        g.num_y_points = 3;
        g.point_y_value[..3].copy_from_slice(&[0, 128, 255]);
        g.point_y_scaling[..3].copy_from_slice(&[20, 40, 10]);
        g.num_cb_points = 2;
        g.point_cb_value[..2].copy_from_slice(&[0, 255]);
        g.point_cb_scaling[..2].copy_from_slice(&[15, 25]);
        g.num_cr_points = 2;
        g.point_cr_value[..2].copy_from_slice(&[0, 255]);
        g.point_cr_scaling[..2].copy_from_slice(&[18, 12]);
        for (i, c) in g.ar_coeffs_y_plus_128.iter_mut().enumerate() {
            *c = (120 + (i % 17) as u8) as i8;
        }
        for (i, c) in g.ar_coeffs_cb_plus_128.iter_mut().enumerate() {
            *c = (122 + (i % 13) as u8) as i8;
        }
        for (i, c) in g.ar_coeffs_cr_plus_128.iter_mut().enumerate() {
            *c = (124 + (i % 11) as u8) as i8;
        }
        for depth in [8u32, 10] {
            for from_luma in [false, true] {
                let mut m = g;
                m.flags.set_chroma_scaling_from_luma(u32::from(from_luma));
                m.flags.set_overlap_flag(1);
                let t = Templates::new(&m, depth, [1, 1], 3);
                let vec_words = t.words420(&m, 65, 37);
                let mut buf = vec![0xDEAD_BEEFu32; Templates::words420_len(65, 37)];
                t.words420_into(&m, 65, 37, &mut buf);
                assert_eq!(buf, vec_words);
                let params_arr = parameters_array(65, 37, depth as u8, 1, &m);
                let params_vec = parameters(65, 37, depth as u8, 1, &m);
                assert_eq!(params_arr.as_slice(), params_vec.as_slice());
            }
            for sub in [[1, 1], [1, 0], [0, 0]] {
                let out = apply(&g, depth, [33, 25], sub, 3, false, |p, x, y| {
                    ((p * 17 + x * 3 + y * 5) % 200) as u16 + 16
                });
                assert_eq!(out[0].len(), 33 * 25);
                assert_eq!(
                    out[1].len(),
                    (33usize.div_ceil(1 << sub[0])) * (25usize.div_ceil(1 << sub[1]))
                );
            }
        }
    }
}
