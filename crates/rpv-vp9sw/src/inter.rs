//! VP9 inter prediction: motion compensation with or without reference scaling.
use crate::frame::{Frame, Mv, RefFrame};
use crate::subpel::SUBPEL;
use rpv_core::Result;

#[inline]
fn round2(x: i32, n: u32) -> i32 {
    (x + (1 << (n - 1))) >> n
}

#[inline]
fn scale_mv(v: i32, scale: i32) -> i32 {
    ((i64::from(v) * i64::from(scale)) >> 14) as i32
}

/// Unscaled motion compensation: the fractional phase is the same for every
/// sample of the block (step is 16), so the 8-tap kernel is hoisted out of the
/// inner loops and interior pixels skip the per-tap edge clamps.
#[allow(clippy::too_many_arguments)]
fn predict_fixed(
    rf: &RefFrame,
    plane: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    mv: Mv,
    filter: u8,
    out: &mut [u16],
    scratch: &mut [i32],
) -> Result<()> {
    let (sub_x, sub_y) = if plane == 0 {
        (0u8, 0u8)
    } else {
        (rf.ss_x, rf.ss_y)
    };
    let mx = 1i32 << (1 - sub_x);
    let my = 1i32 << (1 - sub_y);
    let start_x = ((x as i32) << 4) + mv.x * mx;
    let start_y = ((y as i32) << 4) + mv.y * my;
    let sub = &SUBPEL[usize::from(filter.min(3))];
    let rw = rf.pw(plane) as i32;
    let rh = rf.ph(plane) as i32;
    let last_x = rw - 1;
    let last_y = rh - 1;
    let max = rf.max;
    let base_x = start_x >> 4;
    let base_y = start_y >> 4;
    let phase_x = (start_x & 15) as usize;
    let phase_y = (start_y & 15) as usize;
    let max_sy = if phase_y == 0 {
        (base_y + h as i32 - 1).clamp(0, last_y) as usize
    } else {
        (base_y + h as i32 + 3).clamp(0, last_y) as usize
    };
    rf.wait_plane_row(plane, max_sy)?;
    let fx = &sub[phase_x];
    let (lo, hi) = if phase_x == 0 {
        (0usize, 0usize)
    } else {
        let lo = (3 - base_x).max(0).min(w as i32);
        let hi = (last_x - base_x - 3).min(w as i32).max(lo);
        (lo as usize, hi as usize)
    };
    if phase_y == 0 {
        // Integer vertical phase: only compute `h` rows and write straight to `out`.
        if phase_x == 0 {
            let all_inside = base_x >= 0 && base_x + (w as i32) <= rw;
            for r in 0..h {
                let sy = (base_y + r as i32).clamp(0, last_y) as usize;
                let row = rf.row(plane, sy);
                let dst = &mut out[r * w..r * w + w];
                if all_inside {
                    let bx = base_x as usize;
                    dst.copy_from_slice(&row[bx..bx + w]);
                } else {
                    for (c, d) in dst.iter_mut().enumerate() {
                        let sx = (base_x + c as i32).clamp(0, last_x) as usize;
                        *d = row[sx];
                    }
                }
            }
            return Ok(());
        }
        for r in 0..h {
            let sy = (base_y + r as i32).clamp(0, last_y) as usize;
            let row = rf.row(plane, sy);
            let dst = &mut out[r * w..r * w + w];
            for (c, d) in dst[..lo].iter_mut().enumerate() {
                let p = base_x + c as i32;
                let mut sum = 0i32;
                for (t, &fv) in fx.iter().enumerate() {
                    let sx = (p + t as i32 - 3).clamp(0, last_x) as usize;
                    sum += i32::from(fv) * i32::from(row[sx]);
                }
                *d = round2(sum, 7).clamp(0, max) as u16;
            }
            if hi > lo {
                let sx0 = (base_x + lo as i32 - 3) as usize;
                crate::simd::mc_filter_h_u16(
                    &row[sx0..sx0 + (hi - lo) + 7],
                    &mut dst[lo..hi],
                    fx,
                    max,
                );
            }
            for c in hi..w {
                let p = base_x + c as i32;
                let mut sum = 0i32;
                for (t, &fv) in fx.iter().enumerate() {
                    let sx = (p + t as i32 - 3).clamp(0, last_x) as usize;
                    sum += i32::from(fv) * i32::from(row[sx]);
                }
                dst[c] = round2(sum, 7).clamp(0, max) as u16;
            }
        }
        return Ok(());
    }
    let rows = h + 7;
    for r in 0..rows {
        let sy = (base_y + r as i32 - 3).clamp(0, last_y) as usize;
        let row = rf.row(plane, sy);
        let dst = &mut scratch[r * w..r * w + w];
        if phase_x == 0 {
            // Integer horizontal phase: the 8-tap kernel is a delta.
            if base_x >= 0 && base_x + (w as i32) <= rw {
                let bx = base_x as usize;
                for (d, &s) in dst.iter_mut().zip(&row[bx..bx + w]) {
                    *d = i32::from(s);
                }
            } else {
                for (c, d) in dst.iter_mut().enumerate() {
                    let sx = (base_x + c as i32).clamp(0, last_x) as usize;
                    *d = i32::from(row[sx]);
                }
            }
            continue;
        }
        for (c, d) in dst[..lo].iter_mut().enumerate() {
            let p = base_x + c as i32;
            let mut sum = 0i32;
            for (t, &fv) in fx.iter().enumerate() {
                let sx = (p + t as i32 - 3).clamp(0, last_x) as usize;
                sum += i32::from(fv) * i32::from(row[sx]);
            }
            *d = round2(sum, 7).clamp(0, max);
        }
        if hi > lo {
            let sx0 = (base_x + lo as i32 - 3) as usize;
            crate::simd::mc_filter_h(&row[sx0..sx0 + (hi - lo) + 7], &mut dst[lo..hi], fx, max);
        }
        for c in hi..w {
            let p = base_x + c as i32;
            let mut sum = 0i32;
            for (t, &fv) in fx.iter().enumerate() {
                let sx = (p + t as i32 - 3).clamp(0, last_x) as usize;
                sum += i32::from(fv) * i32::from(row[sx]);
            }
            dst[c] = round2(sum, 7).clamp(0, max);
        }
    }
    let fy = &sub[phase_y];
    crate::simd::mc_filter_v(scratch, w, h, fy, out, max);
    Ok(())
}

/// Computes one reference prediction into `out` (`w * h` samples).
#[allow(clippy::too_many_arguments)]
pub(crate) fn predict(
    rf: &RefFrame,
    plane: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    mv: Mv,
    filter: u8,
    scaled: bool,
    scale: [i32; 2],
    _step: [i32; 2],
    out: &mut [u16],
    scratch: &mut [i32],
    cur_mi: [usize; 2],
) -> Result<()> {
    let (sub_x, sub_y) = if plane == 0 {
        (0u8, 0u8)
    } else {
        (rf.ss_x, rf.ss_y)
    };
    if !scaled {
        return predict_fixed(rf, plane, x, y, w, h, mv, filter, out, scratch);
    }
    let (start_x, start_y, step_x, step_y);
    if !scaled {
        let mx = 1i32 << (1 - sub_x);
        let my = 1i32 << (1 - sub_y);
        start_x = ((x as i32) << 4) + mv.x * mx;
        start_y = ((y as i32) << 4) + mv.y * my;
        step_x = 16;
        step_y = 16;
    } else if plane == 0 {
        let mx = mv.x.clamp(
            -((x as i32 + w as i32 + 4) * 8),
            (cur_mi[0] as i32 * 8 - x as i32 + 3) * 8,
        );
        let my = mv.y.clamp(
            -((y as i32 + h as i32 + 4) * 8),
            (cur_mi[1] as i32 * 8 - y as i32 + 3) * 8,
        );
        start_x = scale_mv(mx * 2, scale[0]) + scale_mv((x as i32) * 16, scale[0]);
        start_y = scale_mv(my * 2, scale[1]) + scale_mv((y as i32) * 16, scale[1]);
        step_x = (16 * scale[0]) >> 14;
        step_y = (16 * scale[1]) >> 14;
    } else {
        // libvpx scales the two chroma axes differently depending on the
        // subsampling (see FFmpeg's mc_chroma_scaled).
        if sub_x == 1 {
            let mx = mv.x.clamp(
                -((x as i32 + w as i32 + 4) * 16),
                (cur_mi[0] as i32 * 4 - x as i32 + 3) * 16,
            );
            start_x = scale_mv(mx, scale[0])
                + (scale_mv((x as i32) * 16, scale[0]) & !15)
                + (scale_mv((x as i32) * 32, scale[0]) & 15);
        } else {
            let mx = mv.x.clamp(
                -((x as i32 + w as i32 + 4) * 8),
                (cur_mi[0] as i32 * 8 - x as i32 + 3) * 8,
            );
            start_x = scale_mv(mx * 2, scale[0]) + scale_mv((x as i32) * 16, scale[0]);
        }
        if sub_y == 1 {
            let my = mv.y.clamp(
                -((y as i32 + h as i32 + 4) * 16),
                (cur_mi[1] as i32 * 4 - y as i32 + 3) * 16,
            );
            start_y = scale_mv(my, scale[1])
                + (scale_mv((y as i32) * 16, scale[1]) & !15)
                + (scale_mv((y as i32) * 32, scale[1]) & 15);
        } else {
            let my = mv.y.clamp(
                -((y as i32 + h as i32 + 4) * 8),
                (cur_mi[1] as i32 * 8 - y as i32 + 3) * 8,
            );
            start_y = scale_mv(my * 2, scale[1]) + scale_mv((y as i32) * 16, scale[1]);
        }
        step_x = (16 * scale[0]) >> 14;
        step_y = (16 * scale[1]) >> 14;
    }
    let sub = &SUBPEL[usize::from(filter.min(3))];
    let rw = rf.pw(plane) as i32;
    let rh = rf.ph(plane) as i32;
    let last_x = rw - 1;
    let last_y = rh - 1;
    let max = rf.max;
    let rows = ((((h as i32 - 1) * step_y + 15) >> 4) + 8) as usize;
    let base_y = start_y >> 4;
    let max_sy = (base_y + rows as i32 - 4).clamp(0, last_y) as usize;
    rf.wait_plane_row(plane, max_sy)?;
    for r in 0..rows {
        let sy = (base_y + r as i32 - 3).clamp(0, last_y) as usize;
        let row = rf.row(plane, sy);
        for c in 0..w {
            let p = start_x + step_x * c as i32;
            let f = &sub[(p & 15) as usize];
            let mut s = 0i32;
            for t in 0..8 {
                let sx = ((p >> 4) + t as i32 - 3).clamp(0, last_x) as usize;
                s += i32::from(f[t]) * i32::from(row[sx]);
            }
            scratch[r * w + c] = round2(s, 7).clamp(0, max);
        }
    }
    for r in 0..h {
        let p = (start_y & 15) + step_y * r as i32;
        for c in 0..w {
            let f = &sub[(p & 15) as usize];
            let mut s = 0i32;
            for t in 0..8 {
                s += i32::from(f[t]) * scratch[((p >> 4) + t as i32) as usize * w + c];
            }
            out[r * w + c] = round2(s, 7).clamp(0, max) as u16;
        }
    }
    Ok(())
}

pub(crate) fn put(
    frame: &mut Frame,
    plane: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    src: &[u16],
) {
    // Write the coded (padded) extent: blocks at the frame edge overhang the
    // visible size, and the loop filter reads those padding samples.
    let (pw, ph) = if plane == 0 {
        (frame.mi_cols * 8, frame.mi_rows * 8)
    } else {
        (
            (frame.mi_cols * 8) >> frame.ss_x,
            (frame.mi_rows * 8) >> frame.ss_y,
        )
    };
    if x >= pw || y >= ph {
        return;
    }
    // `src` is laid out with the *unclipped* block width.
    let src_w = w;
    let w = w.min(pw - x);
    let h = h.min(ph - y);
    let stride = frame.pstride(plane);
    let dst = frame.plane_mut(plane);
    for r in 0..h {
        dst[(y + r) * stride + x..(y + r) * stride + x + w]
            .copy_from_slice(&src[r * src_w..r * src_w + w]);
    }
}

pub(crate) fn average(dst: &mut [u16], other: &[u16], len: usize) {
    crate::simd::average(dst, other, len);
}
