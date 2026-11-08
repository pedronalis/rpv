//! VP9 inter prediction: motion compensation with or without reference scaling.
use crate::frame::{Frame, Mv};
use crate::subpel::SUBPEL;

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
    rf: &Frame,
    plane: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    mv: Mv,
    filter: u8,
    out: &mut [u16],
    scratch: &mut [i32],
) {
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
    let stride = rf.pstride(plane);
    let src = rf.plane(plane);
    let max = rf.max;
    let base_x = start_x >> 4;
    let base_y = start_y >> 4;
    let rows = h + 7;
    let phase_x = (start_x & 15) as usize;
    let phase_y = (start_y & 15) as usize;
    let fx = &sub[phase_x];
    let (lo, hi) = if phase_x == 0 {
        (0usize, 0usize)
    } else {
        let lo = (3 - base_x).max(0).min(w as i32);
        let hi = (last_x - base_x - 3).min(w as i32).max(lo);
        (lo as usize, hi as usize)
    };
    for r in 0..rows {
        let sy = (base_y + r as i32 - 3).clamp(0, last_y) as usize;
        let row = &src[sy * stride..];
        let dst = &mut scratch[r * w..r * w + w];
        if phase_x == 0 {
            // Integer horizontal phase: the 8-tap kernel is a delta.
            for c in 0..w {
                let sx = (base_x + c as i32).clamp(0, last_x) as usize;
                dst[c] = i32::from(row[sx]);
            }
            continue;
        }
        for c in 0..lo {
            let p = base_x + c as i32;
            let mut sum = 0i32;
            for (t, &fv) in fx.iter().enumerate() {
                let sx = (p + t as i32 - 3).clamp(0, last_x) as usize;
                sum += i32::from(fv) * i32::from(row[sx]);
            }
            dst[c] = round2(sum, 7).clamp(0, max);
        }
        for c in lo..hi {
            let sx = (base_x + c as i32 - 3) as usize;
            let s = &row[sx..sx + 8];
            let mut sum = 0i32;
            for (t, &fv) in fx.iter().enumerate() {
                sum += i32::from(fv) * i32::from(s[t]);
            }
            dst[c] = round2(sum, 7).clamp(0, max);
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
    if phase_y == 0 {
        // Integer vertical phase: take the centre tap of the horizontal pass.
        for r in 0..h {
            let src = &scratch[(r + 3) * w..(r + 3) * w + w];
            let dst = &mut out[r * w..r * w + w];
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = s as u16;
            }
        }
        return;
    }
    // Accumulate one output row at a time so the inner loop walks contiguous
    // rows: the previous per-column gather could not vectorize.
    let mut acc = [0i32; 64];
    for r in 0..h {
        acc[..w].fill(0);
        for (t, &fv) in fy.iter().enumerate() {
            let fv = i32::from(fv);
            if fv == 0 {
                continue;
            }
            let rt = &scratch[(r + t) * w..(r + t) * w + w];
            for c in 0..w {
                acc[c] += fv * rt[c];
            }
        }
        for c in 0..w {
            out[r * w + c] = round2(acc[c], 7).clamp(0, max) as u16;
        }
    }
}

/// Computes one reference prediction into `out` (`w * h` samples).
#[allow(clippy::too_many_arguments)]
pub(crate) fn predict(
    rf: &Frame,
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
) {
    let (sub_x, sub_y) = if plane == 0 {
        (0u8, 0u8)
    } else {
        (rf.ss_x, rf.ss_y)
    };
    if !scaled {
        predict_fixed(rf, plane, x, y, w, h, mv, filter, out, scratch);
        return;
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
    let stride = rf.pstride(plane);
    let src = rf.plane(plane);
    let max = rf.max;
    let rows = ((((h as i32 - 1) * step_y + 15) >> 4) + 8) as usize;
    let base_y = start_y >> 4;
    for r in 0..rows {
        let sy = (base_y + r as i32 - 3).clamp(0, last_y) as usize;
        for c in 0..w {
            let p = start_x + step_x * c as i32;
            let f = &sub[(p & 15) as usize];
            let mut s = 0i32;
            for t in 0..8 {
                let sx = ((p >> 4) + t as i32 - 3).clamp(0, last_x) as usize;
                s += i32::from(f[t]) * i32::from(src[sy * stride + sx]);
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
    for i in 0..len {
        dst[i] = ((i32::from(dst[i]) + i32::from(other[i]) + 1) >> 1) as u16;
    }
}
