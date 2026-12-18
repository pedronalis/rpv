//! Intra prediction, palette prediction and chroma from luma (sections
//! 7.11.2, 7.11.4 and 7.11.5).
use crate::decode::{Fd, bh4, bw4, clip3, is_directional, round2, round2signed};
use crate::tables::*;
use rpv_core::Result;

const OFF: usize = 16;

fn sm_weights(log2: u32) -> &'static [u8] {
    match log2 {
        2 => &SM_WEIGHTS_TX_4X4,
        3 => &SM_WEIGHTS_TX_8X8,
        4 => &SM_WEIGHTS_TX_16X16,
        5 => &SM_WEIGHTS_TX_32X32,
        _ => &SM_WEIGHTS_TX_64X64,
    }
}

fn edge_strength(w: usize, h: usize, filter_type: bool, delta: i32) -> usize {
    let d = delta.abs();
    let blk = w + h;
    let mut s = 0;
    if !filter_type {
        if blk <= 8 {
            if d >= 56 {
                s = 1;
            }
        } else if blk <= 12 {
            if d >= 40 {
                s = 1;
            }
        } else if blk <= 16 {
            if d >= 40 {
                s = 1;
            }
        } else if blk <= 24 {
            if d >= 8 {
                s = 1;
            }
            if d >= 16 {
                s = 2;
            }
            if d >= 32 {
                s = 3;
            }
        } else if blk <= 32 {
            s = 1;
            if d >= 4 {
                s = 2;
            }
            if d >= 32 {
                s = 3;
            }
        } else {
            s = 3;
        }
    } else if blk <= 8 {
        if d >= 40 {
            s = 1;
        }
        if d >= 64 {
            s = 2;
        }
    } else if blk <= 16 {
        if d >= 20 {
            s = 1;
        }
        if d >= 48 {
            s = 2;
        }
    } else if blk <= 24 {
        if d >= 4 {
            s = 3;
        }
    } else {
        s = 3;
    }
    s
}

fn use_upsample(w: usize, h: usize, filter_type: bool, delta: i32) -> bool {
    let d = delta.abs();
    let blk = w + h;
    if d <= 0 || d >= 40 {
        false
    } else if !filter_type {
        blk <= 16
    } else {
        blk <= 8
    }
}

/// Filters `buf[OFF - 1 .. OFF - 1 + sz]` in place (the intra edge filter).
fn edge_filter(buf: &mut [i32], sz: usize, strength: usize) {
    if strength == 0 {
        return;
    }
    debug_assert!(sz <= 136);
    let mut edge = [0i32; 136];
    edge[..sz].copy_from_slice(&buf[OFF - 1..OFF - 1 + sz]);
    for i in 1..sz {
        let mut s = 0;
        for j in 0..INTRA_EDGE_TAPS as usize {
            let k = clip3(0, sz as isize - 1, i as isize - 2 + j as isize) as usize;
            s += INTRA_EDGE_KERNEL[strength - 1][j] as i32 * edge[k];
        }
        buf[OFF + i - 1] = (s + 8) >> 4;
    }
}

fn edge_upsample(buf: &mut [i32], num_px: usize, bd: u32) {
    debug_assert!(num_px + 3 <= 136);
    let mut dup = [0i32; 136];
    dup[0] = buf[OFF - 1];
    for i in -1..num_px as isize {
        dup[(i + 2) as usize] = buf[(OFF as isize + i) as usize];
    }
    dup[num_px + 2] = buf[OFF + num_px - 1];
    buf[OFF - 2] = dup[0];
    let max = (1 << bd) - 1;
    for i in 0..num_px {
        let s = -dup[i] + 9 * dup[i + 1] + 9 * dup[i + 2] - dup[i + 3];
        let s = clip3(0, max, round2(s, 4));
        buf[OFF + 2 * i - 1] = s;
        buf[OFF + 2 * i] = dup[i + 2];
    }
}

impl Fd {
    fn is_smooth(&self, row: usize, col: usize, plane: usize) -> bool {
        let m = self.mi_at(row, col);
        let mode = if plane == 0 {
            m.y_mode
        } else {
            if m.ref_frame[0] > INTRA_FRAME as i8 {
                return false;
            }
            m.uv_mode
        } as i32;
        mode == SMOOTH_PRED || mode == SMOOTH_V_PRED || mode == SMOOTH_H_PRED
    }

    fn filter_type(&self, plane: usize) -> bool {
        let b = &self.b;
        let mut above = false;
        let mut left = false;
        if if plane == 0 {
            b.avail_u
        } else {
            b.avail_u_chroma
        } {
            let mut r = b.mi_row - 1;
            let mut c = b.mi_col;
            if plane > 0 {
                if self.sub_x != 0 && b.mi_col & 1 == 0 {
                    c += 1;
                }
                if self.sub_y != 0 && b.mi_row & 1 != 0 {
                    r -= 1;
                }
            }
            above = self.is_smooth(r, c, plane);
        }
        if if plane == 0 {
            b.avail_l
        } else {
            b.avail_l_chroma
        } {
            let mut r = b.mi_row;
            let mut c = b.mi_col - 1;
            if plane > 0 {
                if self.sub_x != 0 && b.mi_col & 1 != 0 {
                    c -= 1;
                }
                if self.sub_y != 0 && b.mi_row & 1 == 0 {
                    r += 1;
                }
            }
            left = self.is_smooth(r, c, plane);
        }
        above || left
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn predict_intra(
        &mut self,
        plane: usize,
        x: usize,
        y: usize,
        have_left: bool,
        have_above: bool,
        have_above_right: bool,
        have_below_left: bool,
        mode: u8,
        log2w: u32,
        log2h: u32,
    ) {
        let w = 1usize << log2w;
        let h = 1usize << log2h;
        let (sx, sy) = if plane > 0 {
            (self.sub_x, self.sub_y)
        } else {
            (0, 0)
        };
        let max_x = ((self.mi_cols * 4) >> sx) - 1;
        let max_y = ((self.mi_rows * 4) >> sy) - 1;
        let bd = self.bit_depth;
        let n = w + h;
        let mut above = vec![0i32; 2 * n + 2 * OFF + 8];
        let mut left = vec![0i32; 2 * n + 2 * OFF + 8];
        {
            let p = &self.cur[plane];
            for i in 0..n {
                above[OFF + i] = if !have_above && have_left {
                    p.at(x - 1, y) as i32
                } else if !have_above {
                    (1 << (bd - 1)) - 1
                } else {
                    let limit = max_x.min(x + if have_above_right { 2 * w } else { w } - 1);
                    p.at(limit.min(x + i), y - 1) as i32
                };
                left[OFF + i] = if !have_left && have_above {
                    p.at(x, y - 1) as i32
                } else if !have_left {
                    (1 << (bd - 1)) + 1
                } else {
                    let limit = max_y.min(y + if have_below_left { 2 * h } else { h } - 1);
                    p.at(x - 1, limit.min(y + i)) as i32
                };
            }
            let corner = if have_above && have_left {
                p.at(x - 1, y - 1) as i32
            } else if have_above {
                p.at(x, y - 1) as i32
            } else if have_left {
                p.at(x - 1, y) as i32
            } else {
                1 << (bd - 1)
            };
            above[OFF - 1] = corner;
            left[OFF - 1] = corner;
        }
        let mut pred = vec![0i32; w * h];
        let maxv = (1i32 << bd) - 1;
        if plane == 0 && self.b.use_filter_intra {
            let mode = self.b.filter_intra_mode as usize;
            for i2 in 0..h >> 1 {
                for j4 in 0..w >> 2 {
                    let mut p = [0i32; 7];
                    for (i, pv) in p.iter_mut().enumerate() {
                        *pv = if i < 5 {
                            if i2 == 0 {
                                above[OFF + (j4 << 2) + i - 1]
                            } else if j4 == 0 && i == 0 {
                                left[OFF + (i2 << 1) - 1]
                            } else {
                                pred[((i2 << 1) - 1) * w + (j4 << 2) + i - 1]
                            }
                        } else if j4 == 0 {
                            left[OFF + (i2 << 1) + i - 5]
                        } else {
                            pred[((i2 << 1) + i - 5) * w + (j4 << 2) - 1]
                        };
                    }
                    for i1 in 0..2 {
                        for j1 in 0..4 {
                            let mut pr = 0;
                            for (i, pv) in p.iter().enumerate() {
                                pr += INTRA_FILTER_TAPS[mode][(i1 << 2) + j1][i] as i32 * pv;
                            }
                            pred[((i2 << 1) + i1) * w + (j4 << 2) + j1] =
                                clip3(0, maxv, round2signed(pr, INTRA_FILTER_SCALE_BITS as u32));
                        }
                    }
                }
            }
        } else if is_directional(mode) {
            let delta = if plane == 0 {
                self.b.angle_delta_y
            } else {
                self.b.angle_delta_uv
            };
            let p_angle = MODE_TO_ANGLE[mode as usize] as i32 + delta * ANGLE_STEP;
            let mut up_above = 0;
            let mut up_left = 0;
            if self.enable_intra_edge_filter {
                if p_angle != 90 && p_angle != 180 {
                    if p_angle > 90 && p_angle < 180 && (w + h) >= 24 {
                        let s = left[OFF] * 5 + above[OFF - 1] * 6 + above[OFF] * 5;
                        let v = round2(s, 4);
                        left[OFF - 1] = v;
                        above[OFF - 1] = v;
                    }
                    let ft = self.filter_type(plane);
                    if have_above {
                        let strength = edge_strength(w, h, ft, p_angle - 90);
                        let num_px = w.min(max_x - x + 1) + if p_angle < 90 { h } else { 0 } + 1;
                        edge_filter(&mut above, num_px, strength);
                    }
                    if have_left {
                        let strength = edge_strength(w, h, ft, p_angle - 180);
                        let num_px = h.min(max_y - y + 1) + if p_angle > 180 { w } else { 0 } + 1;
                        edge_filter(&mut left, num_px, strength);
                    }
                }
                let ft = self.filter_type(plane);
                if use_upsample(w, h, ft, p_angle - 90) {
                    up_above = 1;
                    let num_px = w + if p_angle < 90 { h } else { 0 };
                    edge_upsample(&mut above, num_px, bd);
                }
                if use_upsample(w, h, ft, p_angle - 180) {
                    up_left = 1;
                    let num_px = h + if p_angle > 180 { w } else { 0 };
                    edge_upsample(&mut left, num_px, bd);
                }
            }
            let dx = if p_angle < 90 {
                DR_INTRA_DERIVATIVE[p_angle as usize] as i32
            } else if p_angle > 90 && p_angle < 180 {
                DR_INTRA_DERIVATIVE[(180 - p_angle) as usize] as i32
            } else {
                0
            };
            let dy = if p_angle > 90 && p_angle < 180 {
                DR_INTRA_DERIVATIVE[(p_angle - 90) as usize] as i32
            } else if p_angle > 180 {
                DR_INTRA_DERIVATIVE[(270 - p_angle) as usize] as i32
            } else {
                0
            };
            let at = |v: &Vec<i32>, i: i32| v[(OFF as i32 + i) as usize];
            for i in 0..h as i32 {
                for j in 0..w as i32 {
                    let v = if p_angle < 90 {
                        let idx = (i + 1) * dx;
                        let base = (idx >> (6 - up_above)) + (j << up_above);
                        let shift = ((idx << up_above) >> 1) & 0x1f;
                        let max_base = ((w + h - 1) << up_above) as i32;
                        if base < max_base {
                            round2(
                                at(&above, base) * (32 - shift) + at(&above, base + 1) * shift,
                                5,
                            )
                        } else {
                            at(&above, max_base)
                        }
                    } else if p_angle > 90 && p_angle < 180 {
                        let idx = (j << 6) - (i + 1) * dx;
                        let base = idx >> (6 - up_above);
                        if base >= -(1 << up_above) {
                            let shift = ((idx << up_above) >> 1) & 0x1f;
                            round2(
                                at(&above, base) * (32 - shift) + at(&above, base + 1) * shift,
                                5,
                            )
                        } else {
                            let idx = (i << 6) - (j + 1) * dy;
                            let base = idx >> (6 - up_left);
                            let shift = ((idx << up_left) >> 1) & 0x1f;
                            round2(
                                at(&left, base) * (32 - shift) + at(&left, base + 1) * shift,
                                5,
                            )
                        }
                    } else if p_angle > 180 {
                        let idx = (j + 1) * dy;
                        let base = (idx >> (6 - up_left)) + (i << up_left);
                        let shift = ((idx << up_left) >> 1) & 0x1f;
                        round2(
                            at(&left, base) * (32 - shift) + at(&left, base + 1) * shift,
                            5,
                        )
                    } else if p_angle == 90 {
                        at(&above, j)
                    } else {
                        at(&left, i)
                    };
                    pred[i as usize * w + j as usize] = v;
                }
            }
        } else if mode as i32 == SMOOTH_PRED {
            let wx = sm_weights(log2w);
            let wy = sm_weights(log2h);
            for i in 0..h {
                for j in 0..w {
                    let s = wy[i] as i32 * above[OFF + j]
                        + (256 - wy[i] as i32) * left[OFF + h - 1]
                        + wx[j] as i32 * left[OFF + i]
                        + (256 - wx[j] as i32) * above[OFF + w - 1];
                    pred[i * w + j] = round2(s, 9);
                }
            }
        } else if mode as i32 == SMOOTH_V_PRED {
            let wy = sm_weights(log2h);
            for i in 0..h {
                for j in 0..w {
                    let s =
                        wy[i] as i32 * above[OFF + j] + (256 - wy[i] as i32) * left[OFF + h - 1];
                    pred[i * w + j] = round2(s, 8);
                }
            }
        } else if mode as i32 == SMOOTH_H_PRED {
            let wx = sm_weights(log2w);
            for i in 0..h {
                for j in 0..w {
                    let s =
                        wx[j] as i32 * left[OFF + i] + (256 - wx[j] as i32) * above[OFF + w - 1];
                    pred[i * w + j] = round2(s, 8);
                }
            }
        } else if mode as i32 == DC_PRED {
            let v = if have_left && have_above {
                let mut sum = 0i32;
                for k in 0..h {
                    sum += left[OFF + k];
                }
                for k in 0..w {
                    sum += above[OFF + k];
                }
                sum += ((w + h) >> 1) as i32;
                sum / (w + h) as i32
            } else if have_left {
                let mut sum = 0i32;
                for k in 0..h {
                    sum += left[OFF + k];
                }
                clip3(0, maxv, (sum + (h >> 1) as i32) >> log2h)
            } else if have_above {
                let mut sum = 0i32;
                for k in 0..w {
                    sum += above[OFF + k];
                }
                clip3(0, maxv, (sum + (w >> 1) as i32) >> log2w)
            } else {
                1 << (bd - 1)
            };
            pred.fill(v);
        } else {
            let tl = above[OFF - 1];
            for i in 0..h {
                for j in 0..w {
                    let a = above[OFF + j];
                    let l = left[OFF + i];
                    let base = a + l - tl;
                    let pl = (base - l).abs();
                    let pt = (base - a).abs();
                    let ptl = (base - tl).abs();
                    pred[i * w + j] = if pl <= pt && pl <= ptl {
                        l
                    } else if pt <= ptl {
                        a
                    } else {
                        tl
                    };
                }
            }
        }
        let p = &mut self.cur[plane];
        for i in 0..h {
            let row = (y + i) * p.stride + x;
            for j in 0..w {
                p.data[row + j] = pred[i * w + j] as u16;
            }
        }
    }

    pub(crate) fn predict_palette(
        &mut self,
        plane: usize,
        sx: usize,
        sy: usize,
        x: usize,
        y: usize,
        tx: u8,
    ) {
        let w = TX_WIDTH[tx as usize] as usize;
        let h = TX_HEIGHT[tx as usize] as usize;
        let palette = match plane {
            0 => self.b.palette_colors_y,
            1 => self.b.palette_colors_u,
            _ => self.b.palette_colors_v,
        };
        let map = if plane == 0 {
            &self.color_map_y
        } else {
            &self.color_map_uv
        };
        let p = &mut self.cur[plane];
        for i in 0..h {
            for j in 0..w {
                let idx = map[(y * 4 + i) * 64 + x * 4 + j] as usize;
                p.data[(sy + i) * p.stride + sx + j] = palette[idx];
            }
        }
    }

    pub(crate) fn predict_cfl(&mut self, plane: usize, sx: usize, sy: usize, tx: u8) {
        let w = TX_WIDTH[tx as usize] as usize;
        let h = TX_HEIGHT[tx as usize] as usize;
        let subx = self.sub_x;
        let suby = self.sub_y;
        let alpha = if plane == 1 {
            self.b.cfl_alpha_u
        } else {
            self.b.cfl_alpha_v
        };
        let mut l_buf = [0i32; 4096];
        let l = &mut l_buf[..w * h];
        let mut avg = 0i32;
        {
            let luma = &self.cur[0];
            for i in 0..h {
                let ly = ((sy + i) << suby).min(self.max_luma_h - (1 << suby));
                for j in 0..w {
                    let lx = ((sx + j) << subx).min(self.max_luma_w - (1 << subx));
                    let mut t = 0;
                    for dy in 0..=suby {
                        for dx in 0..=subx {
                            t += luma.at(lx + dx, ly + dy) as i32;
                        }
                    }
                    let v = t << (3 - subx - suby);
                    l[i * w + j] = v;
                    avg += v;
                }
            }
        }
        avg = round2(
            avg,
            (TX_WIDTH_LOG2[tx as usize] + TX_HEIGHT_LOG2[tx as usize]) as u32,
        );
        let maxv = (1i32 << self.bit_depth) - 1;
        let p = &mut self.cur[plane];
        for i in 0..h {
            for j in 0..w {
                let idx = (sy + i) * p.stride + sx + j;
                let dc = p.data[idx] as i32;
                let scaled = round2signed(alpha * (l[i * w + j] - avg), 6);
                p.data[idx] = clip3(0, maxv, dc + scaled) as u16;
            }
        }
    }

    /// Above-right and below-left availability per plane for the
    /// inter-intra prediction of the current block (tile pass state).
    pub(crate) fn interintra_avail(&self) -> [(bool, bool); 3] {
        let mut out = [(false, false); 3];
        if !self.b.interintra {
            return out;
        }
        let mask = if self.sb128 { 31 } else { 15 };
        let sbr = self.b.mi_row & mask;
        let sbc = self.b.mi_col & mask;
        for plane in 0..1 + 2 * self.b.has_chroma as usize {
            let psz = self.plane_residual_size(self.b.mi_size, plane);
            let (sx, sy) = if plane > 0 {
                (self.sub_x, self.sub_y)
            } else {
                (0, 0)
            };
            let bd = &self.block_decoded[plane];
            out[plane] = (
                bd[(sbr >> sy) + 1 - 1][(sbc >> sx) + bw4(psz) + 1],
                bd[(sbr >> sy) + bh4(psz) + 1][(sbc >> sx) + 1 - 1],
            );
        }
        out
    }

    pub(crate) fn compute_prediction(
        &mut self,
        refs: &crate::inter::Refs,
        avail: &[(bool, bool); 3],
    ) -> Result<()> {
        if !self.b.is_inter {
            return Ok(());
        }
        for plane in 0..1 + 2 * self.b.has_chroma as usize {
            let psz = self.plane_residual_size(self.b.mi_size, plane);
            let n4w = bw4(psz);
            let n4h = bh4(psz);
            let log2w = 2 + MI_WIDTH_LOG2[psz as usize] as u32;
            let log2h = 2 + MI_HEIGHT_LOG2[psz as usize] as u32;
            let (sx, sy) = if plane > 0 {
                (self.sub_x, self.sub_y)
            } else {
                (0, 0)
            };
            let base_x = (self.b.mi_col >> sx) * 4;
            let base_y = (self.b.mi_row >> sy) * 4;
            let mut cand_row = (self.b.mi_row >> sy) << sy;
            let mut cand_col = (self.b.mi_col >> sx) << sx;
            if self.b.interintra {
                let mode = match self.b.interintra_mode as i32 {
                    II_DC_PRED => DC_PRED,
                    II_V_PRED => V_PRED,
                    II_H_PRED => H_PRED,
                    _ => SMOOTH_PRED,
                } as u8;
                let (ar, bl) = avail[plane];
                let hl = if plane == 0 {
                    self.b.avail_l
                } else {
                    self.b.avail_l_chroma
                };
                let ha = if plane == 0 {
                    self.b.avail_u
                } else {
                    self.b.avail_u_chroma
                };
                self.predict_intra(plane, base_x, base_y, hl, ha, ar, bl, mode, log2w, log2h);
            }
            let mut pred_w = crate::decode::block_width(self.b.mi_size) >> sx;
            let mut pred_h = crate::decode::block_height(self.b.mi_size) >> sy;
            let mut some_intra = false;
            for r in 0..(n4h << sy) {
                for c in 0..(n4w << sx) {
                    if self.mi_at(cand_row + r, cand_col + c).ref_frame[0] == INTRA_FRAME as i8 {
                        some_intra = true;
                    }
                }
            }
            if some_intra {
                pred_w = n4w * 4;
                pred_h = n4h * 4;
                cand_row = self.b.mi_row;
                cand_col = self.b.mi_col;
            }
            let mut r = 0;
            let mut y = 0;
            while y < n4h * 4 {
                let mut c = 0;
                let mut x = 0;
                while x < n4w * 4 {
                    self.predict_inter(
                        refs,
                        plane,
                        base_x + x,
                        base_y + y,
                        pred_w,
                        pred_h,
                        cand_row + r,
                        cand_col + c,
                    )?;
                    x += pred_w;
                    c += 1;
                }
                y += pred_h;
                r += 1;
            }
        }
        Ok(())
    }
}
