//! CDEF (7.15), superres upscaling (7.16) and loop restoration (7.17).
use crate::decode::{Fd, clip3, floor_log2, round2};
use crate::frame::Plane;
use crate::tables::*;

fn constrain(diff: i32, threshold: i32, damping: i32) -> i32 {
    if threshold == 0 {
        return 0;
    }
    let adj = (damping - floor_log2(threshold as u32) as i32).max(0);
    let mag = clip3(0, diff.abs(), threshold - (diff.abs() >> adj));
    if diff < 0 { -mag } else { mag }
}

impl Fd {
    fn subs(&self, plane: usize) -> (usize, usize) {
        if plane == 0 {
            (0, 0)
        } else {
            (self.sub_x, self.sub_y)
        }
    }

    /// Returns CdefFrame.
    pub(crate) fn cdef(&self) -> [Plane; 3] {
        let mut out = self.cur.clone();
        let c = &self.h.cdef;
        let all_zero = (0..8).all(|i| {
            c.cdef_y_pri_strength[i] == 0
                && c.cdef_y_sec_strength[i] == 0
                && c.cdef_uv_pri_strength[i] == 0
                && c.cdef_uv_sec_strength[i] == 0
        });
        if all_zero {
            return out;
        }
        let s = self.mi_stride;
        for r in (0..self.mi_rows).step_by(2) {
            for col in (0..self.mi_cols).step_by(2) {
                let idx = self.cdef_idx[(r & !15) * s + (col & !15)];
                if idx == -1 {
                    continue;
                }
                let idx = idx as usize;
                let skip = self.mi_at(r, col).skip
                    && self.mi_at(r + 1, col).skip
                    && self.mi_at(r, col + 1).skip
                    && self.mi_at(r + 1, col + 1).skip;
                if skip {
                    continue;
                }
                let shift = self.bit_depth - 8;
                let (y_dir, var) = self.cdef_direction(r, col);
                let mut pri = (c.cdef_y_pri_strength[idx] as i32) << shift;
                let sec = (c.cdef_y_sec_strength[idx] as i32) << shift;
                let dir = if pri == 0 { 0 } else { y_dir };
                let var_str = if (var >> 6) != 0 {
                    floor_log2((var >> 6) as u32).min(12) as i32
                } else {
                    0
                };
                pri = if var != 0 {
                    (pri * (4 + var_str) + 8) >> 4
                } else {
                    0
                };
                let damping = c.cdef_damping_minus_3 as i32 + 3 + shift as i32;
                self.cdef_filter(&mut out, 0, r, col, pri, sec, damping, dir);
                if self.num_planes == 1 {
                    continue;
                }
                let pri = (c.cdef_uv_pri_strength[idx] as i32) << shift;
                let sec = (c.cdef_uv_sec_strength[idx] as i32) << shift;
                let dir = if pri == 0 {
                    0
                } else {
                    CDEF_UV_DIR[self.sub_x][self.sub_y][y_dir] as usize
                };
                let damping = damping - 1;
                self.cdef_filter(&mut out, 1, r, col, pri, sec, damping, dir);
                self.cdef_filter(&mut out, 2, r, col, pri, sec, damping, dir);
            }
        }
        out
    }

    fn cdef_direction(&self, r: usize, c: usize) -> (usize, i32) {
        let mut cost = [0i32; 8];
        let mut partial = [[0i32; 15]; 8];
        let x0 = c << 2;
        let y0 = r << 2;
        let p = &self.cur[0];
        for i in 0..8 {
            for j in 0..8 {
                let x = (p.at(x0 + j, y0 + i) as i32 >> (self.bit_depth - 8)) - 128;
                partial[0][i + j] += x;
                partial[1][i + j / 2] += x;
                partial[2][i] += x;
                partial[3][3 + i - j / 2] += x;
                partial[4][7 + i - j] += x;
                partial[5][3 - i / 2 + j] += x;
                partial[6][j] += x;
                partial[7][i / 2 + j] += x;
            }
        }
        let dt = |i: usize| DIV_TABLE[i] as i32;
        for i in 0..8 {
            cost[2] += partial[2][i] * partial[2][i];
            cost[6] += partial[6][i] * partial[6][i];
        }
        cost[2] *= dt(8);
        cost[6] *= dt(8);
        for i in 0..7 {
            cost[0] += (partial[0][i] * partial[0][i] + partial[0][14 - i] * partial[0][14 - i])
                * dt(i + 1);
            cost[4] += (partial[4][i] * partial[4][i] + partial[4][14 - i] * partial[4][14 - i])
                * dt(i + 1);
        }
        cost[0] += partial[0][7] * partial[0][7] * dt(8);
        cost[4] += partial[4][7] * partial[4][7] * dt(8);
        for i in (1..8).step_by(2) {
            for j in 0..5 {
                cost[i] += partial[i][3 + j] * partial[i][3 + j];
            }
            cost[i] *= dt(8);
            for j in 0..3 {
                cost[i] += (partial[i][j] * partial[i][j]
                    + partial[i][10 - j] * partial[i][10 - j])
                    * dt(2 * j + 2);
            }
        }
        let mut best = 0;
        let mut dir = 0;
        for (i, &v) in cost.iter().enumerate() {
            if v > best {
                best = v;
                dir = i;
            }
        }
        (dir, (best - cost[(dir + 4) & 7]) >> 10)
    }

    #[allow(clippy::too_many_arguments)]
    fn cdef_filter(
        &self,
        out: &mut [Plane; 3],
        plane: usize,
        r: usize,
        c: usize,
        pri: i32,
        sec: i32,
        damping: i32,
        dir: usize,
    ) {
        let shift = self.bit_depth - 8;
        let (sx, sy) = self.subs(plane);
        let x0 = ((c * 4) >> sx) as isize;
        let y0 = ((r * 4) >> sy) as isize;
        let w = 8 >> sx;
        let h = 8 >> sy;
        let src = &self.cur[plane];
        let pt = ((pri >> shift) & 1) as usize;
        let rows = self.mi_rows as isize;
        let cols = self.mi_cols as isize;
        let get = |i: isize, j: isize, d: usize, k: usize, sign: isize| -> Option<i32> {
            let y = y0 + i + sign * CDEF_DIRECTIONS[d][k][0] as isize;
            let x = x0 + j + sign * CDEF_DIRECTIONS[d][k][1] as isize;
            let cr = (y << sy) >> 2;
            let cc = (x << sx) >> 2;
            if cc >= 0 && cc < cols && cr >= 0 && cr < rows {
                Some(src.at(x as usize, y as usize) as i32)
            } else {
                None
            }
        };
        for i in 0..h as isize {
            for j in 0..w as isize {
                let x = src.at((x0 + j) as usize, (y0 + i) as usize) as i32;
                let mut sum = 0;
                let mut max = x;
                let mut min = x;
                for k in 0..2 {
                    for sign in [-1isize, 1] {
                        if let Some(p) = get(i, j, dir, k, sign) {
                            sum += CDEF_PRI_TAPS[pt][k] as i32 * constrain(p - x, pri, damping);
                            max = max.max(p);
                            min = min.min(p);
                        }
                        for off in [6usize, 2] {
                            if let Some(s) = get(i, j, (dir + off) & 7, k, sign) {
                                sum += CDEF_SEC_TAPS[pt][k] as i32 * constrain(s - x, sec, damping);
                                max = max.max(s);
                                min = min.min(s);
                            }
                        }
                    }
                }
                let v = clip3(min, max, x + ((8 + sum - (sum < 0) as i32) >> 4));
                out[plane].set((x0 + j) as usize, (y0 + i) as usize, v as u16);
            }
        }
    }

    /// The upscaling process; returns the input unchanged without superres.
    pub(crate) fn upscale(&self, frame: [Plane; 3]) -> [Plane; 3] {
        if self.upscaled_width == self.frame_width {
            return frame;
        }
        let maxv = (1i32 << self.bit_depth) - 1;
        std::array::from_fn(|plane| {
            if plane >= self.num_planes {
                return Plane::default();
            }
            let (sx, sy) = self.subs(plane);
            let down_w = round2(self.frame_width as i32, sx as u32) as i64;
            let up_w = round2(self.upscaled_width as i32, sx as u32) as i64;
            let plane_h = round2(self.frame_height as i32, sy as u32) as usize;
            let bits = SUPERRES_SCALE_BITS as i64;
            let step = ((down_w << bits) + up_w / 2) / up_w;
            let err = up_w * step - (down_w << bits);
            let mut init = (-((up_w - down_w) << (bits - 1)) + up_w / 2) / up_w
                + (1 << (SUPERRES_EXTRA_BITS - 1))
                - err / 2;
            init &= SUPERRES_SCALE_MASK as i64;
            let mi_w = (self.mi_cols >> sx) as i64;
            let max_x = mi_w * 4 - 1;
            let src = &frame[plane];
            let mut out = Plane::new(up_w as usize + 160, src.rows);
            for y in 0..plane_h {
                for x in 0..up_w {
                    let src_x = -(1 << bits) + init + x * step;
                    let px = src_x >> bits;
                    let sub =
                        ((src_x & SUPERRES_SCALE_MASK as i64) >> SUPERRES_EXTRA_BITS) as usize;
                    let mut sum = 0i32;
                    for k in 0..8 {
                        let sxp =
                            clip3(0, max_x, px + k as i64 - SUPERRES_FILTER_OFFSET as i64) as usize;
                        sum += src.at(sxp, y) as i32 * UPSCALE_FILTER[sub][k] as i32;
                    }
                    out.set(
                        x as usize,
                        y,
                        clip3(0, maxv, round2(sum, FILTER_BITS as u32)) as u16,
                    );
                }
            }
            out
        })
    }

    /// The loop restoration process; returns LrFrame.
    pub(crate) fn loop_restoration(&self, up_cur: &[Plane; 3], up_cdef: &[Plane; 3]) -> [Plane; 3] {
        let mut lr = up_cdef.clone();
        let types = self.h.restoration.FrameRestorationType;
        if types.iter().take(self.num_planes).all(|&t| t == 0) {
            return lr;
        }
        for plane in 0..self.num_planes {
            if types[plane] == 0 {
                continue;
            }
            let (sx, sy) = self.subs(plane);
            let unit_size = self.h.restoration.LoopRestorationSize[plane] as usize;
            let lp = &self.lr[plane];
            let end_x = round2(self.upscaled_width as i32, sx as u32) as usize - 1;
            let end_y = round2(self.frame_height as i32, sy as u32) as usize - 1;
            for y in (0..self.frame_height).step_by(4) {
                for x in (0..self.upscaled_width).step_by(4) {
                    let row = y >> 2;
                    let col = x >> 2;
                    let stripe = (row * 4 + 8) / 64;
                    let stripe_start = (-8 + stripe as isize * 64) >> sy;
                    let stripe_end = stripe_start + (64 >> sy) - 1;
                    let unit_row = (lp.unit_rows - 1).min(((row * 4 + 8) >> sy) / unit_size);
                    let unit_col = (lp.unit_cols - 1).min(((col * 4) >> sx) / unit_size);
                    let px = (col * 4) >> sx;
                    let py = (row * 4) >> sy;
                    let w = (4usize >> sx).min(end_x - px + 1);
                    let h = (4usize >> sy).min(end_y - py + 1);
                    let ctx = Src {
                        cur: &up_cur[plane],
                        cdef: &up_cdef[plane],
                        end_x: end_x as isize,
                        end_y: end_y as isize,
                        stripe_start,
                        stripe_end,
                    };
                    let u = unit_row * lp.unit_cols + unit_col;
                    match lp.kind[u] as i32 {
                        RESTORE_WIENER => {
                            self.wiener(&ctx, &mut lr[plane], lp.wiener[u], px, py, w, h)
                        }
                        RESTORE_SGRPROJ => self.self_guided(
                            &ctx,
                            &mut lr[plane],
                            lp.sgr_set[u] as usize,
                            lp.sgr_xqd[u],
                            px,
                            py,
                            w,
                            h,
                        ),
                        _ => {}
                    }
                }
            }
        }
        lr
    }

    #[allow(clippy::too_many_arguments)]
    fn wiener(
        &self,
        s: &Src,
        out: &mut Plane,
        coeff: [[i32; 3]; 2],
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) {
        let bd = self.bit_depth as i32;
        let r0 = if bd == 12 { 5 } else { 3 };
        let r1 = if bd == 12 { 9 } else { 11 };
        let fil = |c: [i32; 3]| {
            let mut f = [0i32; 7];
            f[3] = 128;
            for i in 0..3 {
                f[i] = c[i];
                f[6 - i] = c[i];
                f[3] -= 2 * c[i];
            }
            f
        };
        let vf = fil(coeff[0]);
        let hf = fil(coeff[1]);
        let offset = 1 << (bd + FILTER_BITS - r0 - 1);
        let limit = (1 << (bd + 1 + FILTER_BITS - r0)) - 1;
        let mut inter = [[0i32; 4]; 10];
        for r in 0..h + 6 {
            for c in 0..w {
                let mut sum = 0;
                for t in 0..7 {
                    sum += hf[t]
                        * s.get(
                            x as isize + c as isize + t as isize - 3,
                            y as isize + r as isize - 3,
                        );
                }
                inter[r][c] = clip3(-offset, limit - offset, round2(sum, r0 as u32));
            }
        }
        let maxv = (1 << bd) - 1;
        for r in 0..h {
            for c in 0..w {
                let mut sum = 0;
                for t in 0..7 {
                    sum += vf[t] * inter[r + t][c];
                }
                out.set(x + c, y + r, clip3(0, maxv, round2(sum, r1 as u32)) as u16);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn self_guided(
        &self,
        s: &Src,
        out: &mut Plane,
        set: usize,
        xqd: [i32; 2],
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) {
        let flt0 = self.box_filter(s, x, y, w, h, set, 0);
        let flt1 = self.box_filter(s, x, y, w, h, set, 1);
        let w0 = xqd[0];
        let w1 = xqd[1];
        let w2 = (1 << SGRPROJ_PRJ_BITS) - w0 - w1;
        let r0 = SGR_PARAMS[set][0];
        let r1 = SGR_PARAMS[set][2];
        let maxv = (1i32 << self.bit_depth) - 1;
        for i in 0..h {
            for j in 0..w {
                let u = (s.cdef.at(x + j, y + i) as i32) << SGRPROJ_RST_BITS;
                let mut v = w1 * u;
                v += if r0 != 0 { w0 * flt0[i][j] } else { w0 * u };
                v += if r1 != 0 { w2 * flt1[i][j] } else { w2 * u };
                let o = round2(v, (SGRPROJ_RST_BITS + SGRPROJ_PRJ_BITS) as u32);
                out.set(x + j, y + i, clip3(0, maxv, o) as u16);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn box_filter(
        &self,
        s: &Src,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        set: usize,
        pass: usize,
    ) -> [[i32; 4]; 4] {
        let mut f = [[0i32; 4]; 4];
        let r = SGR_PARAMS[set][pass * 2] as isize;
        if r == 0 {
            return f;
        }
        let eps = SGR_PARAMS[set][pass * 2 + 1] as i64;
        let bd = self.bit_depth;
        let n = ((2 * r + 1) * (2 * r + 1)) as i64;
        let n2e = n * n * eps;
        let sc = ((1i64 << SGRPROJ_MTABLE_BITS) + n2e / 2) / n2e;
        let one_over_n = ((1i64 << SGRPROJ_RECIP_BITS) + n / 2) / n;
        let mut aa = [[0i64; 6]; 6];
        let mut bb = [[0i64; 6]; 6];
        for i in -1..h as isize + 1 {
            for j in -1..w as isize + 1 {
                let mut a = 0i64;
                let mut b = 0i64;
                for dy in -r..=r {
                    for dx in -r..=r {
                        let c = s.get(x as isize + j + dx, y as isize + i + dy) as i64;
                        a += c * c;
                        b += c;
                    }
                }
                let a = r2(a, 2 * (bd - 8));
                let d = r2(b, bd - 8);
                let p = (a * n - d * d).max(0);
                let z = r2(p * sc, SGRPROJ_MTABLE_BITS as u32);
                let a2 = if z >= 255 {
                    256
                } else if z == 0 {
                    1
                } else {
                    ((z << SGRPROJ_SGR_BITS) + z / 2) / (z + 1)
                };
                let b2 = ((1 << SGRPROJ_SGR_BITS) - a2) * b * one_over_n;
                aa[(i + 1) as usize][(j + 1) as usize] = a2;
                bb[(i + 1) as usize][(j + 1) as usize] = r2(b2, SGRPROJ_RECIP_BITS as u32);
            }
        }
        for i in 0..h {
            let shift = if pass == 0 && i & 1 != 0 { 4 } else { 5 };
            for j in 0..w {
                let mut a = 0i64;
                let mut b = 0i64;
                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        let weight = if pass == 0 {
                            if (i as isize + dy) & 1 != 0 {
                                if dx == 0 { 6 } else { 5 }
                            } else {
                                0
                            }
                        } else if dx == 0 || dy == 0 {
                            4
                        } else {
                            3
                        };
                        let yi = (i as isize + dy + 1) as usize;
                        let xj = (j as isize + dx + 1) as usize;
                        a += weight * aa[yi][xj];
                        b += weight * bb[yi][xj];
                    }
                }
                let v = a * s.cdef.at(x + j, y + i) as i64 + b;
                f[i][j] = r2(v, (SGRPROJ_SGR_BITS + shift - SGRPROJ_RST_BITS) as u32) as i32;
            }
        }
        f
    }
}

fn r2(x: i64, n: u32) -> i64 {
    if n == 0 { x } else { (x + (1 << (n - 1))) >> n }
}

struct Src<'a> {
    cur: &'a Plane,
    cdef: &'a Plane,
    end_x: isize,
    end_y: isize,
    stripe_start: isize,
    stripe_end: isize,
}

impl Src<'_> {
    fn get(&self, x: isize, y: isize) -> i32 {
        let x = x.min(self.end_x).max(0) as usize;
        let y = y.min(self.end_y).max(0);
        if y < self.stripe_start {
            let y = (self.stripe_start - 2).max(y) as usize;
            self.cur.at(x, y) as i32
        } else if y > self.stripe_end {
            let y = (self.stripe_end + 2).min(y) as usize;
            self.cur.at(x, y) as i32
        } else {
            self.cdef.at(x, y as usize) as i32
        }
    }
}
