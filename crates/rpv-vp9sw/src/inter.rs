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
