//! VP9 loop filter (specification section 8.8).
use crate::block::Cfg;
use crate::frame::Frame;
use rpv_core::{Error, Result};

#[inline]
fn clip3(lo: i32, hi: i32, v: i32) -> i32 {
    v.clamp(lo, hi)
}

#[inline]
fn round2(x: i32, n: u32) -> i32 {
    (x + (1 << (n - 1))) >> n
}

#[inline]
fn filter4(v: i32, lo: i32, hi: i32) -> i32 {
    v.clamp(lo, hi)
}

/// Filters one edge pixel. `VERT` selects the sample direction: vertical
/// edges read across columns in one row, horizontal edges across rows in one
/// column. `idx` holds the clamped coordinates for the whole 8-tap reach,
/// computed once per edge instead of once per pixel.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn filter_pixel<const VERT: bool>(
    plane: &mut [u16],
    stride: usize,
    idx: &[usize; 16],
    base: usize,
    limit8: i32,
    blimit8: i32,
    thresh8: i32,
    size: u8,
    depth: u8,
    max: i32,
) {
    // Section 8.8.5.1: strengths and flat thresholds scale with bit depth.
    let shift = i32::from(depth - 8);
    let limit = limit8 << shift;
    let blimit = blimit8 << shift;
    let thresh = thresh8 << shift;
    let flat_thresh = 1i32 << shift;
    let lo = -(1i32 << (depth - 1));
    let hi = (1i32 << (depth - 1)) - 1;
    let mid = 0x80 << shift;

    macro_rules! get {
        ($o:expr) => {
            if VERT {
                i32::from(plane[base + idx[($o + 8) as usize]])
            } else {
                i32::from(plane[idx[($o + 8) as usize] * stride + base])
            }
        };
    }
    macro_rules! put {
        ($o:expr, $v:expr) => {{
            let v = i32::from($v).clamp(0, max) as u16;
            if VERT {
                plane[base + idx[($o + 8) as usize]] = v;
            } else {
                plane[idx[($o + 8) as usize] * stride + base] = v;
            }
        }};
    }

    let (p0, p1, p2, p3) = (get!(-1), get!(-2), get!(-3), get!(-4));
    let (q0, q1, q2, q3) = (get!(0), get!(1), get!(2), get!(3));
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
        flat = (p1 - p0).abs() <= flat_thresh
            && (q1 - q0).abs() <= flat_thresh
            && (p2 - p0).abs() <= flat_thresh
            && (q2 - q0).abs() <= flat_thresh
            && (p3 - p0).abs() <= flat_thresh
            && (q3 - q0).abs() <= flat_thresh;
    }
    let mut flat2 = true;
    let (mut p4, mut p5, mut p6, mut p7) = (p3, p2, p1, p0);
    let (mut q4, mut q5, mut q6, mut q7) = (q3, q2, q1, q0);
    if size >= 2 {
        (p4, p5, p6, p7) = (get!(-5), get!(-6), get!(-7), get!(-8));
        (q4, q5, q6, q7) = (get!(4), get!(5), get!(6), get!(7));
        flat2 = (p7 - p0).abs() <= flat_thresh
            && (q7 - q0).abs() <= flat_thresh
            && (p6 - p0).abs() <= flat_thresh
            && (q6 - q0).abs() <= flat_thresh
            && (p5 - p0).abs() <= flat_thresh
            && (q5 - q0).abs() <= flat_thresh
            && (p4 - p0).abs() <= flat_thresh
            && (q4 - q0).abs() <= flat_thresh;
    }
    if size == 0 || !flat {
        let ps1 = p1 - mid;
        let ps0 = p0 - mid;
        let qs0 = q0 - mid;
        let qs1 = q1 - mid;
        let mut f = if hev { filter4(ps1 - qs1, lo, hi) } else { 0 };
        f = filter4(f + 3 * (qs0 - ps0), lo, hi);
        let f1 = filter4(f + 4, lo, hi) >> 3;
        let f2 = filter4(f + 3, lo, hi) >> 3;
        put!(0, filter4(qs0 - f1, lo, hi) + mid);
        put!(-1, filter4(ps0 + f2, lo, hi) + mid);
        if !hev {
            let f = round2(f1, 1);
            put!(1, filter4(qs1 - f, lo, hi) + mid);
            put!(-2, filter4(ps1 + f, lo, hi) + mid);
        }
    } else {
        let log2 = if size == 1 || !flat2 { 3 } else { 4 };
        let n = (1i32 << (log2 - 1)) - 1;
        // The flat filter is a moving average of the same 2n+1 samples: build
        // one prefix sum over the clamped reach instead of re-reading and
        // re-adding the window for every output sample.
        let vals = [
            p7, p6, p5, p4, p3, p2, p1, p0, q0, q1, q2, q3, q4, q5, q6, q7,
        ];
        let base_off = -2 * n;
        let count = (4 * n) as usize;
        let mut ext = [0i32; 32];
        for (k, slot) in ext.iter_mut().enumerate().take(count) {
            let clamped = clip3(-(n + 1), n, base_off + k as i32);
            *slot = vals[(clamped + 8) as usize];
        }
        let mut pref = [0i32; 33];
        for k in 0..count {
            pref[k + 1] = pref[k] + ext[k];
        }
        for i in -n..n {
            let lo = i - n;
            let hi = i + n;
            let sum = pref[(hi - base_off + 1) as usize] - pref[(lo - base_off) as usize]
                + vals[(i + 8) as usize];
            put!(i, round2(sum, log2 as u32));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn filter_plane(
    plane: &mut [u16],
    stride: usize,
    pw: usize,
    ph: usize,
    sub_x: u8,
    sub_y: u8,
    chroma: bool,
    mi: &[crate::frame::Mi],
    mi_cols: usize,
    mi_rows: usize,
    cfg: &Cfg,
    depth: u8,
    max: i32,
    sb_col_start: usize,
    sb_col_end: usize,
    x_origin: usize,
) {
    let shift = if cfg.lf_sharp > 4 {
        2
    } else if cfg.lf_sharp > 0 {
        1
    } else {
        0
    };
    let sb_rows = mi_rows.div_ceil(8);
    for sb_row in 0..sb_rows {
        let row = sb_row * 8;
        for sb_col in sb_col_start..sb_col_end {
            let col = sb_col * 8;
            for pass in 0..2usize {
                let vert = pass == 0;
                let sub = if vert { sub_x } else { sub_y };
                let edge_len = if vert {
                    64usize >> sub_y
                } else {
                    64usize >> sub_x
                };
                let edge_count = 16usize >> sub;
                for edge in 0..edge_count {
                    // The clamped reach is constant along one edge line: the
                    // column for a vertical edge, the row for a horizontal one.
                    let mut v_idx = [0usize; 16];
                    let mut h_idx = [0usize; 16];
                    if vert {
                        let px = ((col * 8 + edge * (4 << sub_x)) >> sub_x) - x_origin;
                        for (k, slot) in v_idx.iter_mut().enumerate() {
                            let v = px as i32 + k as i32 - 8;
                            *slot = if v < 0 {
                                0
                            } else if v >= pw as i32 {
                                pw - 1
                            } else {
                                v as usize
                            };
                        }
                    } else {
                        let py = (row * 8 + edge * (4 << sub_y)) >> sub_y;
                        for (k, slot) in h_idx.iter_mut().enumerate() {
                            let v = py as i32 + k as i32 - 8;
                            *slot = if v < 0 {
                                0
                            } else if v >= ph as i32 {
                                ph - 1
                            } else {
                                v as usize
                            };
                        }
                    }
                    for i in 0..edge_len {
                        let (x, y) = if vert {
                            (col * 8 + edge * (4 << sub_x), row * 8 + (i << sub_y))
                        } else {
                            (col * 8 + (i << sub_x), row * 8 + edge * (4 << sub_y))
                        };
                        if x >= mi_cols * 8 || y >= mi_rows * 8 {
                            continue;
                        }
                        let loop_col = ((x >> 3) >> sub_x) << sub_x;
                        let loop_row = ((y >> 3) >> sub_y) << sub_y;
                        if loop_col >= mi_cols || loop_row >= mi_rows {
                            continue;
                        }
                        let m = mi[loop_row * mi_cols + loop_col];
                        let size = m.size;
                        let tx = if chroma {
                            let t = m.tx;
                            t - u8::from(
                                (sub_x == 1 && crate::block::bwh4(size)[0] * 2 == (1usize << t))
                                    || (sub_y == 1
                                        && crate::block::bwh4(size)[1] * 2 == (1usize << t)),
                            )
                        } else {
                            m.tx
                        };
                        let sb_size = if sub == 0 { size } else { size.min(6) };
                        let skip = m.skip != 0;
                        let intra = m.refs[0] <= 0;
                        let block_edge = if vert {
                            (x as usize).is_multiple_of(8 * crate::block::bwh4(sb_size)[0])
                        } else {
                            (y as usize).is_multiple_of(8 * crate::block::bwh4(sb_size)[1])
                        };
                        let tx_edge = if !vert
                            && sub_x == 1
                            && mi_cols % 2 == 1
                            && edge % 2 == 1
                            && x + 8 >= mi_cols * 8
                        {
                            false
                        } else {
                            edge % (1usize << tx) == 0
                        };
                        let on_screen = !(x >= mi_cols * 8
                            || y >= mi_rows * 8
                            || (vert && x == 0)
                            || (!vert && y == 0));
                        let apply = on_screen && (block_edge || (tx_edge && (intra || !skip)));
                        if !apply {
                            continue;
                        }
                        let is32_edge = edge.is_multiple_of(8);
                        let base = if tx == 0 && is32_edge { 1 } else { tx.min(2) };
                        let mut filter_size = base;
                        if base == 2
                            && ((vert && sub_x == 1 && (x >> 3) == mi_cols - 1)
                                || (!vert && sub_y == 1 && (y >> 3) == mi_rows - 1))
                        {
                            filter_size = 1;
                        }
                        let seg = m.seg as usize;
                        let ref_idx = if intra { 0 } else { m.refs[0] as usize };
                        let mode_type = usize::from(!intra && m.mode != 12);
                        let lvl = cfg.lflvl[seg][ref_idx.min(3)][mode_type] as i32;
                        if lvl <= 0 {
                            continue;
                        }
                        let limit = if cfg.lf_sharp > 0 {
                            clip3(1, 9 - cfg.lf_sharp as i32, lvl >> shift)
                        } else {
                            (lvl >> shift).max(1)
                        };
                        let blimit = 2 * (lvl + 2) + limit;
                        let thresh = lvl >> 4;
                        let px = (x >> sub_x) - x_origin;
                        let py = y >> sub_y;
                        if vert {
                            filter_pixel::<true>(
                                plane,
                                stride,
                                &v_idx,
                                py as usize * stride,
                                limit,
                                blimit,
                                thresh,
                                filter_size,
                                depth,
                                max,
                            );
                        } else {
                            filter_pixel::<false>(
                                plane,
                                stride,
                                &h_idx,
                                px as usize,
                                limit,
                                blimit,
                                thresh,
                                filter_size,
                                depth,
                                max,
                            );
                        }
                    }
                }
            }
        }
    }
}

pub(crate) fn apply(frame: &mut Frame, cfg: &Cfg, threads: usize) -> Result<()> {
    if cfg.lf_level == 0 {
        return Ok(());
    }
    // Planes never interact, so they can be filtered concurrently. Edges of a
    // single plane do interact across superblock boundaries (measured: a
    // column-parallel version diverged), so the per-plane pass stays serial.
    let Frame {
        y,
        u,
        v,
        mi,
        mi_cols,
        mi_rows,
        stride,
        uv_stride,
        ss_x,
        ss_y,
        depth,
        max,
        ..
    } = frame;
    let (mi_cols, mi_rows, stride, uv_stride, ss_x, ss_y, depth, max) = (
        *mi_cols, *mi_rows, *stride, *uv_stride, *ss_x, *ss_y, *depth, *max,
    );
    let w = mi_cols * 8;
    let h = mi_rows * 8;
    let mi = mi.as_slice();
    let sb_cols = mi_cols.div_ceil(8);
    let (cw, ch) = (w >> ss_x, h >> ss_y);
    if threads <= 1 {
        filter_plane(
            y.as_mut_slice(),
            stride,
            w,
            h,
            0,
            0,
            false,
            mi,
            mi_cols,
            mi_rows,
            cfg,
            depth,
            max,
            0,
            sb_cols,
            0,
        );
        filter_plane(
            u.as_mut_slice(),
            uv_stride,
            cw,
            ch,
            ss_x,
            ss_y,
            true,
            mi,
            mi_cols,
            mi_rows,
            cfg,
            depth,
            max,
            0,
            sb_cols,
            0,
        );
        filter_plane(
            v.as_mut_slice(),
            uv_stride,
            cw,
            ch,
            ss_x,
            ss_y,
            true,
            mi,
            mi_cols,
            mi_rows,
            cfg,
            depth,
            max,
            0,
            sb_cols,
            0,
        );
        return Ok(());
    }
    std::thread::scope(|scope| {
        let yl = std::thread::Builder::new().spawn_scoped(scope, move || {
            filter_plane(
                y.as_mut_slice(),
                stride,
                w,
                h,
                0,
                0,
                false,
                mi,
                mi_cols,
                mi_rows,
                cfg,
                depth,
                max,
                0,
                sb_cols,
                0,
            );
        })?;
        let ul = std::thread::Builder::new().spawn_scoped(scope, move || {
            filter_plane(
                u.as_mut_slice(),
                uv_stride,
                cw,
                ch,
                ss_x,
                ss_y,
                true,
                mi,
                mi_cols,
                mi_rows,
                cfg,
                depth,
                max,
                0,
                sb_cols,
                0,
            );
        })?;
        filter_plane(
            v.as_mut_slice(),
            uv_stride,
            cw,
            ch,
            ss_x,
            ss_y,
            true,
            mi,
            mi_cols,
            mi_rows,
            cfg,
            depth,
            max,
            0,
            sb_cols,
            0,
        );
        yl.join()
            .map_err(|_| Error::Invalid("VP9 loop-filter worker panicked".into()))?;
        ul.join()
            .map_err(|_| Error::Invalid("VP9 loop-filter worker panicked".into()))?;
        Ok(())
    })
}
