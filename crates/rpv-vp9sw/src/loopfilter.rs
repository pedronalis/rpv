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

/// Prefix sums of the mirrored window for the flat filter. `N` is a
/// compile-time constant, so the boundary clamps fold into constant indices
/// and the loops unroll.
#[inline(always)]
fn flat_sums<const N: i32>(vals: &[i32; 16], out: &mut [i32; 14]) {
    let base_off = -2 * N;
    let count = (4 * N) as usize;
    let mut pref = [0i32; 29];
    let mut acc = 0i32;
    for k in 0..count {
        let clamped = clip3(-(N + 1), N, base_off + k as i32);
        acc += vals[(clamped + 8) as usize];
        pref[k + 1] = acc;
    }
    for i in -N..N {
        let lo_i = i - N;
        let hi_i = i + N;
        out[(i + N) as usize] = pref[(hi_i - base_off + 1) as usize]
            - pref[(lo_i - base_off) as usize]
            + vals[(i + 8) as usize];
    }
}

/// Filters one edge pixel. `VERT` selects the sample direction: vertical
/// edges read across columns in one row, horizontal edges across rows in one
/// column. `idx` holds the clamped coordinates for the whole 8-tap reach,
/// computed once per edge instead of once per pixel. `SIZE` and `SHIFT` are
/// compile-time so the size branches vanish and the flat filter unrolls.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn filter_pixel<const VERT: bool, const SIZE: u8, const SHIFT: u8>(
    plane: &mut [u16],
    stride: usize,
    idx: &[usize; 16],
    base: usize,
    limit: i32,
    blimit: i32,
    thresh: i32,
    max: i32,
) {
    let lo = -(1i32 << (7 + SHIFT));
    let hi = (1i32 << (7 + SHIFT)) - 1;
    let mid = 0x80 << SHIFT;
    let flat_thresh = 1i32 << SHIFT;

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
    if SIZE >= 1 {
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
    if SIZE >= 2 {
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
    if SIZE == 0 || !flat {
        let ps1 = p1 - mid;
        let ps0 = p0 - mid;
        let qs0 = q0 - mid;
        let qs1 = q1 - mid;
        let mut f = if hev { clip3(lo, hi, ps1 - qs1) } else { 0 };
        f = clip3(lo, hi, f + 3 * (qs0 - ps0));
        let f1 = clip3(lo, hi, f + 4) >> 3;
        let f2 = clip3(lo, hi, f + 3) >> 3;
        put!(0, clip3(lo, hi, qs0 - f1) + mid);
        put!(-1, clip3(lo, hi, ps0 + f2) + mid);
        if !hev {
            let f = round2(f1, 1);
            put!(1, clip3(lo, hi, qs1 - f) + mid);
            put!(-2, clip3(lo, hi, ps1 + f) + mid);
        }
    } else {
        let log2 = if SIZE == 1 || !flat2 { 3 } else { 4 };
        let n = (1i32 << (log2 - 1)) - 1;
        let vals = [
            p7, p6, p5, p4, p3, p2, p1, p0, q0, q1, q2, q3, q4, q5, q6, q7,
        ];
        let mut sums = [0i32; 14];
        if log2 == 4 {
            flat_sums::<7>(&vals, &mut sums);
        } else {
            flat_sums::<3>(&vals, &mut sums);
        }
        for k in 0..(2 * n) {
            put!(k - n, round2(sums[k as usize], log2 as u32));
        }
    }
}

/// Scalar fallback for one column of horizontal-edge filtering (used for AVX2 tail).
#[allow(clippy::too_many_arguments)]
pub(crate) fn filter_pixel_scalar(
    plane: &mut [u16],
    stride: usize,
    idx: &[usize; 16],
    base: usize,
    size: u8,
    shift: u8,
    limit: i32,
    blimit: i32,
    thresh: i32,
    max: i32,
) {
    match (size, shift) {
        (0, 0) => filter_pixel::<false, 0, 0>(plane, stride, idx, base, limit, blimit, thresh, max),
        (0, 2) => filter_pixel::<false, 0, 2>(plane, stride, idx, base, limit, blimit, thresh, max),
        (0, _) => filter_pixel::<false, 0, 4>(plane, stride, idx, base, limit, blimit, thresh, max),
        (1, 0) => filter_pixel::<false, 1, 0>(plane, stride, idx, base, limit, blimit, thresh, max),
        (1, 2) => filter_pixel::<false, 1, 2>(plane, stride, idx, base, limit, blimit, thresh, max),
        (1, _) => filter_pixel::<false, 1, 4>(plane, stride, idx, base, limit, blimit, thresh, max),
        (_, 0) => filter_pixel::<false, 2, 0>(plane, stride, idx, base, limit, blimit, thresh, max),
        (_, 2) => filter_pixel::<false, 2, 2>(plane, stride, idx, base, limit, blimit, thresh, max),
        (_, _) => filter_pixel::<false, 2, 4>(plane, stride, idx, base, limit, blimit, thresh, max),
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn filter_run<const VERT: bool, const SIZE: u8, const SHIFT: u8>(
    plane: &mut [u16],
    stride: usize,
    idx: &[usize; 16],
    base: usize,
    count: usize,
    step: usize,
    limit: i32,
    blimit: i32,
    thresh: i32,
    max: i32,
) {
    if !VERT
        && crate::simd::filter_h_batch(
            plane, stride, idx, base, count, SIZE, SHIFT, limit, blimit, thresh, max,
        )
    {
        return;
    }
    for k in 0..count {
        filter_pixel::<VERT, SIZE, SHIFT>(
            plane,
            stride,
            idx,
            base + k * step,
            limit,
            blimit,
            thresh,
            max,
        );
    }
}

macro_rules! dispatch_size {
    ($size:expr, $vert:expr, $shift:expr, $plane:expr, $stride:expr, $idx:expr, $base:expr, $count:expr, $step:expr, $limit:expr, $blimit:expr, $thresh:expr, $max:expr) => {
        match ($size, $vert, $shift) {
            (0, false, 0) => filter_run::<false, 0, 0>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (0, false, 2) => filter_run::<false, 0, 2>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (0, false, 4) => filter_run::<false, 0, 4>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (0, true, 0) => filter_run::<true, 0, 0>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (0, true, 2) => filter_run::<true, 0, 2>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (0, true, 4) => filter_run::<true, 0, 4>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (1, false, 0) => filter_run::<false, 1, 0>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (1, false, 2) => filter_run::<false, 1, 2>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (1, false, 4) => filter_run::<false, 1, 4>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (1, true, 0) => filter_run::<true, 1, 0>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (1, true, 2) => filter_run::<true, 1, 2>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (1, true, 4) => filter_run::<true, 1, 4>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (_, false, 0) => filter_run::<false, 2, 0>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (_, false, 2) => filter_run::<false, 2, 2>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (_, false, 4) => filter_run::<false, 2, 4>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (_, true, 0) => filter_run::<true, 2, 0>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (_, true, 2) => filter_run::<true, 2, 2>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            (_, true, 4) => filter_run::<true, 2, 4>(
                $plane, $stride, $idx, $base, $count, $step, $limit, $blimit, $thresh, $max,
            ),
            _ => unreachable!(),
        }
    };
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn cell_filter_params(
    x: usize,
    y: usize,
    vert: bool,
    edge: usize,
    sub: u8,
    sub_x: u8,
    sub_y: u8,
    chroma: bool,
    mi: &[crate::frame::Mi],
    mi_cols: usize,
    mi_rows: usize,
    cfg: &Cfg,
) -> Option<(u8, i32, bool)> {
    if x >= mi_cols * 8 || y >= mi_rows * 8 {
        return None;
    }
    let loop_col = ((x >> 3) >> sub_x) << sub_x;
    let loop_row = ((y >> 3) >> sub_y) << sub_y;
    if loop_col >= mi_cols || loop_row >= mi_rows {
        return None;
    }
    let m = mi[loop_row * mi_cols + loop_col];
    let size = m.size;
    let tx = if chroma {
        let t = m.tx;
        t - u8::from(
            (sub_x == 1 && crate::block::bwh4(size)[0] * 2 == (1usize << t))
                || (sub_y == 1 && crate::block::bwh4(size)[1] * 2 == (1usize << t)),
        )
    } else {
        m.tx
    };
    let sb_size = if sub == 0 { size } else { size.min(6) };
    let skip = m.skip != 0;
    let intra = m.refs[0] <= 0;
    let block_edge = if vert {
        x.is_multiple_of(8 * crate::block::bwh4(sb_size)[0])
    } else {
        y.is_multiple_of(8 * crate::block::bwh4(sb_size)[1])
    };
    let tx_edge_special =
        !vert && sub_x == 1 && mi_cols % 2 == 1 && edge % 2 == 1 && x + 8 >= mi_cols * 8;
    let tx_edge = if tx_edge_special {
        false
    } else {
        edge.is_multiple_of(1usize << tx)
    };
    let on_screen =
        !(x >= mi_cols * 8 || y >= mi_rows * 8 || (vert && x == 0) || (!vert && y == 0));
    let apply_all = on_screen && tx_edge && (intra || !skip);
    let apply_first = on_screen && block_edge;
    if !apply_all && !apply_first {
        return None;
    }
    let is32_edge = edge.is_multiple_of(8);
    let base_size = if tx == 0 && is32_edge { 1 } else { tx.min(2) };
    let mut filter_size = base_size;
    if base_size == 2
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
        return None;
    }
    Some((filter_size, lvl, tx_edge_special))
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
    sb_row_start: usize,
    sb_row_end: usize,
) {
    let shift = if cfg.lf_sharp > 4 {
        2
    } else if cfg.lf_sharp > 0 {
        1
    } else {
        0
    };
    let depth_shift = depth - 8;
    for sb_row in sb_row_start..sb_row_end {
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
                    let mut i = 0usize;
                    while i < edge_len {
                        let (x, y) = if vert {
                            (col * 8 + edge * (4 << sub_x), row * 8 + (i << sub_y))
                        } else {
                            (col * 8 + (i << sub_x), row * 8 + edge * (4 << sub_y))
                        };
                        // Pixels inside one 8x8 mode-info cell share every
                        // threshold; run them as one fixed-size batch.
                        let v_coord = if vert { y } else { x };
                        let sub_v = if vert { sub_y } else { sub_x };
                        let mut run = ((8 - (v_coord & 7)) >> sub_v).max(1);
                        run = run.min(edge_len - i);
                        let Some((filter_size, lvl, tx_edge_special)) = cell_filter_params(
                            x, y, vert, edge, sub, sub_x, sub_y, chroma, mi, mi_cols, mi_rows, cfg,
                        ) else {
                            i += run;
                            continue;
                        };
                        if tx_edge_special {
                            run = 1;
                        }
                        let mut count = run;
                        if !vert && !tx_edge_special {
                            let cell_step = (8usize >> sub_x).max(1);
                            while i + count < edge_len {
                                let nx = col * 8 + ((i + count) << sub_x);
                                let Some((n_size, n_lvl, n_special)) = cell_filter_params(
                                    nx, y, false, edge, sub, sub_x, sub_y, chroma, mi, mi_cols,
                                    mi_rows, cfg,
                                ) else {
                                    break;
                                };
                                if n_special || n_size != filter_size || n_lvl != lvl {
                                    break;
                                }
                                count += cell_step.min(edge_len - (i + count));
                            }
                        }
                        let limit8 = if cfg.lf_sharp > 0 {
                            clip3(1, 9 - cfg.lf_sharp as i32, lvl >> shift)
                        } else {
                            (lvl >> shift).max(1)
                        };
                        let blimit8 = 2 * (lvl + 2) + limit8;
                        let thresh8 = lvl >> 4;
                        let scale = 1i32 << depth_shift;
                        let (limit, blimit, thresh) =
                            (limit8 * scale, blimit8 * scale, thresh8 * scale);
                        let px = (x >> sub_x) - x_origin;
                        let py = y >> sub_y;
                        if vert {
                            dispatch_size!(
                                filter_size,
                                true,
                                depth_shift,
                                plane,
                                stride,
                                &v_idx,
                                py as usize * stride,
                                count,
                                stride,
                                limit,
                                blimit,
                                thresh,
                                max
                            );
                        } else {
                            dispatch_size!(
                                filter_size,
                                false,
                                depth_shift,
                                plane,
                                stride,
                                &h_idx,
                                px as usize,
                                count,
                                1,
                                limit,
                                blimit,
                                thresh,
                                max
                            );
                        }
                        i += count;
                    }
                }
            }
        }
    }
}

/// Applies the loop filter to one superblock row. Called by the pipeline
/// thread while the decoder reconstructs the next row.
pub(crate) fn apply_row(
    frame: &mut Frame,
    cfg: &Cfg,
    sb_row: usize,
    pool: Option<&rpv_core::pool::WorkerPool>,
) -> Result<()> {
    if cfg.lf_level == 0 {
        return Ok(());
    }
    let (mi_cols, mi_rows, stride, uv_stride, ss_x, ss_y, depth, max) = (
        frame.mi_cols,
        frame.mi_rows,
        frame.stride,
        frame.uv_stride,
        frame.ss_x,
        frame.ss_y,
        frame.depth,
        frame.max,
    );
    let w = mi_cols * 8;
    let h = mi_rows * 8;
    let sb_cols = mi_cols.div_ceil(8);
    let (cw, ch) = (w >> ss_x, h >> ss_y);
    if let Some(pool) = pool {
        let mut u_buf = std::mem::take(&mut frame.u);
        let mut v_buf = std::mem::take(&mut frame.v);
        let mi_u = std::sync::Arc::clone(&frame.mi);
        let mi_v = std::sync::Arc::clone(&frame.mi);
        let cfg_u = cfg.clone();
        let cfg_v = cfg.clone();
        let ul = pool.submit(move || {
            filter_plane(
                u_buf.as_mut_slice(),
                uv_stride,
                cw,
                ch,
                ss_x,
                ss_y,
                true,
                mi_u.as_slice(),
                mi_cols,
                mi_rows,
                &cfg_u,
                depth,
                max,
                0,
                sb_cols,
                0,
                sb_row,
                sb_row + 1,
            );
            u_buf
        });
        let vl = pool.submit(move || {
            filter_plane(
                v_buf.as_mut_slice(),
                uv_stride,
                cw,
                ch,
                ss_x,
                ss_y,
                true,
                mi_v.as_slice(),
                mi_cols,
                mi_rows,
                &cfg_v,
                depth,
                max,
                0,
                sb_cols,
                0,
                sb_row,
                sb_row + 1,
            );
            v_buf
        });
        filter_plane(
            frame.y.as_mut_slice(),
            stride,
            w,
            h,
            0,
            0,
            false,
            frame.mi.as_slice(),
            mi_cols,
            mi_rows,
            cfg,
            depth,
            max,
            0,
            sb_cols,
            0,
            sb_row,
            sb_row + 1,
        );
        let u_res = ul.join();
        let v_res = vl.join();
        frame.u = u_res.map_err(|e| Error::Invalid(format!("VP9 loop-filter: {e}")))?;
        frame.v = v_res.map_err(|e| Error::Invalid(format!("VP9 loop-filter: {e}")))?;
        return Ok(());
    }
    let mi = frame.mi.as_slice();
    filter_plane(
        frame.y.as_mut_slice(),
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
        sb_row,
        sb_row + 1,
    );
    filter_plane(
        frame.u.as_mut_slice(),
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
        sb_row,
        sb_row + 1,
    );
    filter_plane(
        frame.v.as_mut_slice(),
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
        sb_row,
        sb_row + 1,
    );
    Ok(())
}

pub(crate) fn apply(
    frame: &mut Frame,
    cfg: &Cfg,
    threads: usize,
    pool: Option<&rpv_core::pool::WorkerPool>,
) -> Result<()> {
    if cfg.lf_level == 0 {
        return Ok(());
    }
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
    let sb_rows = mi_rows.div_ceil(8);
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
            0,
            sb_rows,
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
            0,
            sb_rows,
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
            0,
            sb_rows,
        );
        return Ok(());
    }
    if let Some(pool) = pool {
        let mut y_buf = std::mem::take(&mut frame.y);
        let mut u_buf = std::mem::take(&mut frame.u);
        let mi_y = std::sync::Arc::clone(&frame.mi);
        let mi_u = std::sync::Arc::clone(&frame.mi);
        let cfg_y = cfg.clone();
        let cfg_u = cfg.clone();
        let yl = pool.submit(move || {
            filter_plane(
                y_buf.as_mut_slice(),
                stride,
                w,
                h,
                0,
                0,
                false,
                mi_y.as_slice(),
                mi_cols,
                mi_rows,
                &cfg_y,
                depth,
                max,
                0,
                sb_cols,
                0,
                0,
                sb_rows,
            );
            y_buf
        });
        let ul = pool.submit(move || {
            filter_plane(
                u_buf.as_mut_slice(),
                uv_stride,
                cw,
                ch,
                ss_x,
                ss_y,
                true,
                mi_u.as_slice(),
                mi_cols,
                mi_rows,
                &cfg_u,
                depth,
                max,
                0,
                sb_cols,
                0,
                0,
                sb_rows,
            );
            u_buf
        });
        filter_plane(
            frame.v.as_mut_slice(),
            uv_stride,
            cw,
            ch,
            ss_x,
            ss_y,
            true,
            frame.mi.as_slice(),
            mi_cols,
            mi_rows,
            cfg,
            depth,
            max,
            0,
            sb_cols,
            0,
            0,
            sb_rows,
        );
        let y_res = yl.join();
        let u_res = ul.join();
        frame.y = y_res.map_err(|e| Error::Invalid(format!("VP9 loop-filter: {e}")))?;
        frame.u = u_res.map_err(|e| Error::Invalid(format!("VP9 loop-filter: {e}")))?;
        return Ok(());
    }
    let mi = frame.mi.as_slice();
    filter_plane(
        frame.y.as_mut_slice(),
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
        0,
        sb_rows,
    );
    filter_plane(
        frame.u.as_mut_slice(),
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
        0,
        sb_rows,
    );
    filter_plane(
        frame.v.as_mut_slice(),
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
        0,
        sb_rows,
    );
    Ok(())
}
