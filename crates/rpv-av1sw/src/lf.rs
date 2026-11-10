//! Deblocking loop filter (section 7.14).
use crate::decode::{Fd, block_height, block_width, clip3, round2};
use crate::tables::*;

impl Fd {
    /// The deblocking filter of one 64-row unit (mode info rows
    /// `16 * u .. 16 * u + 16`), both passes on every plane.
    ///
    /// The specification filters all vertical edges of a plane and then all
    /// horizontal edges in raster order. Transform blocks never cross a
    /// 64-row boundary, so a horizontal edge of unit `u` only reaches rows of
    /// units `u - 1` and `u`, and a vertical edge only its own rows; running
    /// the units in order is therefore the same computation.
    pub(crate) fn loop_filter_unit(&mut self, u: usize) {
        let lvl = self.h.filter.loop_filter_level;
        if lvl[0] == 0 && lvl[1] == 0 {
            return;
        }
        let r0 = 16 * u;
        let r1 = (r0 + 16).min(self.mi_rows);
        for plane in 0..self.num_planes {
            if plane != 0 && lvl[1 + plane] == 0 {
                continue;
            }
            for pass in 0..2 {
                let row_step = if plane == 0 { 1 } else { 1 << self.sub_y };
                let col_step = if plane == 0 { 1 } else { 1 << self.sub_x };
                for row in (r0..r1).step_by(row_step) {
                    for col in (0..self.mi_cols).step_by(col_step) {
                        self.edge(plane, pass, row, col);
                    }
                }
            }
        }
    }

    fn edge(&mut self, plane: usize, pass: usize, row: usize, col: usize) {
        let (sx, sy) = if plane == 0 {
            (0, 0)
        } else {
            (self.sub_x, self.sub_y)
        };
        let (dx, dy) = if pass == 0 { (1, 0) } else { (0, 1) };
        let x = col * 4;
        let y = row * 4;
        let row = row | sy;
        let col = col | sx;
        if x >= self.frame_width
            || y >= self.frame_height
            || (pass == 0 && x == 0)
            || (pass == 1 && y == 0)
        {
            return;
        }
        let xp = x >> sx;
        let yp = y >> sy;
        let prev_row = row - (dy << sy);
        let prev_col = col - (dx << sx);
        let m = *self.mi_at(row, col);
        let lts = &self.lf_tx_sizes[plane];
        let tx = lts[(row >> sy) * self.mi_stride + (col >> sx)] as usize;
        let prev_tx = lts[(prev_row >> sy) * self.mi_stride + (prev_col >> sx)] as usize;
        let plane_size = self.plane_residual_size(m.mi_size, plane);
        let is_intra = m.ref_frame[0] <= INTRA_FRAME as i8;
        let is_block_edge = if pass == 0 {
            xp.is_multiple_of(block_width(plane_size))
        } else {
            yp.is_multiple_of(block_height(plane_size))
        };
        let is_tx_edge = if pass == 0 {
            xp.is_multiple_of(TX_WIDTH[tx] as usize)
        } else {
            yp.is_multiple_of(TX_HEIGHT[tx] as usize)
        };
        if !(is_tx_edge && (is_block_edge || !m.skip || is_intra)) {
            return;
        }
        let base = if pass == 0 {
            TX_WIDTH[prev_tx].min(TX_WIDTH[tx])
        } else {
            TX_HEIGHT[prev_tx].min(TX_HEIGHT[tx])
        } as usize;
        let filter_size = if plane == 0 {
            base.min(16)
        } else {
            base.min(8)
        };
        let (mut lvl, mut limit, mut blimit, mut thresh) = self.strength(row, col, plane, pass);
        if lvl == 0 {
            (lvl, limit, blimit, thresh) = self.strength(prev_row, prev_col, plane, pass);
        }
        if lvl == 0 {
            return;
        }
        for i in 0..4 {
            self.sample_filter(
                xp + dy * i,
                yp + dx * i,
                plane,
                limit,
                blimit,
                thresh,
                dx,
                dy,
                filter_size,
            );
        }
    }

    fn strength(&self, row: usize, col: usize, plane: usize, pass: usize) -> (i32, i32, i32, i32) {
        let m = self.mi_at(row, col);
        let segment = m.segment_id as usize;
        let rf = m.ref_frame[0];
        let mode = m.y_mode as i32;
        let mode_type = (mode >= NEARESTMV && mode != GLOBALMV && mode != GLOBAL_GLOBALMV) as usize;
        let i = if plane == 0 { pass } else { plane + 1 };
        let delta_lf = if self.delta_lf_multi {
            m.delta_lf[i]
        } else {
            m.delta_lf[0]
        } as i32;
        let f = &self.h.filter;
        let mut lvl = clip3(0, MAX_LOOP_FILTER, delta_lf + f.loop_filter_level[i] as i32);
        let feature = SEG_LVL_ALT_LF_Y_V + i as i32;
        if self.seg_feature_active_idx(segment, feature) {
            lvl = clip3(
                0,
                MAX_LOOP_FILTER,
                lvl + self.feature_data[segment][feature as usize],
            );
        }
        if f.flags.loop_filter_delta_enabled() != 0 {
            let n = lvl >> 5;
            if rf == INTRA_FRAME as i8 {
                lvl += (f.loop_filter_ref_deltas[INTRA_FRAME as usize] as i32) << n;
            } else {
                lvl += ((f.loop_filter_ref_deltas[rf as usize] as i32) << n)
                    + ((f.loop_filter_mode_deltas[mode_type] as i32) << n);
            }
            lvl = clip3(0, MAX_LOOP_FILTER, lvl);
        }
        let sharp = f.loop_filter_sharpness as i32;
        let shift = if sharp > 4 {
            2
        } else if sharp > 0 {
            1
        } else {
            0
        };
        let limit = if sharp > 0 {
            clip3(1, 9 - sharp, lvl >> shift)
        } else {
            (lvl >> shift).max(1)
        };
        (lvl, limit, 2 * (lvl + 2) + limit, lvl >> 4)
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_filter(
        &mut self,
        x: usize,
        y: usize,
        plane: usize,
        limit: i32,
        blimit: i32,
        thresh: i32,
        dx: usize,
        dy: usize,
        filter_size: usize,
    ) {
        let bd = self.bit_depth;
        let p = &mut self.cur[plane];
        let step = (dy * p.stride + dx) as isize;
        let c = (y * p.stride + x) as isize;
        let s = |d: &[u16], k: isize| d[(c + k * step) as usize] as i32;
        let d = &p.data;
        let (q0, q1, q2, q3) = (s(d, 0), s(d, 1), s(d, 2), s(d, 3));
        let (p0, p1, p2, p3) = (s(d, -1), s(d, -2), s(d, -3), s(d, -4));
        let sh = bd - 8;
        let thresh_bd = thresh << sh;
        let hev = (p1 - p0).abs() > thresh_bd || (q1 - q0).abs() > thresh_bd;
        let filter_len = if filter_size == 4 {
            4
        } else if plane != 0 {
            6
        } else if filter_size == 8 {
            8
        } else {
            16
        };
        let limit_bd = limit << sh;
        let blimit_bd = blimit << sh;
        let mut mask = (p1 - p0).abs() > limit_bd
            || (q1 - q0).abs() > limit_bd
            || (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 > blimit_bd;
        if filter_len >= 6 {
            mask |= (p2 - p1).abs() > limit_bd || (q2 - q1).abs() > limit_bd;
        }
        if filter_len >= 8 {
            mask |= (p3 - p2).abs() > limit_bd || (q3 - q2).abs() > limit_bd;
        }
        if mask {
            return;
        }
        let tbd = 1 << sh;
        let mut flat = false;
        if filter_size >= 8 {
            let mut m = (p1 - p0).abs() > tbd
                || (q1 - q0).abs() > tbd
                || (p2 - p0).abs() > tbd
                || (q2 - q0).abs() > tbd;
            if filter_len >= 8 {
                m |= (p3 - p0).abs() > tbd || (q3 - q0).abs() > tbd;
            }
            flat = !m;
        }
        let mut flat2 = false;
        if filter_size >= 16 {
            let (q4, q5, q6) = (s(d, 4), s(d, 5), s(d, 6));
            let (p4, p5, p6) = (s(d, -5), s(d, -6), s(d, -7));
            flat2 = !((p6 - p0).abs() > tbd
                || (q6 - q0).abs() > tbd
                || (p5 - p0).abs() > tbd
                || (q5 - q0).abs() > tbd
                || (p4 - p0).abs() > tbd
                || (q4 - q0).abs() > tbd);
        }
        if filter_size == 4 || !flat {
            let lo = -(1 << (bd - 1));
            let hi = (1 << (bd - 1)) - 1;
            let cl = |v: i32| clip3(lo, hi, v);
            let off = 0x80 << sh;
            let (ps1, ps0, qs0, qs1) = (p1 - off, p0 - off, q0 - off, q1 - off);
            let mut f = if hev { cl(ps1 - qs1) } else { 0 };
            f = cl(f + 3 * (qs0 - ps0));
            let f1 = cl(f + 4) >> 3;
            let f2 = cl(f + 3) >> 3;
            let d = &mut p.data;
            d[c as usize] = (cl(qs0 - f1) + off) as u16;
            d[(c - step) as usize] = (cl(ps0 + f2) + off) as u16;
            if !hev {
                let f = round2(f1, 1);
                d[(c + step) as usize] = (cl(qs1 - f) + off) as u16;
                d[(c - 2 * step) as usize] = (cl(ps1 + f) + off) as u16;
            }
        } else {
            let log2 = if filter_size == 8 || !flat2 { 3 } else { 4 };
            let n: isize = if log2 == 4 {
                6
            } else if plane == 0 {
                3
            } else {
                2
            };
            let n2: isize = if log2 == 3 && plane == 0 { 0 } else { 1 };
            let mut out = [0i32; 12];
            for i in -n..n {
                let mut t = 0;
                for j in -n..=n {
                    let pp = clip3(-(n + 1), n, i + j);
                    let tap = if j.abs() <= n2 { 2 } else { 1 };
                    t += s(d, pp) * tap;
                }
                out[(i + n) as usize] = round2(t, log2);
            }
            for i in -n..n {
                p.data[(c + i * step) as usize] = out[(i + n) as usize] as u16;
            }
        }
    }
}
