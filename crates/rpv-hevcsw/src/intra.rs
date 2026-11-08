//! Intra prediction (planar, DC and the 33 angular modes).
#![allow(clippy::needless_range_loop)]

const ANG: [i32; 9] = [0, 2, 5, 9, 13, 17, 21, 26, 32];
const INV_ANG: [i32; 9] = [0, 4096, 1638, 910, 630, 482, 390, 315, 256];
const FILTER_SIZE: [i32; 5] = [10, 7, 1, 0, 10];

pub struct Refs {
    /// top-left followed by `2*w` top samples.
    pub above: Vec<u8>,
    /// top-left followed by `2*h` left samples.
    pub left: Vec<u8>,
}

pub fn filter_refs(r: &Refs, w: usize, h: usize, is_luma: bool, strong: bool) -> Refs {
    let mut above = r.above.clone();
    let mut left = r.left.clone();
    let width2 = 2 * w;
    let height2 = 2 * h;
    let use_strong = if is_luma && strong && w == 32 && h == 32 {
        let threshold = 1 << 3;
        let bottom_left = i32::from(left[height2]);
        let top_left = i32::from(above[0]);
        let top_right = i32::from(above[width2]);
        let bilinear_left = ((bottom_left + top_left) - 2 * i32::from(left[h])).abs() < threshold;
        let bilinear_above = ((top_left + top_right) - 2 * i32::from(above[w])).abs() < threshold;
        bilinear_left && bilinear_above
    } else {
        false
    };
    if use_strong {
        let shift_h = h.trailing_zeros() + 1;
        let shift_w = w.trailing_zeros() + 1;
        let bottom_left = i32::from(left[height2]);
        let top_left = i32::from(above[0]);
        let top_right = i32::from(above[width2]);
        for i in 1..height2 {
            left[i] = (((i as i32) * bottom_left + ((height2 - i) as i32) * top_left + h as i32)
                >> shift_h) as u8;
        }
        for i in 1..width2 {
            above[i] = ((((width2 - i) as i32) * top_left + (i as i32) * top_right + w as i32)
                >> shift_w) as u8;
        }
    } else {
        for i in 1..height2 {
            left[i] = ((i32::from(r.left[i + 1])
                + 2 * i32::from(r.left[i])
                + i32::from(r.left[i - 1])
                + 2)
                >> 2) as u8;
        }
        left[0] = ((i32::from(r.left[1]) + 2 * i32::from(r.left[0]) + i32::from(r.above[1]) + 2)
            >> 2) as u8;
        for i in 1..width2 {
            above[i] = ((i32::from(r.above[i + 1])
                + 2 * i32::from(r.above[i])
                + i32::from(r.above[i - 1])
                + 2)
                >> 2) as u8;
        }
        above[0] = left[0];
    }
    Refs { above, left }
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
        sum += i32::from(r.above[i + 1]);
    }
    for i in 0..h {
        sum += i32::from(r.left[i + 1]);
    }
    (sum + w as i32) / (w + h) as i32
}

pub fn predict(r: &Refs, w: usize, h: usize, mode: u8, is_luma: bool, _strong: bool) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    if mode == 0 {
        let bottom_left = i32::from(r.left[h + 1]);
        let top_right = i32::from(r.above[w + 1]);
        let shift_h = w.trailing_zeros();
        let shift_v = h.trailing_zeros();
        let mut left_col = [0i32; 65];
        let mut top_row = [0i32; 65];
        let mut bottom_row = [0i32; 64];
        let mut right_col = [0i32; 64];
        for k in 0..=w {
            top_row[k] = i32::from(r.above[k + 1]);
        }
        for k in 0..=h {
            left_col[k] = i32::from(r.left[k + 1]);
        }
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
            for x in 0..w {
                hor += right_col[y];
                top_row[x] += bottom_row[x];
                out[y * w + x] = ((hor + top_row[x]) >> (shift_h + 1)) as u8;
            }
        }
        return out;
    }
    if mode == 1 {
        let dc = dc_value(r, w, h);
        out.fill(dc as u8);
        if is_luma && w <= 16 && h <= 16 {
            out[0] = ((i32::from(r.above[1]) + i32::from(r.left[1]) + 2 * dc + 2) >> 2) as u8;
            for x in 1..w {
                out[x] = ((i32::from(r.above[x + 1]) + 3 * i32::from(out[x]) + 2) >> 2) as u8;
            }
            for y in 1..h {
                out[y * w] =
                    ((i32::from(r.left[y + 1]) + 3 * i32::from(out[y * w]) + 2) >> 2) as u8;
            }
        }
        return out;
    }
    predict_angular(r, w, h, mode, is_luma, &mut out);
    out
}

fn predict_angular(r: &Refs, w: usize, h: usize, mode: u8, is_luma: bool, out: &mut [u8]) {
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
    let mut main = vec![0i32; 5 * n + 4];
    let mut side = vec![0i32; 5 * n + 4];
    // Compact index 0 is the top-left sample.
    for i in 0..=2 * n {
        main[base + i] = if vertical {
            i32::from(r.above[i])
        } else {
            i32::from(r.left[i])
        };
        side[base + i] = if vertical {
            i32::from(r.left[i])
        } else {
            i32::from(r.above[i])
        };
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
            if idx >= 0 && (idx as usize) < main.len() {
                main[idx as usize] = value;
            }
            k -= 1;
        }
    }
    let transposed = !vertical;
    if transposed {
        std::mem::swap(&mut width, &mut height);
    }
    let mut tmp = vec![0u8; width * height];
    if intra_angle == 0 {
        for y in 0..height {
            for x in 0..width {
                tmp[y * width + x] = main[ptr + x + 1] as u8;
            }
        }
        if is_luma && w <= 16 && h <= 16 {
            for y in 0..height {
                let v = i32::from(tmp[y * width]) + ((side[ptr + y + 1] - side[ptr]) >> 1);
                tmp[y * width] = v.clamp(0, 255) as u8;
            }
        }
    } else {
        for y in 0..height {
            let delta_pos = intra_angle * (y as i32 + 1);
            let delta_int = delta_pos >> 5;
            let delta_frac = delta_pos & 31;
            for x in 0..width {
                let idx = (ptr as i32 + delta_int + x as i32 + 1) as usize;
                if delta_frac == 0 {
                    tmp[y * width + x] = main[idx] as u8;
                } else {
                    let a = main[idx];
                    let b = main[idx + 1];
                    tmp[y * width + x] = (((32 - delta_frac) * a + delta_frac * b + 16) >> 5) as u8;
                }
            }
        }
    }
    if !transposed {
        out.copy_from_slice(&tmp);
    } else {
        for y in 0..height {
            for x in 0..width {
                out[x * w + y] = tmp[y * width + x];
            }
        }
    }
}
