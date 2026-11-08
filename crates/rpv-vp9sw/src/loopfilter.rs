//! VP9 loop filter (specification section 8.8).
use crate::block::Cfg;
use crate::frame::Frame;

#[inline]
fn clip3(lo: i32, hi: i32, v: i32) -> i32 {
    v.clamp(lo, hi)
}

#[inline]
fn round2(x: i32, n: u32) -> i32 {
    (x + (1 << (n - 1))) >> n
}

#[inline]
fn filter4(v: i32) -> i32 {
    v.clamp(-128, 127)
}

#[inline]
fn get(plane: &[u8], stride: usize, w: usize, h: usize, x: i32, y: i32) -> i32 {
    i32::from(plane[clip3(0, h as i32 - 1, y) as usize * stride + clip3(0, w as i32 - 1, x) as usize])
}

#[inline]
fn set(plane: &mut [u8], stride: usize, w: usize, h: usize, x: i32, y: i32, v: i32) {
    let idx = clip3(0, h as i32 - 1, y) as usize * stride + clip3(0, w as i32 - 1, x) as usize;
    plane[idx] = v.clamp(0, 255) as u8;
}

#[allow(clippy::too_many_arguments)]
fn filter_edge(
    plane: &mut [u8],
    stride: usize,
    w: usize,
    h: usize,
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    limit: i32,
    blimit: i32,
    thresh: i32,
    size: u8,
) {
    let p = |d: i32| get(plane, stride, w, h, x - dx * d, y - dy * d);
    let q = |d: i32| get(plane, stride, w, h, x + dx * d, y + dy * d);
    let (p0, p1, p2, p3) = (p(1), p(2), p(3), p(4));
    let (q0, q1, q2, q3) = (q(0), q(1), q(2), q(3));
    let hev = (p1 - p0).abs() > thresh || (q1 - q0).abs() > thresh;
    let mut mask = 0;
    mask |= i32::from((p3 - p2).abs() > limit);
    mask |= i32::from((p2 - p1).abs() > limit);
    mask |= i32::from((p1 - p0).abs() > limit);
    mask |= i32::from((q1 - q0).abs() > limit);
    mask |= i32::from((q2 - q1).abs() > limit);
    mask |= i32::from((q3 - q2).abs() > limit);
    mask |= i32::from((p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 > blimit);
    if mask != 0 {
        return;
    }
    let mut flat = true;
    if size >= 1 {
        flat = (p1 - p0).abs() <= 1
            && (q1 - q0).abs() <= 1
            && (p2 - p0).abs() <= 1
            && (q2 - q0).abs() <= 1
            && (p3 - p0).abs() <= 1
            && (q3 - q0).abs() <= 1;
    }
    let mut flat2 = true;
    if size >= 2 {
        let (p4, p5, p6, p7) = (p(5), p(6), p(7), p(8));
        let (q4, q5, q6, q7) = (q(4), q(5), q(6), q(7));
        flat2 = (p7 - p0).abs() <= 1
            && (q7 - q0).abs() <= 1
            && (p6 - p0).abs() <= 1
            && (q6 - q0).abs() <= 1
            && (p5 - p0).abs() <= 1
            && (q5 - q0).abs() <= 1
            && (p4 - p0).abs() <= 1
            && (q4 - q0).abs() <= 1;
    }
    if size == 0 || !flat {
        let ps1 = p1 - 128;
        let ps0 = p0 - 128;
        let qs0 = q0 - 128;
        let qs1 = q1 - 128;
        let mut f = if hev { filter4(ps1 - qs1) } else { 0 };
        f = filter4(f + 3 * (qs0 - ps0));
        let f1 = filter4(f + 4) >> 3;
        let f2 = filter4(f + 3) >> 3;
        set(plane, stride, w, h, x, y, filter4(qs0 - f1) + 128);
        set(plane, stride, w, h, x - dx, y - dy, filter4(ps0 + f2) + 128);
        if !hev {
            let f = round2(f1, 1);
            set(plane, stride, w, h, x + dx, y + dy, filter4(qs1 - f) + 128);
            set(plane, stride, w, h, x - dx * 2, y - dy * 2, filter4(ps1 + f) + 128);
        }
    } else {
        let log2 = if size == 1 || !flat2 { 3 } else { 4 };
        let n = (1i32 << (log2 - 1)) - 1;
        let mut f = [0i32; 16];
        for i in -n..n {
            let mut t = get(plane, stride, w, h, x + dx * i, y + dy * i);
            for j in -n..=n {
                let pp = clip3(-(n + 1), n, i + j);
                t += get(plane, stride, w, h, x + dx * pp, y + dy * pp);
            }
            f[(i + n) as usize] = round2(t, log2 as u32);
        }
        for i in -n..n {
            set(
                plane,
                stride,
                w,
                h,
                x + dx * i,
                y + dy * i,
                f[(i + n) as usize],
            );
        }
    }
}

pub(crate) fn apply(frame: &mut Frame, cfg: &Cfg) {
    if cfg.lf_level == 0 {
        return;
    }
    for row in (0..frame.mi_rows).step_by(8) {
        for col in (0..frame.mi_cols).step_by(8) {
            for plane in 0..3usize {
                let (sub_x, sub_y) = if plane == 0 { (0, 0) } else { (1, 1) };
                for pass in 0..2 {
                    let (dx, dy, sub, edge_len) = if pass == 0 {
                        (1, 0, sub_x, 64usize >> sub_y)
                    } else {
                        (0, 1, sub_y, 64usize >> sub_x)
                    };
                    let edge_count = 16usize >> sub;
                    for edge in 0..edge_count {
                        for i in 0..edge_len {
                            let (x, y) = if pass == 0 {
                                (
                                    col * 8 + edge * (4 << sub_x),
                                    row * 8 + (i << sub_y),
                                )
                            } else {
                                (
                                    col * 8 + (i << sub_x),
                                    row * 8 + edge * (4 << sub_y),
                                )
                            };
                            if x >= frame.mi_cols * 8 || y >= frame.mi_rows * 8 {
                                continue;
                            }
                            let loop_col = ((x >> 3) >> sub_x) << sub_x;
                            let loop_row = ((y >> 3) >> sub_y) << sub_y;
                            if loop_col >= frame.mi_cols || loop_row >= frame.mi_rows {
                                continue;
                            }
                            let mi = frame.mi[loop_row * frame.mi_cols + loop_col];
                            let size = mi.size;
                            let tx = if plane > 0 {
                                let t = mi.tx;
                                t - u8::from(
                                    (crate::block::bwh4(size)[0] * 2 == (1usize << t))
                                        || (crate::block::bwh4(size)[1] * 2 == (1usize << t)),
                                )
                            } else {
                                mi.tx
                            };
                            let sb_size = if sub == 0 { size } else { size.min(6) };
                            let skip = mi.skip != 0;
                            let intra = mi.refs[0] <= 0;
                            let block_edge = if pass == 0 {
                                (x as usize).is_multiple_of(8 * crate::block::bwh4(sb_size)[0])
                            } else {
                                (y as usize).is_multiple_of(8 * crate::block::bwh4(sb_size)[1])
                            };
                            let tx_edge = if pass == 1
                                && sub_x == 1
                                && frame.mi_cols % 2 == 1
                                && edge % 2 == 1
                                && x + 8 >= frame.mi_cols * 8
                            {
                                false
                            } else {
                                edge % (1usize << tx) == 0
                            };
                            let on_screen = !(x >= frame.mi_cols * 8
                                || y >= frame.mi_rows * 8
                                || (pass == 0 && x == 0)
                                || (pass == 1 && y == 0));
                            let apply = on_screen
                                && (block_edge || (tx_edge && (intra || !skip)));
                            if !apply {
                                continue;
                            }
                            let is32_edge = edge.is_multiple_of(8);
                            let base = if tx == 0 && is32_edge {
                                1
                            } else {
                                tx.min(2)
                            };
                            let mut filter_size = base;
                            if base == 2
                                && ((pass == 0
                                    && sub_x == 1
                                    && (x >> 3) == frame.mi_cols - 1)
                                    || (pass == 1
                                        && sub_y == 1
                                        && (y >> 3) == frame.mi_rows - 1))
                            {
                                filter_size = 1;
                            }
                            let seg = mi.seg as usize;
                            let ref_idx = if intra { 0 } else { mi.refs[0] as usize };
                            let mode_type = usize::from(!intra && mi.mode != 12);
                            let lvl = cfg.lflvl[seg][ref_idx.min(3)][mode_type] as i32;
                            if lvl <= 0 {
                                continue;
                            }
                            let shift = if cfg.lf_sharp > 4 {
                                2
                            } else if cfg.lf_sharp > 0 {
                                1
                            } else {
                                0
                            };
                            let limit = if cfg.lf_sharp > 0 {
                                clip3(1, 9 - cfg.lf_sharp as i32, lvl >> shift)
                            } else {
                                (lvl >> shift).max(1)
                            };
                            let blimit = 2 * (lvl + 2) + limit;
                            let thresh = lvl >> 4;
                            let px = x >> sub_x;
                            let py = y >> sub_y;
                            let (pw, ph) = if plane == 0 {
                                (frame.mi_cols * 8, frame.mi_rows * 8)
                            } else {
                                (frame.cw, frame.ch)
                            };
                            let stride = frame.pstride(plane);
                            let plane_data = frame.plane_mut(plane);
                            filter_edge(
                                plane_data,
                                stride,
                                pw,
                                ph,
                                px as i32,
                                py as i32,
                                dx,
                                dy,
                                limit,
                                blimit,
                                thresh,
                                filter_size,
                            );
                        }
                    }
                }
            }
        }
    }
}
