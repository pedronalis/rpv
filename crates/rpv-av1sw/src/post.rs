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

    /// Whether CDEF changes any sample (otherwise CdefFrame is CurrFrame).
    pub(crate) fn cdef_active(&self) -> bool {
        let c = &self.h.cdef;
        !(0..8).all(|i| {
            c.cdef_y_pri_strength[i] == 0
                && c.cdef_y_sec_strength[i] == 0
                && c.cdef_uv_pri_strength[i] == 0
                && c.cdef_uv_sec_strength[i] == 0
        })
    }

    /// CdefFrame for the 64-row unit `u` (mode info rows `16 * u ..`):
    /// copies the unit's rows of CurrFrame into `out` and filters its 8x8
    /// blocks. Reads CurrFrame up to two rows around the unit.
    pub(crate) fn cdef_unit(&self, u: usize, out: &mut [Plane; 3]) {
        let r0 = 16 * u;
        let r1 = (r0 + 16).min(self.mi_rows);
        for plane in 0..self.num_planes {
            let (_, sy) = self.subs(plane);
            let src = &self.cur[plane];
            let (a, b) = ((r0 * 4) >> sy, (r1 * 4) >> sy);
            out[plane].data[a * src.stride..b * src.stride]
                .copy_from_slice(&src.data[a * src.stride..b * src.stride]);
        }
        let c = &self.h.cdef;
        let s = self.mi_stride;
        for r in (r0..r1).step_by(2) {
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
                self.cdef_filter(out, 0, r, col, pri, sec, damping, dir);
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
                self.cdef_filter(out, 1, r, col, pri, sec, damping, dir);
                self.cdef_filter(out, 2, r, col, pri, sec, damping, dir);
            }
        }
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
        // Every tap lies within two samples of the block; when all of them
        // are inside the frame the availability test always passes.
        let inside = |v: isize, n: usize, sub: usize, lim: isize| {
            v >= 2 && (((v + n as isize + 1) << sub) >> 2) < lim
        };
        if inside(x0, w, sx, cols) && inside(y0, h, sy, rows) {
            let (x0, y0) = (x0 as usize, y0 as usize);
            let dst = &mut out[plane];
            match (w, h) {
                (8, 8) => cdef_inner::<8>(src, dst, x0, y0, 8, pri, sec, damping, dir, pt),
                (4, 4) => cdef_inner::<4>(src, dst, x0, y0, 4, pri, sec, damping, dir, pt),
                (4, 8) => cdef_inner::<4>(src, dst, x0, y0, 8, pri, sec, damping, dir, pt),
                _ => cdef_inner::<8>(src, dst, x0, y0, h, pri, sec, damping, dir, pt),
            }
            return;
        }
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

    /// Whether loop restoration is enabled for any plane.
    pub(crate) fn lr_active(&self) -> bool {
        let types = self.h.restoration.FrameRestorationType;
        types.iter().take(self.num_planes).any(|&t| t != 0)
    }

    /// The loop restoration process (7.17) for stripe `stripe` (64 rows
    /// offset upwards by 8 luma rows) of every plane that uses it: copies
    /// the stripe's rows of `up_cdef` into `lr` and filters them.
    ///
    /// The specification walks 4x4 blocks; every block of one stripe and
    /// one restoration unit column shares the unit parameters and the
    /// stripe's sample fetch rule, so each such rectangle is filtered at
    /// once with identical arithmetic.
    pub(crate) fn lr_stripe(
        &self,
        stripe: usize,
        up_cur: &[Plane; 3],
        up_cdef: &[Plane; 3],
        lr: &mut [Plane; 3],
        scratch: &mut LrScratch,
    ) {
        let types = self.h.restoration.FrameRestorationType;
        for plane in 0..self.num_planes {
            if types[plane] == 0 {
                continue;
            }
            let (sx, sy) = self.subs(plane);
            let unit_size = self.h.restoration.LoopRestorationSize[plane] as usize;
            let lp = &self.lr[plane];
            let end_x = round2(self.upscaled_width as i32, sx as u32) as usize - 1;
            let end_y = round2(self.frame_height as i32, sy as u32) as usize - 1;
            let stripe_h = 64isize >> sy;
            let off = 8isize >> sy;
            let stripe_start = stripe as isize * stripe_h - off;
            if stripe_start > end_y as isize {
                continue;
            }
            let stripe_end = stripe_start + stripe_h - 1;
            let y_lo = stripe_start.max(0) as usize;
            let y_hi = (stripe_end as usize).min(end_y);
            let st = up_cdef[plane].stride;
            lr[plane].data[y_lo * st..(y_hi + 1) * st]
                .copy_from_slice(&up_cdef[plane].data[y_lo * st..(y_hi + 1) * st]);
            let unit_row = (lp.unit_rows - 1).min((y_lo + off as usize) / unit_size);
            let ctx = Src {
                cur: &up_cur[plane],
                cdef: &up_cdef[plane],
                end_x: end_x as isize,
                end_y: end_y as isize,
                stripe_start,
                stripe_end,
            };
            for uc in 0..lp.unit_cols {
                let x_lo = uc * unit_size;
                if x_lo > end_x {
                    break;
                }
                let x_hi = if uc + 1 == lp.unit_cols {
                    end_x
                } else {
                    ((uc + 1) * unit_size - 1).min(end_x)
                };
                let u = unit_row * lp.unit_cols + uc;
                let (w, h) = (x_hi - x_lo + 1, y_hi - y_lo + 1);
                match lp.kind[u] as i32 {
                    RESTORE_WIENER => self.wiener(
                        &ctx,
                        &mut lr[plane],
                        lp.wiener[u],
                        x_lo,
                        y_lo,
                        w,
                        h,
                        scratch,
                    ),
                    RESTORE_SGRPROJ => self.self_guided(
                        &ctx,
                        &mut lr[plane],
                        lp.sgr_set[u] as usize,
                        lp.sgr_xqd[u],
                        x_lo,
                        y_lo,
                        w,
                        h,
                        scratch,
                    ),
                    _ => {}
                }
            }
        }
    }

    /// Wiener filter (7.17.4) over a `w x h` rectangle at (x, y).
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
        sc: &mut LrScratch,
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
        let sw = s.fetch(x, y, w, h, 3, &mut sc.src);
        let rows = h + 6;
        sc.inter.resize(rows * w, 0);
        let rnd0 = 1 << (r0 - 1);
        let mut acc = vec![0i32; w];
        for r in 0..rows {
            let src = &sc.src[r * sw..(r + 1) * sw];
            acc.fill(0);
            for t in 0..7 {
                let ft = hf[t];
                for (a, &v) in acc.iter_mut().zip(&src[t..t + w]) {
                    *a += ft * v;
                }
            }
            for (o, &a) in sc.inter[r * w..(r + 1) * w].iter_mut().zip(acc.iter()) {
                *o = ((a + rnd0) >> r0).clamp(-offset, limit - offset);
            }
        }
        let maxv = (1 << bd) - 1;
        let rnd1 = 1 << (r1 - 1);
        for r in 0..h {
            acc.fill(0);
            for t in 0..7 {
                let ft = vf[t];
                for (a, &v) in acc.iter_mut().zip(&sc.inter[(r + t) * w..(r + t + 1) * w]) {
                    *a += ft * v;
                }
            }
            let dst = &mut out.data[(y + r) * out.stride + x..][..w];
            for (o, &a) in dst.iter_mut().zip(acc.iter()) {
                *o = ((a + rnd1) >> r1).clamp(0, maxv) as u16;
            }
        }
    }

    /// Self guided filter (7.17.3) over a `w x h` rectangle at (x, y).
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
        sc: &mut LrScratch,
    ) {
        let sw = s.fetch(x, y, w, h, 3, &mut sc.src);
        let mut flt = [std::mem::take(&mut sc.flt0), std::mem::take(&mut sc.flt1)];
        for (pass, f) in flt.iter_mut().enumerate() {
            self.box_filter(s, x, y, w, h, sw, set, pass, sc, f);
        }
        let w0 = xqd[0];
        let w1 = xqd[1];
        let w2 = (1 << SGRPROJ_PRJ_BITS) - w0 - w1;
        let r0 = SGR_PARAMS[set][0];
        let r1 = SGR_PARAMS[set][2];
        let maxv = (1i32 << self.bit_depth) - 1;
        for i in 0..h {
            let row = &s.cdef.data[(y + i) * s.cdef.stride + x..][..w];
            let dst = &mut out.data[(y + i) * out.stride + x..][..w];
            for j in 0..w {
                let u = (row[j] as i32) << SGRPROJ_RST_BITS;
                let mut v = w1 * u;
                v += if r0 != 0 {
                    w0 * flt[0][i * w + j]
                } else {
                    w0 * u
                };
                v += if r1 != 0 {
                    w2 * flt[1][i * w + j]
                } else {
                    w2 * u
                };
                let o = round2(v, (SGRPROJ_RST_BITS + SGRPROJ_PRJ_BITS) as u32);
                dst[j] = clip3(0, maxv, o) as u16;
            }
        }
        sc.flt0 = std::mem::take(&mut flt[0]);
        sc.flt1 = std::mem::take(&mut flt[1]);
    }

    /// Box filter (7.17.3) of one pass over the rectangle; `sc.src` holds
    /// the fetched samples with a margin of 3 and row stride `sw`.
    #[allow(clippy::too_many_arguments)]
    fn box_filter(
        &self,
        s: &Src,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        sw: usize,
        set: usize,
        pass: usize,
        sc: &mut LrScratch,
        f: &mut Vec<i32>,
    ) {
        let r = SGR_PARAMS[set][pass * 2] as usize;
        if r == 0 {
            return;
        }
        f.resize(w * h, 0);
        let eps = SGR_PARAMS[set][pass * 2 + 1] as i64;
        let bd = self.bit_depth;
        let n = ((2 * r + 1) * (2 * r + 1)) as i64;
        let n2e = n * n * eps;
        let scale = ((1i64 << SGRPROJ_MTABLE_BITS) + n2e / 2) / n2e;
        let one_over_n = ((1i64 << SGRPROJ_RECIP_BITS) + n / 2) / n;
        // A and B at rows y - 1 ..= y + h and columns x - 1 ..= x + w.
        let (aw, ah) = (w + 2, h + 2);
        // Vertical box sums over 2r + 1 rows, for all source columns.
        sc.vs.clear();
        sc.vs.resize(ah * sw, 0);
        sc.vs2.clear();
        sc.vs2.resize(ah * sw, 0);
        for i in 0..ah {
            // Box centre row in the fetched block: (i - 1) + 3.
            let top = i + 2 - r;
            let (vs, vs2) = (
                &mut sc.vs[i * sw..(i + 1) * sw],
                &mut sc.vs2[i * sw..(i + 1) * sw],
            );
            for k in 0..2 * r + 1 {
                let row = &sc.src[(top + k) * sw..(top + k + 1) * sw];
                for ((a, b), &c) in vs.iter_mut().zip(vs2.iter_mut()).zip(row) {
                    *a += c;
                    *b += c * c;
                }
            }
        }
        sc.aa.resize(ah * aw, 0);
        sc.bb.resize(ah * aw, 0);
        let one = 1i64 << SGRPROJ_SGR_BITS;
        for i in 0..ah {
            let vs = &sc.vs[i * sw..(i + 1) * sw];
            let vs2 = &sc.vs2[i * sw..(i + 1) * sw];
            for j in 0..aw {
                // Box centre column in the fetched block: (j - 1) + 3.
                let left = j + 2 - r;
                let mut b = 0i64;
                let mut a = 0i64;
                for k in 0..2 * r + 1 {
                    b += vs[left + k] as i64;
                    a += vs2[left + k] as i64;
                }
                let a = r2(a, 2 * (bd - 8));
                let d = r2(b, bd - 8);
                let p = (a * n - d * d).max(0);
                let z = r2(p * scale, SGRPROJ_MTABLE_BITS as u32);
                let a2 = if z >= 255 {
                    256
                } else if z == 0 {
                    1
                } else {
                    ((z << SGRPROJ_SGR_BITS) + z / 2) / (z + 1)
                };
                let b2 = (one - a2) * b * one_over_n;
                sc.aa[i * aw + j] = a2;
                sc.bb[i * aw + j] = r2(b2, SGRPROJ_RECIP_BITS as u32);
            }
        }
        for i in 0..h {
            let odd = (y + i) & 1 != 0;
            let shift = if pass == 0 && odd { 4 } else { 5 };
            let row = &s.cdef.data[(y + i) * s.cdef.stride + x..][..w];
            for j in 0..w {
                let mut a = 0i64;
                let mut b = 0i64;
                for dy in 0..3 {
                    for dx in 0..3 {
                        let weight = if pass == 0 {
                            if (y + i + dy) & 1 == 0 {
                                // (i + dy - 1) odd relative to an even origin.
                                if dx == 1 { 6 } else { 5 }
                            } else {
                                0
                            }
                        } else if dx == 1 || dy == 1 {
                            4
                        } else {
                            3
                        };
                        a += weight * sc.aa[(i + dy) * aw + j + dx];
                        b += weight * sc.bb[(i + dy) * aw + j + dx];
                    }
                }
                let v = a * row[j] as i64 + b;
                f[i * w + j] = r2(v, (SGRPROJ_SGR_BITS + shift - SGRPROJ_RST_BITS) as u32) as i32;
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct LrScratch {
    src: Vec<i32>,
    inter: Vec<i32>,
    vs: Vec<i32>,
    vs2: Vec<i32>,
    aa: Vec<i64>,
    bb: Vec<i64>,
    flt0: Vec<i32>,
    flt1: Vec<i32>,
}

/// CDEF filter of one block whose taps are all available (7.15.2), `W`
/// samples wide and `h` rows high, in 16-bit lanes: every intermediate value
/// is bounded well inside i16 for bit depths up to 12.
#[allow(clippy::too_many_arguments)]
fn cdef_inner<const W: usize>(
    src: &Plane,
    out: &mut Plane,
    x0: usize,
    y0: usize,
    h: usize,
    pri: i32,
    sec: i32,
    damping: i32,
    dir: usize,
    pt: usize,
) {
    let shift = |t: i32| {
        if t == 0 {
            0
        } else {
            (damping - floor_log2(t as u32) as i32).max(0) as u32
        }
    };
    let (pri_sh, sec_sh) = (shift(pri), shift(sec));
    let (pri16, sec16) = (pri as i16, sec as i16);
    let stride = src.stride as isize;
    let off = |d: usize, k: usize| {
        CDEF_DIRECTIONS[d][k][0] as isize * stride + CDEF_DIRECTIONS[d][k][1] as isize
    };
    // Tap offsets with their weights: primary along `dir`, secondary along
    // `dir + 2` and `dir - 2`, each at distance k = 0, 1 on both sides.
    let mut taps = [(0isize, 0i16, false); 12];
    let mut n = 0;
    for k in 0..2 {
        for sign in [-1isize, 1] {
            taps[n] = (sign * off(dir, k), CDEF_PRI_TAPS[pt][k] as i16, true);
            taps[n + 1] = (
                sign * off((dir + 6) & 7, k),
                CDEF_SEC_TAPS[pt][k] as i16,
                false,
            );
            taps[n + 2] = (
                sign * off((dir + 2) & 7, k),
                CDEF_SEC_TAPS[pt][k] as i16,
                false,
            );
            n += 3;
        }
    }
    for i in 0..h {
        let base = ((y0 + i) * src.stride + x0) as isize;
        let xs: [i16; W] = load::<W>(&src.data, base as usize);
        let mut sum = [0i16; W];
        let mut max = xs;
        let mut min = xs;
        for &(o, tap, primary) in &taps {
            let p = load::<W>(&src.data, (base + o) as usize);
            if primary {
                cdef_tap(&mut sum, &mut max, &mut min, &xs, &p, tap, pri16, pri_sh);
            } else {
                cdef_tap(&mut sum, &mut max, &mut min, &xs, &p, tap, sec16, sec_sh);
            }
        }
        let dst: &mut [u16; W] = (&mut out.data[base as usize..base as usize + W])
            .try_into()
            .unwrap();
        for j in 0..W {
            let s = sum[j];
            let r = (8i16.wrapping_add(s).wrapping_sub((s < 0) as i16)) >> 4;
            let v = xs[j].wrapping_add(r);
            dst[j] = v.max(min[j]).min(max[j]) as u16;
        }
    }
}

#[inline(always)]
fn load<const W: usize>(data: &[u16], at: usize) -> [i16; W] {
    let s: &[u16; W] = data[at..at + W].try_into().unwrap();
    s.map(|v| v as i16)
}

/// One CDEF tap over a row of lanes: constrain (7.15.2) and accumulate.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn cdef_tap<const W: usize>(
    sum: &mut [i16; W],
    max: &mut [i16; W],
    min: &mut [i16; W],
    xs: &[i16; W],
    p: &[i16; W],
    tap: i16,
    threshold: i16,
    sh: u32,
) {
    // Wrapping forms and the masked shift only let the vectorizer see
    // through the arithmetic; no value here comes near the i16 limits.
    let sh = sh & 15;
    for j in 0..W {
        let diff = p[j].wrapping_sub(xs[j]);
        let a = diff.max(diff.wrapping_neg());
        let m = a.min(threshold.wrapping_sub(a >> sh).max(0));
        let c = if diff < 0 { m.wrapping_neg() } else { m };
        sum[j] = sum[j].wrapping_add(tap.wrapping_mul(c));
        max[j] = max[j].max(p[j]);
        min[j] = min[j].min(p[j]);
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
    /// Fetches the samples of rows y - m ..= y + h - 1 + m and columns
    /// x - m ..= x + w - 1 + m with the rules of `get`; returns the stride.
    #[allow(clippy::too_many_arguments)]
    fn fetch(&self, x: usize, y: usize, w: usize, h: usize, m: usize, out: &mut Vec<i32>) -> usize {
        let sw = w + 2 * m;
        out.resize((h + 2 * m) * sw, 0);
        let x0 = x as isize - m as isize;
        for r in 0..h + 2 * m {
            let yy = (y as isize + r as isize - m as isize)
                .min(self.end_y)
                .max(0);
            let (p, yy) = if yy < self.stripe_start {
                (self.cur, (self.stripe_start - 2).max(yy) as usize)
            } else if yy > self.stripe_end {
                (self.cur, (self.stripe_end + 2).min(yy) as usize)
            } else {
                (self.cdef, yy as usize)
            };
            let row = &p.data[yy * p.stride..];
            let dst = &mut out[r * sw..(r + 1) * sw];
            if x0 >= 0 && x0 + sw as isize - 1 <= self.end_x {
                for (d, &v) in dst.iter_mut().zip(&row[x0 as usize..x0 as usize + sw]) {
                    *d = v as i32;
                }
            } else {
                for (c, d) in dst.iter_mut().enumerate() {
                    *d = row[(x0 + c as isize).min(self.end_x).max(0) as usize] as i32;
                }
            }
        }
        sw
    }
}
