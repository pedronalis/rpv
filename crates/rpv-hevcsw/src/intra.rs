//! Intra prediction (planar, DC and the 33 angular modes).
#![allow(clippy::needless_range_loop)]

const ANG: [i32; 9] = [0, 2, 5, 9, 13, 17, 21, 26, 32];
const INV_ANG: [i32; 9] = [0, 4096, 1638, 910, 630, 482, 390, 315, 256];
const FILTER_SIZE: [i32; 5] = [10, 7, 1, 0, 10];

pub struct Refs {
    /// top-left followed by `2*w` top samples (`2*w + 1 <= 65`).
    pub above: [i32; 65],
    /// top-left followed by `2*h` left samples (`2*h + 1 <= 65`).
    pub left: [i32; 65],
}

pub fn filter_refs_in_place(
    r: &mut Refs,
    w: usize,
    h: usize,
    is_luma: bool,
    strong: bool,
    bit_depth: u8,
) {
    let width2 = 2 * w;
    let height2 = 2 * h;
    let use_strong = if is_luma && strong && w == 32 && h == 32 {
        let threshold = 1 << (bit_depth - 5);
        let bottom_left = r.left[height2];
        let top_left = r.above[0];
        let top_right = r.above[width2];
        let bilinear_left = ((bottom_left + top_left) - 2 * r.left[h]).abs() < threshold;
        let bilinear_above = ((top_left + top_right) - 2 * r.above[w]).abs() < threshold;
        bilinear_left && bilinear_above
    } else {
        false
    };
    if use_strong {
        let shift_h = h.trailing_zeros() + 1;
        let shift_w = w.trailing_zeros() + 1;
        let bottom_left = r.left[height2];
        let top_left = r.above[0];
        let top_right = r.above[width2];
        for i in 1..height2 {
            r.left[i] = ((i as i32) * bottom_left + ((height2 - i) as i32) * top_left + h as i32)
                >> shift_h;
        }
        for i in 1..width2 {
            r.above[i] =
                (((width2 - i) as i32) * top_left + (i as i32) * top_right + w as i32) >> shift_w;
        }
    } else {
        let mut src_above = [0i32; 65];
        let mut src_left = [0i32; 65];
        src_above[..=width2].copy_from_slice(&r.above[..=width2]);
        src_left[..=height2].copy_from_slice(&r.left[..=height2]);
        for i in 1..height2 {
            r.left[i] = (src_left[i + 1] + 2 * src_left[i] + src_left[i - 1] + 2) >> 2;
        }
        r.left[0] = (src_left[1] + 2 * src_left[0] + src_above[1] + 2) >> 2;
        for i in 1..width2 {
            r.above[i] = (src_above[i + 1] + 2 * src_above[i] + src_above[i - 1] + 2) >> 2;
        }
        r.above[0] = r.left[0];
    }
}

pub fn wants_filter(
    mode: u8,
    w: usize,
    _h: usize,
    is_luma: bool,
    smoothing_disabled: bool,
) -> bool {
    if !is_luma || smoothing_disabled {
        return false;
    }
    if mode == 1 {
        return false;
    }
    let diff = (i32::from(mode) - 10)
        .abs()
        .min((i32::from(mode) - 26).abs());
    let idx = (w.trailing_zeros() - 2) as usize;
    diff > FILTER_SIZE[idx.min(4)]
}

fn dc_value(r: &Refs, w: usize, h: usize) -> i32 {
    let mut sum = 0i32;
    for i in 0..w {
        sum += r.above[i + 1];
    }
    for i in 0..h {
        sum += r.left[i + 1];
    }
    (sum + w as i32) / (w + h) as i32
}

pub fn predict_into(
    r: &Refs,
    w: usize,
    h: usize,
    mode: u8,
    is_luma: bool,
    _strong: bool,
    max: i32,
    out: &mut [i32],
) {
    let out = &mut out[..w * h];
    if mode == 0 {
        let bottom_left = r.left[h + 1];
        let top_right = r.above[w + 1];
        let shift_h = w.trailing_zeros();
        let shift_v = h.trailing_zeros();
        let mut left_col = [0i32; 65];
        let mut top_row = [0i32; 65];
        let mut bottom_row = [0i32; 64];
        let mut right_col = [0i32; 64];
        top_row[..=w].copy_from_slice(&r.above[1..=w + 1]);
        left_col[..=h].copy_from_slice(&r.left[1..=h + 1]);
        for k in 0..w {
            bottom_row[k] = bottom_left - top_row[k];
            top_row[k] <<= shift_v;
        }
        for k in 0..h {
            right_col[k] = top_right - left_col[k];
            left_col[k] <<= shift_h;
        }
        for y in 0..h {
            let mut hor = left_col[y] + w as i32;
            let rc = right_col[y];
            let row = &mut out[y * w..y * w + w];
            for x in 0..w {
                hor += rc;
                top_row[x] += bottom_row[x];
                row[x] = ((hor + top_row[x]) >> (shift_h + 1)).clamp(0, max);
            }
        }
        return;
    }
    if mode == 1 {
        let dc = dc_value(r, w, h);
        out.fill(dc.clamp(0, max));
        if is_luma && w <= 16 && h <= 16 {
            out[0] = ((r.above[1] + r.left[1] + 2 * dc + 2) >> 2).clamp(0, max);
            for x in 1..w {
                out[x] = ((r.above[x + 1] + 3 * out[x] + 2) >> 2).clamp(0, max);
            }
            for y in 1..h {
                out[y * w] = ((r.left[y + 1] + 3 * out[y * w] + 2) >> 2).clamp(0, max);
            }
        }
        return;
    }
    predict_angular(r, w, h, mode, is_luma, max, out);
}

fn predict_angular(
    r: &Refs,
    w: usize,
    h: usize,
    mode: u8,
    is_luma: bool,
    max: i32,
    out: &mut [i32],
) {
    let vertical = mode >= 18;
    let angle_mode = if vertical {
        i32::from(mode) - 26
    } else {
        -(i32::from(mode) - 10)
    };
    let abs_mode = angle_mode.unsigned_abs() as usize;
    let sign = if angle_mode < 0 { -1 } else { 1 };
    let inv_angle = INV_ANG[abs_mode];
    let intra_angle = sign * ANG[abs_mode];
    let (mut width, mut height) = (w, h);
    let n = w;
    let base = 2 * n;
    // `main[base]` is the top-left sample and `main[base + 1 + i]` the i-th
    // main reference sample.
    let ptr = base;
    let main_len = 5 * n + 4;
    let mut main = [0i32; 164];
    let mut side = [0i32; 164];
    // Compact index 0 is the top-left sample.
    for i in 0..=2 * n {
        main[base + i] = if vertical { r.above[i] } else { r.left[i] };
        side[base + i] = if vertical { r.left[i] } else { r.above[i] };
    }
    if intra_angle < 0 {
        let mut sum = 128i32;
        let limit = ((n as i32) * intra_angle) >> 5;
        let mut k: i32 = -1;
        while k > limit {
            sum += inv_angle;
            let s = sum >> 8;
            let value = side[base + s as usize];
            let idx = ptr as i32 + k;
            if idx >= 0 && (idx as usize) < main_len {
                main[idx as usize] = value;
            }
            k -= 1;
        }
    }
    let transposed = !vertical;
    if transposed {
        std::mem::swap(&mut width, &mut height);
    }
    if !transposed {
        if intra_angle == 0 {
            for y in 0..height {
                let dst = &mut out[y * width..y * width + width];
                for x in 0..width {
                    dst[x] = main[ptr + x + 1].clamp(0, max);
                }
            }
            if is_luma && w <= 16 && h <= 16 {
                for y in 0..height {
                    let v = out[y * width] + ((side[ptr + y + 1] - side[ptr]) >> 1);
                    out[y * width] = v.clamp(0, max);
                }
            }
        } else {
            for y in 0..height {
                let delta_pos = intra_angle * (y as i32 + 1);
                let delta_int = delta_pos >> 5;
                let delta_frac = delta_pos & 31;
                let dst = &mut out[y * width..y * width + width];
                let start = (ptr as i32 + delta_int + 1) as usize;
                if delta_frac == 0 {
                    for x in 0..width {
                        dst[x] = main[start + x].clamp(0, max);
                    }
                } else {
                    let f0 = 32 - delta_frac;
                    for x in 0..width {
                        let a = main[start + x];
                        let b = main[start + x + 1];
                        dst[x] = ((f0 * a + delta_frac * b + 16) >> 5).clamp(0, max);
                    }
                }
            }
        }
    } else if intra_angle == 0 {
        for y in 0..height {
            for x in 0..width {
                out[x * w + y] = main[ptr + x + 1].clamp(0, max);
            }
        }
        if is_luma && w <= 16 && h <= 16 {
            for y in 0..height {
                let v = out[y] + ((side[ptr + y + 1] - side[ptr]) >> 1);
                out[y] = v.clamp(0, max);
            }
        }
    } else {
        for y in 0..height {
            let delta_pos = intra_angle * (y as i32 + 1);
            let delta_int = delta_pos >> 5;
            let delta_frac = delta_pos & 31;
            let start = (ptr as i32 + delta_int + 1) as usize;
            if delta_frac == 0 {
                for x in 0..width {
                    out[x * w + y] = main[start + x].clamp(0, max);
                }
            } else {
                let f0 = 32 - delta_frac;
                for x in 0..width {
                    let a = main[start + x];
                    let b = main[start + x + 1];
                    out[x * w + y] = ((f0 * a + delta_frac * b + 16) >> 5).clamp(0, max);
                }
            }
        }
    }
}
