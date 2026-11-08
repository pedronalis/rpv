//! VP8 loop filter (RFC 6386 section 15).
use crate::frame::Frame;
use crate::header::{LoopFilter, Segmentation};

#[inline]
fn sat8(v: i32) -> i32 {
    v.clamp(-128, 127)
}

#[inline]
fn sat_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn abs(v: i32) -> i32 {
    v.abs()
}

#[inline]
fn high_edge_variance(buf: &[u8], at: usize, step: usize, hev: i32) -> bool {
    let p1 = i32::from(buf[at - 2 * step]);
    let p0 = i32::from(buf[at - step]);
    let q0 = i32::from(buf[at]);
    let q1 = i32::from(buf[at + step]);
    abs(p1 - p0) > hev || abs(q1 - q0) > hev
}

#[inline]
fn normal_threshold(
    buf: &[u8],
    at: usize,
    step: usize,
    edge_limit: i32,
    interior_limit: i32,
) -> bool {
    let p3 = i32::from(buf[at - 4 * step]);
    let p2 = i32::from(buf[at - 3 * step]);
    let p1 = i32::from(buf[at - 2 * step]);
    let p0 = i32::from(buf[at - step]);
    let q0 = i32::from(buf[at]);
    let q1 = i32::from(buf[at + step]);
    let q2 = i32::from(buf[at + 2 * step]);
    let q3 = i32::from(buf[at + 3 * step]);
    abs(p0 - q0) * 2 + (abs(p1 - q1) >> 1) <= 2 * edge_limit + interior_limit
        && abs(p3 - p2) <= interior_limit
        && abs(p2 - p1) <= interior_limit
        && abs(p1 - p0) <= interior_limit
        && abs(q3 - q2) <= interior_limit
        && abs(q2 - q1) <= interior_limit
        && abs(q1 - q0) <= interior_limit
}

#[inline]
fn filter_common(buf: &mut [u8], at: usize, step: usize, outer: bool) {
    let p1 = i32::from(buf[at - 2 * step]);
    let p0 = i32::from(buf[at - step]);
    let q0 = i32::from(buf[at]);
    let q1 = i32::from(buf[at + step]);
    let mut a = 3 * (q0 - p0);
    if outer {
        a += sat8(p1 - q1);
    }
    a = sat8(a);
    let f1 = if a + 4 > 127 { 127 } else { a + 4 } >> 3;
    let f2 = if a + 3 > 127 { 127 } else { a + 3 } >> 3;
    buf[at - step] = sat_u8(p0 + f2);
    buf[at] = sat_u8(q0 - f1);
    if !outer {
        let a = (f1 + 1) >> 1;
        buf[at - 2 * step] = sat_u8(p1 + a);
        buf[at + step] = sat_u8(q1 - a);
    }
}

#[inline]
fn filter_mb_edge(buf: &mut [u8], at: usize, step: usize) {
    let p2 = i32::from(buf[at - 3 * step]);
    let p1 = i32::from(buf[at - 2 * step]);
    let p0 = i32::from(buf[at - step]);
    let q0 = i32::from(buf[at]);
    let q1 = i32::from(buf[at + step]);
    let q2 = i32::from(buf[at + 2 * step]);
    let w = sat8(sat8(p1 - q1) + 3 * (q0 - p0));
    let a = (27 * w + 63) >> 7;
    buf[at - step] = sat_u8(p0 + a);
    buf[at] = sat_u8(q0 - a);
    let a = (18 * w + 63) >> 7;
    buf[at - 2 * step] = sat_u8(p1 + a);
    buf[at + step] = sat_u8(q1 - a);
    let a = (9 * w + 63) >> 7;
    buf[at - 3 * step] = sat_u8(p2 + a);
    buf[at + 2 * step] = sat_u8(q2 - a);
}

fn simple_v_edge(buf: &mut [u8], at: usize, stride: usize, rows: usize, limit: i32) {
    for i in 0..rows {
        let q = at + i * stride;
        let p0 = i32::from(buf[q - 1]);
        let p1 = i32::from(buf[q - 2]);
        let q0 = i32::from(buf[q]);
        let q1 = i32::from(buf[q + 1]);
        if abs(p0 - q0) * 2 + (abs(p1 - q1) >> 1) <= limit {
            filter_common(buf, q, 1, true);
        }
    }
}

fn simple_h_edge(buf: &mut [u8], at: usize, stride: usize, cols: usize, limit: i32) {
    for i in 0..cols {
        let q = at + i;
        let p0 = i32::from(buf[q - stride]);
        let p1 = i32::from(buf[q - 2 * stride]);
        let q0 = i32::from(buf[q]);
        let q1 = i32::from(buf[q + stride]);
        if abs(p0 - q0) * 2 + (abs(p1 - q1) >> 1) <= limit {
            filter_common(buf, q, stride, true);
        }
    }
}

fn normal_v_edge(
    buf: &mut [u8],
    at: usize,
    stride: usize,
    rows: usize,
    edge_limit: i32,
    interior_limit: i32,
    hev: i32,
) {
    for i in 0..rows {
        let q = at + i * stride;
        if normal_threshold(buf, q, 1, edge_limit, interior_limit) {
            if high_edge_variance(buf, q, 1, hev) {
                filter_common(buf, q, 1, true);
            } else {
                filter_mb_edge(buf, q, 1);
            }
        }
    }
}

fn normal_h_edge(
    buf: &mut [u8],
    at: usize,
    stride: usize,
    cols: usize,
    edge_limit: i32,
    interior_limit: i32,
    hev: i32,
) {
    for i in 0..cols {
        let q = at + i;
        if normal_threshold(buf, q, stride, edge_limit, interior_limit) {
            if high_edge_variance(buf, q, stride, hev) {
                filter_common(buf, q, stride, true);
            } else {
                filter_mb_edge(buf, q, stride);
            }
        }
    }
}

fn sub_v_edge(
    buf: &mut [u8],
    at: usize,
    stride: usize,
    rows: usize,
    edge_limit: i32,
    interior_limit: i32,
    hev: i32,
) {
    for i in 0..rows {
        let q = at + i * stride;
        if normal_threshold(buf, q, 1, edge_limit, interior_limit) {
            filter_common(buf, q, 1, high_edge_variance(buf, q, 1, hev));
        }
    }
}

fn sub_h_edge(
    buf: &mut [u8],
    at: usize,
    stride: usize,
    cols: usize,
    edge_limit: i32,
    interior_limit: i32,
    hev: i32,
) {
    for i in 0..cols {
        let q = at + i;
        if normal_threshold(buf, q, stride, edge_limit, interior_limit) {
            filter_common(buf, q, stride, high_edge_variance(buf, q, stride, hev));
        }
    }
}

pub(crate) struct MbFilter {
    pub level: i32,
    pub interior: i32,
    pub hev: i32,
    pub inner: bool,
}

pub(crate) fn strength(
    lf: &LoopFilter,
    seg: &Segmentation,
    segment: usize,
    ref_frame: usize,
    mode: usize,
    inner: bool,
    keyframe: bool,
) -> MbFilter {
    let mut level = if seg.enabled {
        if seg.absolute {
            seg.filter[segment]
        } else {
            i32::from(lf.level) + seg.filter[segment]
        }
    } else {
        i32::from(lf.level)
    };
    if lf.delta_enabled {
        level += lf.ref_delta[ref_frame];
        level += lf.mode_delta[mode];
    }
    level = level.clamp(0, 63);
    let mut interior = level;
    if lf.sharpness != 0 {
        interior >>= if lf.sharpness > 4 { 2 } else { 1 };
        interior = interior.min(9 - i32::from(lf.sharpness));
    }
    interior = interior.max(1);
    let mut hev = i32::from(level >= 15);
    if level >= 40 {
        hev += 1;
    }
    if level >= 20 && !keyframe {
        hev += 1;
    }
    MbFilter {
        level,
        interior,
        hev,
        inner,
    }
}

pub(crate) fn filter_mb(frame: &mut Frame, mb_x: usize, mb_y: usize, f: &MbFilter, simple: bool) {
    if f.level == 0 {
        return;
    }
    let (y_off, stride) = (frame.offset(mb_x * 16, mb_y * 16), frame.stride);
    let (u_off, uv_stride) = (frame.offset_uv(mb_x * 8, mb_y * 8), frame.uv_stride);
    if simple {
        let mb_limit = 2 * f.level + f.interior + 4;
        let b_limit = 2 * f.level + f.interior;
        {
            let buf = &mut frame.y;
            if mb_x > 0 {
                simple_v_edge(buf, y_off, stride, 16, mb_limit);
            }
            if f.inner {
                for x in [4, 8, 12] {
                    simple_v_edge(buf, y_off + x, stride, 16, b_limit);
                }
            }
            if mb_y > 0 {
                simple_h_edge(buf, y_off, stride, 16, mb_limit);
            }
            if f.inner {
                for y in [4, 8, 12] {
                    simple_h_edge(buf, y_off + y * stride, stride, 16, b_limit);
                }
            }
        }
        return;
    }
    let mb_limit = f.level + 2;
    let b_limit = f.level;
    {
        let buf = &mut frame.y;
        if mb_x > 0 {
            normal_v_edge(buf, y_off, stride, 16, mb_limit, f.interior, f.hev);
        }
        if f.inner {
            for x in [4, 8, 12] {
                sub_v_edge(buf, y_off + x, stride, 16, b_limit, f.interior, f.hev);
            }
        }
        if mb_y > 0 {
            normal_h_edge(buf, y_off, stride, 16, mb_limit, f.interior, f.hev);
        }
        if f.inner {
            for y in [4, 8, 12] {
                sub_h_edge(
                    buf,
                    y_off + y * stride,
                    stride,
                    16,
                    b_limit,
                    f.interior,
                    f.hev,
                );
            }
        }
    }
    {
        let buf = &mut frame.u;
        if mb_x > 0 {
            normal_v_edge(buf, u_off, uv_stride, 8, mb_limit, f.interior, f.hev);
        }
        if f.inner {
            sub_v_edge(buf, u_off + 4, uv_stride, 8, b_limit, f.interior, f.hev);
        }
        if mb_y > 0 {
            normal_h_edge(buf, u_off, uv_stride, 8, mb_limit, f.interior, f.hev);
        }
        if f.inner {
            sub_h_edge(
                buf,
                u_off + 4 * uv_stride,
                uv_stride,
                8,
                b_limit,
                f.interior,
                f.hev,
            );
        }
    }
    {
        let buf = &mut frame.v;
        if mb_x > 0 {
            normal_v_edge(buf, u_off, uv_stride, 8, mb_limit, f.interior, f.hev);
        }
        if f.inner {
            sub_v_edge(buf, u_off + 4, uv_stride, 8, b_limit, f.interior, f.hev);
        }
        if mb_y > 0 {
            normal_h_edge(buf, u_off, uv_stride, 8, mb_limit, f.interior, f.hev);
        }
        if f.inner {
            sub_h_edge(
                buf,
                u_off + 4 * uv_stride,
                uv_stride,
                8,
                b_limit,
                f.interior,
                f.hev,
            );
        }
    }
}
