//! HEVC deblocking and sample adaptive offset reconstruction (8-bit 4:2:0).
#![allow(clippy::too_many_arguments)]

use crate::decode::{Cell, SaoComp};

const TC: [i32; 54] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3,
    3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 9, 10, 11, 13, 14, 16, 18, 20, 22, 24,
];

const BETA: [i32; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
    20, 22, 24, 26, 28, 30, 32, 34, 36, 38, 40, 42, 44, 46, 48, 50, 52, 54, 56, 58, 60, 62, 64,
];

const CHROMA_SCALE: [i32; 58] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 29, 30, 31, 32, 33, 33, 34, 34, 35, 35, 36, 36, 37, 37, 38, 39, 40, 41, 42, 43,
    44, 45, 46, 47, 48, 49, 50, 51,
];

pub struct DbInfo<'a> {
    pub ctu: usize,
    pub ctu_w: usize,
    pub pic_w: usize,
    pub pic_h: usize,
    pub cell_w: usize,
    pub tile_of: &'a [u8],
    pub ctb_disabled: &'a [bool],
    pub ctb_beta: &'a [i8],
    pub ctb_tc: &'a [i8],
    pub ctb_slice_start: &'a [u32],
    pub ctb_lf_slices: &'a [bool],
    pub lf_tiles: bool,
    pub pps_cb_offset: i32,
    pub pps_cr_offset: i32,
    pub pcm_disable: bool,
    pub chroma: u8,
    pub sao_scale_luma: u8,
    pub sao_scale_chroma: u8,
}

fn clip(v: i32, lo: i32, hi: i32) -> i32 {
    v.clamp(lo, hi)
}

impl DbInfo<'_> {
    fn ctb(&self, x: usize, y: usize) -> usize {
        (y / self.ctu) * self.ctu_w + (x / self.ctu)
    }

    fn same_region(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> bool {
        let a = self.ctb(x0, y0);
        let b = self.ctb(x1, y1);
        if a != b && self.tile_of[a] != self.tile_of[b] && !self.lf_tiles {
            return false;
        }
        if a != b && self.ctb_slice_start[a] != self.ctb_slice_start[b] && !self.ctb_lf_slices[b] {
            return false;
        }
        true
    }
}

/// Runs the HEVC deblocking filter: all vertical edges, then all horizontal.
pub fn deblock(frame: &mut crate::decode::Frame, cells: &[Cell], info: &DbInfo<'_>) {
    deblock_dir(frame, cells, info, true);
    deblock_dir(frame, cells, info, false);
}

fn deblock_dir(
    frame: &mut crate::decode::Frame,
    cells: &[Cell],
    info: &DbInfo<'_>,
    vertical: bool,
) {
    let w = frame.y.w;
    let h = frame.y.h;
    let step = 8;
    let limit_x = w;
    let limit_y = h;
    let x0 = if vertical { step } else { 0 };
    let y0 = if vertical { 0 } else { step };
    let mut y = y0;
    while y < limit_y {
        let mut x = x0;
        while x < limit_x {
            if vertical {
                filter_edge_vertical(frame, cells, info, x, y);
            } else {
                filter_edge_horizontal(frame, cells, info, x, y);
            }
            x += step;
        }
        y += step;
    }
}

fn cell_at<'a>(cells: &'a [Cell], info: &DbInfo<'_>, x: usize, y: usize) -> &'a Cell {
    &cells[(y / 4) * info.cell_w + x / 4]
}

fn mv_diff(a: (i16, i16), b: (i16, i16)) -> bool {
    let dx = i32::from(a.0) - i32::from(b.0);
    let dy = i32::from(a.1) - i32::from(b.1);
    dx.abs() >= 4 || dy.abs() >= 4
}

fn bs_edge(p: &Cell, q: &Cell, chroma: bool) -> u32 {
    if p.tu == q.tu && p.pu == q.pu {
        return 0;
    }
    if p.intra || q.intra {
        return 2;
    }
    // Coefficients raise the boundary strength only at transform-block
    // boundaries; an internal prediction-unit edge inside one TU falls back to
    // the motion comparison below (H.265 8.7.2.4, m_aapucBS in the HM).
    if p.tu != q.tu && ((chroma && (p.cbf_c || q.cbf_c)) || (!chroma && (p.cbf_l || q.cbf_l))) {
        return 1;
    }
    // The HM compares reference picture POCs, not reference indices, and picks
    // the B branch when either side belongs to a B slice, even for a
    // uni-predicted unit. An unused list has no reference and a zero MV.
    let missing = i32::MIN;
    let mv_p = [
        if p.ref_poc[0] == missing {
            (0, 0)
        } else {
            p.mv.mv[0]
        },
        if p.ref_poc[1] == missing {
            (0, 0)
        } else {
            p.mv.mv[1]
        },
    ];
    let mv_q = [
        if q.ref_poc[0] == missing {
            (0, 0)
        } else {
            q.mv.mv[0]
        },
        if q.ref_poc[1] == missing {
            (0, 0)
        } else {
            q.mv.mv[1]
        },
    ];
    if p.b_slice || q.b_slice {
        let same = (p.ref_poc[0] == q.ref_poc[0] && p.ref_poc[1] == q.ref_poc[1])
            || (p.ref_poc[0] == q.ref_poc[1] && p.ref_poc[1] == q.ref_poc[0]);
        if !same {
            return 1;
        }
        if p.ref_poc[0] != p.ref_poc[1] {
            if p.ref_poc[0] == q.ref_poc[0] {
                u32::from(mv_diff(mv_q[0], mv_p[0]) || mv_diff(mv_q[1], mv_p[1]))
            } else {
                u32::from(mv_diff(mv_q[1], mv_p[0]) || mv_diff(mv_q[0], mv_p[1]))
            }
        } else {
            let forward = mv_diff(mv_q[0], mv_p[0]) || mv_diff(mv_q[1], mv_p[1]);
            let backward = mv_diff(mv_q[1], mv_p[0]) || mv_diff(mv_q[0], mv_p[1]);
            u32::from(forward && backward)
        }
    } else {
        u32::from(p.ref_poc[0] != q.ref_poc[0] || mv_diff(mv_q[0], mv_p[0]))
    }
}

fn bs_v(cells: &[Cell], info: &DbInfo<'_>, x: usize, y: usize, chroma: bool) -> u32 {
    bs_edge(
        cell_at(cells, info, x - 1, y),
        cell_at(cells, info, x, y),
        chroma,
    )
}

fn bs_h(cells: &[Cell], info: &DbInfo<'_>, x: usize, y: usize, chroma: bool) -> u32 {
    bs_edge(
        cell_at(cells, info, x, y - 1),
        cell_at(cells, info, x, y),
        chroma,
    )
}

fn filter_edge_vertical(
    frame: &mut crate::decode::Frame,
    cells: &[Cell],
    info: &DbInfo<'_>,
    x: usize,
    y: usize,
) {
    if x == 0 || x >= info.pic_w || y >= info.pic_h {
        return;
    }
    let ctb = info.ctb(x, y);
    if info.ctb_disabled[ctb] || !info.same_region(x - 1, y, x, y) {
        return;
    }
    let bd_scale = 1i32 << (frame.bit_depth.saturating_sub(8));
    for s in 0..2 {
        let yy = y + s * 4;
        if yy >= info.pic_h || yy + 3 >= info.pic_h {
            continue;
        }
        let bs = bs_v(cells, info, x, yy, false);
        if bs == 0 {
            continue;
        }
        let qc = cell_at(cells, info, x, yy);
        let pc = cell_at(cells, info, x - 1, yy);
        let np = (info.pcm_disable && pc.pcm) || pc.lossless;
        let nq = (info.pcm_disable && qc.pcm) || qc.lossless;
        let qp_p = cell_qp(cells, info, x - 1, yy);
        let qp_q = cell_qp(cells, info, x, yy);
        let qp = (qp_p + qp_q + 1) >> 1;
        let tc_idx = clip(
            qp + 2 * (bs as i32 - 1) + i32::from(info.ctb_tc[info.ctb(x, yy)]) * 2,
            0,
            53,
        );
        let beta_idx = clip(qp + i32::from(info.ctb_beta[info.ctb(x, yy)]) * 2, 0, 51);
        let tc = TC[tc_idx as usize] * bd_scale;
        let beta = BETA[beta_idx as usize] * bd_scale;
        filter_luma_lines_v(frame, x, yy, tc, beta, np, nq);
    }
    // Chroma deblocking uses an 8-chroma-sample grid.
    let (sx, sy) = chroma_subsampling(frame);
    if !x.is_multiple_of(8 * sx) {
        return;
    }
    let cn = 4 / sy;
    for s in 0..2 {
        let yy = y + s * 4;
        if yy >= info.pic_h {
            continue;
        }
        let bs = bs_v(cells, info, x, yy, true);
        let qc = cell_at(cells, info, x, yy);
        let pc = cell_at(cells, info, x - 1, yy);
        if bs <= 1 {
            continue;
        }
        let np = (info.pcm_disable && pc.pcm) || pc.lossless;
        let nq = (info.pcm_disable && qc.pcm) || qc.lossless;
        let qp_p = cell_qp(cells, info, x - 1, yy);
        let qp_q = cell_qp(cells, info, x, yy);
        let tc_idx = chroma_tc_index(info, qp_p, qp_q, x, yy, info.pps_cb_offset);
        filter_chroma_v(
            frame,
            1,
            x / sx,
            yy / sy,
            TC[tc_idx as usize] * bd_scale,
            cn,
            np,
            nq,
        );
        let tc_idx = chroma_tc_index(info, qp_p, qp_q, x, yy, info.pps_cr_offset);
        filter_chroma_v(
            frame,
            2,
            x / sx,
            yy / sy,
            TC[tc_idx as usize] * bd_scale,
            cn,
            np,
            nq,
        );
    }
}

fn filter_edge_horizontal(
    frame: &mut crate::decode::Frame,
    cells: &[Cell],
    info: &DbInfo<'_>,
    x: usize,
    y: usize,
) {
    if y == 0 || y >= info.pic_h || x >= info.pic_w {
        return;
    }
    let ctb = info.ctb(x, y);
    if info.ctb_disabled[ctb] || !info.same_region(x, y - 1, x, y) {
        return;
    }
    let bd_scale = 1i32 << (frame.bit_depth.saturating_sub(8));
    for s in 0..2 {
        let xx = x + s * 4;
        if xx >= info.pic_w || xx + 3 >= info.pic_w {
            continue;
        }
        let bs = bs_h(cells, info, xx, y, false);
        if bs == 0 {
            continue;
        }
        let qc = cell_at(cells, info, xx, y);
        let pc = cell_at(cells, info, xx, y - 1);
        let np = (info.pcm_disable && pc.pcm) || pc.lossless;
        let nq = (info.pcm_disable && qc.pcm) || qc.lossless;
        let qp_p = cell_qp(cells, info, xx, y - 1);
        let qp_q = cell_qp(cells, info, xx, y);
        let qp = (qp_p + qp_q + 1) >> 1;
        let tc_idx = clip(
            qp + 2 * (bs as i32 - 1) + i32::from(info.ctb_tc[info.ctb(xx, y)]) * 2,
            0,
            53,
        );
        let beta_idx = clip(qp + i32::from(info.ctb_beta[info.ctb(xx, y)]) * 2, 0, 51);
        filter_luma_lines_h(
            frame,
            xx,
            y,
            TC[tc_idx as usize] * bd_scale,
            BETA[beta_idx as usize] * bd_scale,
            np,
            nq,
        );
    }
    let (sx, sy) = chroma_subsampling(frame);
    if !y.is_multiple_of(8 * sy) {
        return;
    }
    let cn = 4 / sx;
    for s in 0..2 {
        let xx = x + s * 4;
        if xx >= info.pic_w {
            continue;
        }
        let bs = bs_h(cells, info, xx, y, true);
        let qc = cell_at(cells, info, xx, y);
        let pc = cell_at(cells, info, xx, y - 1);
        if bs <= 1 {
            continue;
        }
        let np = (info.pcm_disable && pc.pcm) || pc.lossless;
        let nq = (info.pcm_disable && qc.pcm) || qc.lossless;
        let qp_p = cell_qp(cells, info, xx, y - 1);
        let qp_q = cell_qp(cells, info, xx, y);
        let tc_idx = chroma_tc_index(info, qp_p, qp_q, xx, y, info.pps_cb_offset);
        filter_chroma_h(
            frame,
            1,
            xx / sx,
            y / sy,
            TC[tc_idx as usize] * bd_scale,
            cn,
            np,
            nq,
        );
        let tc_idx = chroma_tc_index(info, qp_p, qp_q, xx, y, info.pps_cr_offset);
        filter_chroma_h(
            frame,
            2,
            xx / sx,
            y / sy,
            TC[tc_idx as usize] * bd_scale,
            cn,
            np,
            nq,
        );
    }
}

fn chroma_subsampling(frame: &crate::decode::Frame) -> (usize, usize) {
    match frame.chroma {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    }
}

fn cell_qp(cells: &[Cell], info: &DbInfo<'_>, x: usize, y: usize) -> i32 {
    cells[(y / 4) * info.cell_w + x / 4].qp
}

fn chroma_tc_index(info: &DbInfo<'_>, qp_p: i32, qp_q: i32, x: usize, y: usize, off: i32) -> i32 {
    let avg = (qp_p + qp_q + 1) >> 1;
    let base = avg + off;
    // The non-linear chroma QP table applies to 4:2:0 only; 4:2:2 and 4:4:4
    // use the identity mapping (HM g_aucChromaScale).
    let cqp = if base >= 58 {
        base - 6
    } else if base >= 0 {
        if info.chroma == 1 {
            CHROMA_SCALE[base as usize]
        } else {
            base
        }
    } else {
        base
    };
    let tc_off = i32::from(info.ctb_tc[info.ctb(x, y)]) * 2;
    clip(cqp + 2 + tc_off, 0, 53)
}

fn plane_of(frame: &crate::decode::Frame, plane: usize) -> &crate::decode::Plane {
    match plane {
        0 => &frame.y,
        1 => &frame.u,
        _ => &frame.v,
    }
}

fn plane_of_mut(frame: &mut crate::decode::Frame, plane: usize) -> &mut crate::decode::Plane {
    match plane {
        0 => &mut frame.y,
        1 => &mut frame.u,
        _ => &mut frame.v,
    }
}

fn max_sample(frame: &crate::decode::Frame) -> i32 {
    (1i32 << frame.bit_depth) - 1
}

fn px(frame: &crate::decode::Frame, plane: usize, x: usize, y: usize) -> i32 {
    let p = plane_of(frame, plane);
    i32::from(p.data[y * p.w + x])
}

fn setpx(frame: &mut crate::decode::Frame, plane: usize, x: usize, y: usize, v: i32) {
    let max = max_sample(frame);
    let p = plane_of_mut(frame, plane);
    p.data[y * p.w + x] = v.clamp(0, max) as u16;
}

fn filter_luma_lines_v(
    frame: &mut crate::decode::Frame,
    x: usize,
    y0: usize,
    tc: i32,
    beta: i32,
    np: bool,
    nq: bool,
) {
    let luma = &frame.y;
    let w = luma.w;
    let d = &luma.data;
    let r0 = y0 * w + x;
    let p2_0 = i32::from(d[r0 - 3]);
    let p1_0 = i32::from(d[r0 - 2]);
    let p0_0 = i32::from(d[r0 - 1]);
    let q0_0 = i32::from(d[r0]);
    let q1_0 = i32::from(d[r0 + 1]);
    let q2_0 = i32::from(d[r0 + 2]);
    let dp0 = (p2_0 - 2 * p1_0 + p0_0).abs();
    let dq0 = (q2_0 - 2 * q1_0 + q0_0).abs();

    let r3 = (y0 + 3) * w + x;
    let p2_3 = i32::from(d[r3 - 3]);
    let p1_3 = i32::from(d[r3 - 2]);
    let p0_3 = i32::from(d[r3 - 1]);
    let q0_3 = i32::from(d[r3]);
    let q1_3 = i32::from(d[r3 + 1]);
    let q2_3 = i32::from(d[r3 + 2]);
    let dp3 = (p2_3 - 2 * p1_3 + p0_3).abs();
    let dq3 = (q2_3 - 2 * q1_3 + q0_3).abs();

    let dp = dp0 + dp3;
    let dq = dq0 + dq3;
    let dsum = dp + dq;
    if dsum >= beta {
        return;
    }
    let side = (beta + (beta >> 1)) >> 3;
    let fp = dp < side;
    let fq = dq < side;
    let strong = strong_line_v(frame, x, y0, p0_0, q0_0, dp0 + dq0, beta, tc)
        && strong_line_v(frame, x, y0 + 3, p0_3, q0_3, dp3 + dq3, beta, tc);
    for i in 0..4 {
        pel_filter_luma_v(frame, x, y0 + i, tc, strong, fp, fq, np, nq);
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn strong_line_v(
    frame: &crate::decode::Frame,
    x: usize,
    y: usize,
    p0: i32,
    q0: i32,
    dpq: i32,
    beta: i32,
    tc: i32,
) -> bool {
    let p3 = px(frame, 0, x - 4, y);
    let q3 = px(frame, 0, x + 3, y);
    (p3 - p0).abs() + (q0 - q3).abs() < (beta >> 3)
        && 2 * dpq < (beta >> 2)
        && (p0 - q0).abs() < ((tc * 5 + 1) >> 1)
}

fn pel_filter_luma_v(
    frame: &mut crate::decode::Frame,
    x: usize,
    y: usize,
    tc: i32,
    strong: bool,
    fp: bool,
    fq: bool,
    np: bool,
    nq: bool,
) {
    let m0 = px(frame, 0, x - 4, y);
    let m1 = px(frame, 0, x - 3, y);
    let m2 = px(frame, 0, x - 2, y);
    let m3 = px(frame, 0, x - 1, y);
    let m4 = px(frame, 0, x, y);
    let m5 = px(frame, 0, x + 1, y);
    let m6 = px(frame, 0, x + 2, y);
    let m7 = px(frame, 0, x + 3, y);
    if strong {
        setpx(
            frame,
            0,
            x - 1,
            y,
            clip(
                (m1 + 2 * m2 + 2 * m3 + 2 * m4 + m5 + 4) >> 3,
                m3 - 2 * tc,
                m3 + 2 * tc,
            ),
        );
        setpx(
            frame,
            0,
            x,
            y,
            clip(
                (m2 + 2 * m3 + 2 * m4 + 2 * m5 + m6 + 4) >> 3,
                m4 - 2 * tc,
                m4 + 2 * tc,
            ),
        );
        setpx(
            frame,
            0,
            x - 2,
            y,
            clip((m1 + m2 + m3 + m4 + 2) >> 2, m2 - 2 * tc, m2 + 2 * tc),
        );
        setpx(
            frame,
            0,
            x + 1,
            y,
            clip((m3 + m4 + m5 + m6 + 2) >> 2, m5 - 2 * tc, m5 + 2 * tc),
        );
        setpx(
            frame,
            0,
            x - 3,
            y,
            clip(
                (2 * m0 + 3 * m1 + m2 + m3 + m4 + 4) >> 3,
                m1 - 2 * tc,
                m1 + 2 * tc,
            ),
        );
        setpx(
            frame,
            0,
            x + 2,
            y,
            clip(
                (m3 + m4 + m5 + 3 * m6 + 2 * m7 + 4) >> 3,
                m6 - 2 * tc,
                m6 + 2 * tc,
            ),
        );
    } else {
        let delta = (9 * (m4 - m3) - 3 * (m5 - m2) + 8) >> 4;
        if delta.abs() >= tc * 10 {
            return;
        }
        let delta = clip(delta, -tc, tc);
        setpx(frame, 0, x - 1, y, m3 + delta);
        setpx(frame, 0, x, y, m4 - delta);
        let tc2 = tc >> 1;
        if fp {
            let d1 = clip((((m1 + m3 + 1) >> 1) - m2 + delta) >> 1, -tc2, tc2);
            setpx(frame, 0, x - 2, y, m2 + d1);
        }
        if fq {
            let d2 = clip((((m6 + m4 + 1) >> 1) - m5 - delta) >> 1, -tc2, tc2);
            setpx(frame, 0, x + 1, y, m5 + d2);
        }
    }
    if np {
        setpx(frame, 0, x - 1, y, m3);
        setpx(frame, 0, x - 2, y, m2);
        setpx(frame, 0, x - 3, y, m1);
    }
    if nq {
        setpx(frame, 0, x, y, m4);
        setpx(frame, 0, x + 1, y, m5);
        setpx(frame, 0, x + 2, y, m6);
    }
}

fn filter_luma_lines_h(
    frame: &mut crate::decode::Frame,
    x0: usize,
    y: usize,
    tc: i32,
    beta: i32,
    np: bool,
    nq: bool,
) {
    let luma = &frame.y;
    let w = luma.w;
    let d = &luma.data;
    let base = y * w + x0;
    let p2_0 = i32::from(d[base - 3 * w]);
    let p1_0 = i32::from(d[base - 2 * w]);
    let p0_0 = i32::from(d[base - w]);
    let q0_0 = i32::from(d[base]);
    let q1_0 = i32::from(d[base + w]);
    let q2_0 = i32::from(d[base + 2 * w]);
    let dp0 = (p2_0 - 2 * p1_0 + p0_0).abs();
    let dq0 = (q2_0 - 2 * q1_0 + q0_0).abs();

    let b3 = base + 3;
    let p2_3 = i32::from(d[b3 - 3 * w]);
    let p1_3 = i32::from(d[b3 - 2 * w]);
    let p0_3 = i32::from(d[b3 - w]);
    let q0_3 = i32::from(d[b3]);
    let q1_3 = i32::from(d[b3 + w]);
    let q2_3 = i32::from(d[b3 + 2 * w]);
    let dp3 = (p2_3 - 2 * p1_3 + p0_3).abs();
    let dq3 = (q2_3 - 2 * q1_3 + q0_3).abs();

    let dp = dp0 + dp3;
    let dq = dq0 + dq3;
    let dsum = dp + dq;
    if dsum >= beta {
        return;
    }
    let side = (beta + (beta >> 1)) >> 3;
    let fp = dp < side;
    let fq = dq < side;
    let strong = strong_line_h(frame, x0, y, p0_0, q0_0, dp0 + dq0, beta, tc)
        && strong_line_h(frame, x0 + 3, y, p0_3, q0_3, dp3 + dq3, beta, tc);
    for i in 0..4 {
        pel_filter_luma_h(frame, x0 + i, y, tc, strong, fp, fq, np, nq);
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn strong_line_h(
    frame: &crate::decode::Frame,
    x: usize,
    y: usize,
    p0: i32,
    q0: i32,
    dpq: i32,
    beta: i32,
    tc: i32,
) -> bool {
    let p3 = px(frame, 0, x, y - 4);
    let q3 = px(frame, 0, x, y + 3);
    (p3 - p0).abs() + (q0 - q3).abs() < (beta >> 3)
        && 2 * dpq < (beta >> 2)
        && (p0 - q0).abs() < ((tc * 5 + 1) >> 1)
}

fn pel_filter_luma_h(
    frame: &mut crate::decode::Frame,
    x: usize,
    y: usize,
    tc: i32,
    strong: bool,
    fp: bool,
    fq: bool,
    np: bool,
    nq: bool,
) {
    let m0 = px(frame, 0, x, y - 4);
    let m1 = px(frame, 0, x, y - 3);
    let m2 = px(frame, 0, x, y - 2);
    let m3 = px(frame, 0, x, y - 1);
    let m4 = px(frame, 0, x, y);
    let m5 = px(frame, 0, x, y + 1);
    let m6 = px(frame, 0, x, y + 2);
    let m7 = px(frame, 0, x, y + 3);
    if strong {
        setpx(
            frame,
            0,
            x,
            y - 1,
            clip(
                (m1 + 2 * m2 + 2 * m3 + 2 * m4 + m5 + 4) >> 3,
                m3 - 2 * tc,
                m3 + 2 * tc,
            ),
        );
        setpx(
            frame,
            0,
            x,
            y,
            clip(
                (m2 + 2 * m3 + 2 * m4 + 2 * m5 + m6 + 4) >> 3,
                m4 - 2 * tc,
                m4 + 2 * tc,
            ),
        );
        setpx(
            frame,
            0,
            x,
            y - 2,
            clip((m1 + m2 + m3 + m4 + 2) >> 2, m2 - 2 * tc, m2 + 2 * tc),
        );
        setpx(
            frame,
            0,
            x,
            y + 1,
            clip((m3 + m4 + m5 + m6 + 2) >> 2, m5 - 2 * tc, m5 + 2 * tc),
        );
        setpx(
            frame,
            0,
            x,
            y - 3,
            clip(
                (2 * m0 + 3 * m1 + m2 + m3 + m4 + 4) >> 3,
                m1 - 2 * tc,
                m1 + 2 * tc,
            ),
        );
        setpx(
            frame,
            0,
            x,
            y + 2,
            clip(
                (m3 + m4 + m5 + 3 * m6 + 2 * m7 + 4) >> 3,
                m6 - 2 * tc,
                m6 + 2 * tc,
            ),
        );
    } else {
        let delta = (9 * (m4 - m3) - 3 * (m5 - m2) + 8) >> 4;
        if delta.abs() >= tc * 10 {
            return;
        }
        let delta = clip(delta, -tc, tc);
        setpx(frame, 0, x, y - 1, m3 + delta);
        setpx(frame, 0, x, y, m4 - delta);
        let tc2 = tc >> 1;
        if fp {
            let d1 = clip((((m1 + m3 + 1) >> 1) - m2 + delta) >> 1, -tc2, tc2);
            setpx(frame, 0, x, y - 2, m2 + d1);
        }
        if fq {
            let d2 = clip((((m6 + m4 + 1) >> 1) - m5 - delta) >> 1, -tc2, tc2);
            setpx(frame, 0, x, y + 1, m5 + d2);
        }
    }
    if np {
        setpx(frame, 0, x, y - 1, m3);
        setpx(frame, 0, x, y - 2, m2);
        setpx(frame, 0, x, y - 3, m1);
    }
    if nq {
        setpx(frame, 0, x, y, m4);
        setpx(frame, 0, x, y + 1, m5);
        setpx(frame, 0, x, y + 2, m6);
    }
}

fn chroma_px(frame: &crate::decode::Frame, plane: usize, x: usize, y: usize) -> i32 {
    px(frame, plane, x, y)
}

fn chroma_set(frame: &mut crate::decode::Frame, plane: usize, x: usize, y: usize, v: i32) {
    setpx(frame, plane, x, y, v);
}

fn pel_filter_chroma(
    frame: &mut crate::decode::Frame,
    plane: usize,
    x: usize,
    y: usize,
    tc: i32,
    vertical: bool,
    np: bool,
    nq: bool,
) {
    let (m3, m4, m2, m5) = if vertical {
        (
            chroma_px(frame, plane, x - 1, y),
            chroma_px(frame, plane, x, y),
            chroma_px(frame, plane, x - 2, y),
            chroma_px(frame, plane, x + 1, y),
        )
    } else {
        (
            chroma_px(frame, plane, x, y - 1),
            chroma_px(frame, plane, x, y),
            chroma_px(frame, plane, x, y - 2),
            chroma_px(frame, plane, x, y + 1),
        )
    };
    let delta = clip((((m4 - m3) << 2) + m2 - m5 + 4) >> 3, -tc, tc);
    if vertical {
        chroma_set(frame, plane, x - 1, y, m3 + delta);
        chroma_set(frame, plane, x, y, m4 - delta);
        if np {
            chroma_set(frame, plane, x - 1, y, m3);
        }
        if nq {
            chroma_set(frame, plane, x, y, m4);
        }
    } else {
        chroma_set(frame, plane, x, y - 1, m3 + delta);
        chroma_set(frame, plane, x, y, m4 - delta);
        if np {
            chroma_set(frame, plane, x, y - 1, m3);
        }
        if nq {
            chroma_set(frame, plane, x, y, m4);
        }
    }
}

fn filter_chroma_v(
    frame: &mut crate::decode::Frame,
    plane: usize,
    x: usize,
    y: usize,
    tc: i32,
    n: usize,
    np: bool,
    nq: bool,
) {
    for i in 0..n {
        pel_filter_chroma(frame, plane, x, y + i, tc, true, np, nq);
    }
}

fn filter_chroma_h(
    frame: &mut crate::decode::Frame,
    plane: usize,
    x: usize,
    y: usize,
    tc: i32,
    n: usize,
    np: bool,
    nq: bool,
) {
    for i in 0..n {
        pel_filter_chroma(frame, plane, x + i, y, tc, false, np, nq);
    }
}

pub(crate) fn sao(
    frame: &mut crate::decode::Frame,
    src_planes: [&crate::decode::Plane; 3],
    cells: &[Cell],
    info: &DbInfo<'_>,
    comps: &[(SaoComp, SaoComp, SaoComp)],
    enabled_luma: &[bool],
    enabled_chroma: &[bool],
) {
    let ctu_w = info.ctu_w;
    let ctu_h = info.pic_h.div_ceil(info.ctu);
    for ctb in 0..ctu_w * ctu_h {
        let (tx, ty) = ((ctb % ctu_w) * info.ctu, (ctb / ctu_w) * info.ctu);
        let (l, cb, cr) = comps[ctb];
        let l_en = enabled_luma[ctb];
        let c_en = enabled_chroma[ctb];
        if l_en && l.mode == 1 {
            sao_plane(frame, src_planes[0], info, tx, ty, 0, &l);
        }
        if c_en {
            if cb.mode == 1 {
                sao_plane(frame, src_planes[1], info, tx, ty, 1, &cb);
            }
            if cr.mode == 1 {
                sao_plane(frame, src_planes[2], info, tx, ty, 2, &cr);
            }
        }
        let _ = cells;
    }
}

fn sao_plane(
    frame: &mut crate::decode::Frame,
    sp: &crate::decode::Plane,
    info: &DbInfo<'_>,
    tx: usize,
    ty: usize,
    plane: usize,
    comp: &SaoComp,
) {
    let (sx, sy) = if plane == 0 {
        (1, 1)
    } else {
        chroma_subsampling(frame)
    };
    let (pw, ph) = if plane == 0 {
        (info.pic_w, info.pic_h)
    } else {
        (info.pic_w / sx, info.pic_h / sy)
    };
    let x0 = tx / sx;
    let y0 = ty / sy;
    let w = (info.ctu / sx).min(pw - x0);
    let h = (info.ctu / sy).min(ph - y0);
    let bo = comp.type_idx == 1;
    let eo_class = comp.eo_class;
    let shift = u32::from(frame.bit_depth) - 5;
    let off_scale = 1i32
        << if plane == 0 {
            info.sao_scale_luma
        } else {
            info.sao_scale_chroma
        };
    let table = [
        comp.offsets[0] * off_scale,
        comp.offsets[1] * off_scale,
        0,
        -comp.offsets[2] * off_scale,
        -comp.offsets[3] * off_scale,
    ];
    let tile = info.tile_of[info.ctb(tx, ty)];
    let cb = info.ctb(tx, ty);
    let cb_x = cb % info.ctu_w;
    let cb_y = cb / info.ctu_w;
    let cur_start = info.ctb_slice_start[cb];
    let cur_lf = info.ctb_lf_slices[cb];
    // Precompute the 3x3 CTB-neighbourhood availability once per CTB instead of
    // per pixel (HM TComPicSym::deriveLoopFilterBoundaryAvailibility).
    let mut ctb_ok = [[false; 3]; 3];
    let ctu_h = info.pic_h.div_ceil(info.ctu);
    for (dy_idx, dcy) in [-1isize, 0, 1].into_iter().enumerate() {
        let ny = cb_y as isize + dcy;
        if ny < 0 || ny >= ctu_h as isize {
            continue;
        }
        for (dx_idx, dcx) in [-1isize, 0, 1].into_iter().enumerate() {
            let nx = cb_x as isize + dcx;
            if nx < 0 || nx >= info.ctu_w as isize {
                continue;
            }
            if dcx == 0 && dcy == 0 {
                ctb_ok[dy_idx][dx_idx] = true;
                continue;
            }
            let nb = ny as usize * info.ctu_w + nx as usize;
            if !info.lf_tiles && info.tile_of[nb] != tile {
                continue;
            }
            let nb_start = info.ctb_slice_start[nb];
            if nb_start == cur_start {
                ctb_ok[dy_idx][dx_idx] = true;
                continue;
            }
            let nb_lf = info.ctb_lf_slices[nb];
            ctb_ok[dy_idx][dx_idx] = match (dcx.cmp(&0), dcy.cmp(&0)) {
                (std::cmp::Ordering::Less, std::cmp::Ordering::Less)
                | (std::cmp::Ordering::Less, std::cmp::Ordering::Equal)
                | (std::cmp::Ordering::Equal, std::cmp::Ordering::Less) => cur_lf,
                (std::cmp::Ordering::Less, std::cmp::Ordering::Greater)
                | (std::cmp::Ordering::Greater, std::cmp::Ordering::Less) => {
                    if cur_start > nb_start { cur_lf } else { nb_lf }
                }
                _ => nb_lf,
            };
        }
    }
    let ctb_w_p = (info.ctu / sx) as i32;
    let ctb_h_p = (info.ctu / sy) as i32;
    let x0_i = x0 as i32;
    let y0_i = y0 as i32;
    let avail = |nx: i32, ny: i32| -> bool {
        if nx < 0 || ny < 0 || nx >= pw as i32 || ny >= ph as i32 {
            return false;
        }
        let dcx = if nx < x0_i {
            0
        } else if nx >= x0_i + ctb_w_p {
            2
        } else {
            1
        };
        let dcy = if ny < y0_i {
            0
        } else if ny >= y0_i + ctb_h_p {
            2
        } else {
            1
        };
        ctb_ok[dcy][dcx]
    };

    let max = max_sample(frame);
    let sw = sp.w;
    let sp_data = &sp.data;
    let out = if plane == 0 {
        &mut frame.y
    } else if plane == 1 {
        &mut frame.u
    } else {
        &mut frame.v
    };
    let dw = out.w;
    let dst_data = &mut out.data;

    if bo {
        let band_pos = i32::from(comp.band_pos);
        let offsets = [
            comp.offsets[0] * off_scale,
            comp.offsets[1] * off_scale,
            comp.offsets[2] * off_scale,
            comp.offsets[3] * off_scale,
        ];
        for y in y0..y0 + h {
            let srow = &sp_data[y * sw + x0..y * sw + x0 + w];
            let drow = &mut dst_data[y * dw + x0..y * dw + x0 + w];
            crate::simd::sao_bo_row(srow, drow, shift, band_pos, offsets, max);
        }
        return;
    }

    let (dx, dy) = match eo_class {
        0 => (1i32, 0i32),
        1 => (0, 1),
        2 => (1, 1),
        _ => (-1, 1),
    };
    let edge_px = |x: usize, y: usize| -> u16 {
        let p = i32::from(sp_data[y * sw + x]);
        let n1x = x as i32 - dx;
        let n1y = y as i32 - dy;
        let n2x = x as i32 + dx;
        let n2y = y as i32 + dy;
        if !avail(n1x, n1y) || !avail(n2x, n2y) {
            p as u16
        } else {
            let a = i32::from(sp_data[n1y as usize * sw + n1x as usize]);
            let b = i32::from(sp_data[n2y as usize * sw + n2x as usize]);
            let idx = ((p - a).signum() + (p - b).signum() + 2) as usize;
            (p + table[idx]).clamp(0, max) as u16
        }
    };

    if w <= 2 || h <= 2 {
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                dst_data[y * dw + x] = edge_px(x, y);
            }
        }
        return;
    }

    // Top edge row
    for x in x0..x0 + w {
        dst_data[y0 * dw + x] = edge_px(x, y0);
    }
    // Interior rows: left/right border pixels use edge_px; interior (x0+1..x0+w-1)
    // neighbours stay inside the current CTB and need no bounds/slice checks.
    let inner_w = w - 2;
    for y in y0 + 1..y0 + h - 1 {
        dst_data[y * dw + x0] = edge_px(x0, y);
        let base = y * sw + x0 + 1;
        let dbase = y * dw + x0 + 1;
        let (a_off, b_off): (usize, usize) = match eo_class {
            0 => (base - 1, base + 1),
            1 => (base - sw, base + sw),
            2 => (base - sw - 1, base + sw + 1),
            _ => (base - sw + 1, base + sw - 1),
        };
        crate::simd::sao_eo_row(
            &sp_data[base..base + inner_w],
            &sp_data[a_off..a_off + inner_w],
            &sp_data[b_off..b_off + inner_w],
            &mut dst_data[dbase..dbase + inner_w],
            table,
            max,
        );
        dst_data[y * dw + x0 + w - 1] = edge_px(x0 + w - 1, y);
    }
    // Bottom edge row
    let yb = y0 + h - 1;
    for x in x0..x0 + w {
        dst_data[yb * dw + x] = edge_px(x, yb);
    }
}
