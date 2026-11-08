//! VP9 intra prediction (specification section 8.5.1).
use crate::frame::Frame;

// FFmpeg/specification prediction-mode numbering.
pub(crate) const V: u8 = 0;
pub(crate) const H: u8 = 1;
pub(crate) const DC: u8 = 2;
pub(crate) const D45: u8 = 3;
pub(crate) const D135: u8 = 4;
pub(crate) const D117: u8 = 5;
pub(crate) const D153: u8 = 6;
pub(crate) const D207: u8 = 7;
pub(crate) const D63: u8 = 8;
pub(crate) const TM: u8 = 9;

#[inline]
fn round2(x: i32, n: u32) -> i32 {
    (x + (1 << (n - 1))) >> n
}

#[inline]
fn avg2(a: i32, b: i32) -> i32 {
    (a + b + 1) >> 1
}

#[inline]
fn avg3(a: i32, b: i32, c: i32) -> i32 {
    (a + 2 * b + c + 2) >> 2
}

fn ff_diag_downright(above: &[i32], al: i32, left: &[i32], n: usize, pred: &mut [i32]) {
    let mut v = [0i32; 64];
    let l = |i: usize| left[n - 1 - i];
    for i in 0..n - 2 {
        v[i] = avg3(l(i), l(i + 1), l(i + 2));
        v[n + 1 + i] = avg3(above[i], above[i + 1], above[i + 2]);
    }
    v[n - 2] = avg3(l(n - 2), l(n - 1), al);
    v[n - 1] = avg3(l(n - 1), al, above[0]);
    v[n] = avg3(al, above[0], above[1]);
    for j in 0..n {
        pred[j * n..j * n + n].copy_from_slice(&v[n - 1 - j..n - 1 - j + n]);
    }
}

fn ff_vert_right(above: &[i32], al: i32, left: &[i32], n: usize, pred: &mut [i32]) {
    let mut ve = [0i32; 64];
    let mut vo = [0i32; 64];
    let l = |i: usize| left[n - 1 - i];
    for i in 0..n / 2 - 2 {
        vo[i] = avg3(l(2 * i + 3), l(2 * i + 2), l(2 * i + 1));
        ve[i] = avg3(l(2 * i + 4), l(2 * i + 3), l(2 * i + 2));
    }
    vo[n / 2 - 2] = avg3(l(n - 1), l(n - 2), l(n - 3));
    ve[n / 2 - 2] = avg3(al, l(n - 1), l(n - 2));
    ve[n / 2 - 1] = avg2(al, above[0]);
    vo[n / 2 - 1] = avg3(l(n - 1), al, above[0]);
    for i in 0..n - 1 {
        ve[n / 2 + i] = avg2(above[i], above[i + 1]);
        let prev = if i == 0 { al } else { above[i - 1] };
        vo[n / 2 + i] = avg3(prev, above[i], above[i + 1]);
    }
    for j in 0..n / 2 {
        pred[(2 * j) * n..(2 * j) * n + n].copy_from_slice(&ve[n / 2 - 1 - j..n / 2 - 1 - j + n]);
        pred[(2 * j + 1) * n..(2 * j + 1) * n + n]
            .copy_from_slice(&vo[n / 2 - 1 - j..n / 2 - 1 - j + n]);
    }
}

fn ff_hor_down(above: &[i32], al: i32, left: &[i32], n: usize, pred: &mut [i32]) {
    let mut v = [0i32; 96];
    let l = |i: usize| left[n - 1 - i];
    for i in 0..n - 2 {
        v[2 * i] = avg2(l(i + 1), l(i));
        v[2 * i + 1] = avg3(l(i + 2), l(i + 1), l(i));
        let prev = if i == 0 { al } else { above[i - 1] };
        v[2 * n + i] = avg3(prev, above[i], above[i + 1]);
    }
    v[2 * n - 2] = avg2(al, l(n - 1));
    v[2 * n - 4] = avg2(l(n - 1), l(n - 2));
    v[2 * n - 1] = avg3(above[0], al, l(n - 1));
    v[2 * n - 3] = avg3(al, l(n - 1), l(n - 2));
    for j in 0..n {
        pred[j * n..j * n + n].copy_from_slice(&v[2 * n - 2 - 2 * j..2 * n - 2 - 2 * j + n]);
    }
}

fn ff_vert_left(above: &[i32], _al: i32, _left: &[i32], n: usize, pred: &mut [i32]) {
    // VERT_LEFT (D63). The 4x4 variant uses samples up to above[6], while the
    // larger blocks follow the generic construction.
    if n == 4 {
        let a = above;
        pred[0] = avg2(a[0], a[1]);
        pred[1] = avg2(a[1], a[2]);
        pred[2] = avg2(a[2], a[3]);
        pred[3] = avg2(a[3], a[4]);
        pred[8] = avg2(a[1], a[2]);
        pred[9] = avg2(a[2], a[3]);
        pred[10] = avg2(a[3], a[4]);
        pred[11] = avg2(a[4], a[5]);
        pred[4] = avg3(a[0], a[1], a[2]);
        pred[5] = avg3(a[1], a[2], a[3]);
        pred[6] = avg3(a[2], a[3], a[4]);
        pred[7] = avg3(a[3], a[4], a[5]);
        pred[12] = avg3(a[1], a[2], a[3]);
        pred[13] = avg3(a[2], a[3], a[4]);
        pred[14] = avg3(a[3], a[4], a[5]);
        pred[15] = avg3(a[4], a[5], a[6]);
        return;
    }
    for c in 0..n {
        pred[c] = avg2(above[c], above[c + 1]);
        pred[n + c] = avg3(above[c], above[c + 1], above[c + 2]);
    }
    let mut size = n - 2;
    let mut r = 2;
    while r < n {
        for c in 0..size {
            pred[r * n + c] = pred[(r >> 1) + c];
            pred[(r + 1) * n + c] = pred[n + (r >> 1) + c];
        }
        for c in size..n {
            pred[r * n + c] = above[n - 1];
            pred[(r + 1) * n + c] = above[n - 1];
        }
        r += 2;
        size -= 1;
    }
}

fn ff_hor_up(_above: &[i32], _al: i32, left: &[i32], n: usize, pred: &mut [i32]) {
    let mut v = [0i32; 64];
    let l = |i: usize| left[i];
    for i in 0..n - 2 {
        v[2 * i] = avg2(l(i), l(i + 1));
        v[2 * i + 1] = avg3(l(i), l(i + 1), l(i + 2));
    }
    v[2 * n - 4] = avg2(l(n - 2), l(n - 1));
    v[2 * n - 3] = (l(n - 2) + 3 * l(n - 1) + 2) >> 2;
    for j in 0..n / 2 {
        pred[j * n..j * n + n].copy_from_slice(&v[2 * j..2 * j + n]);
    }
    for j in n / 2..n {
        let len = 2 * n - 2 - 2 * j;
        pred[j * n..j * n + len].copy_from_slice(&v[2 * j..2 * j + len]);
        pred[j * n + len..j * n + n].fill(l(n - 1));
    }
}

#[allow(dead_code)]
fn ff_diag_downright_4(t: &[i32], al: i32, l: &[i32], p: &mut [i32]) {
    let (a, b, c, d) = (l[0], l[1], l[2], l[3]);
    let (x, y, z, w) = (t[0], t[1], t[2], t[3]);
    p[12] = avg3(b, c, d);
    p[8] = avg3(a, b, c);
    p[15] = avg3(a, b, c);
    p[4] = avg3(al, a, b);
    p[9] = avg3(al, a, b);
    p[14] = avg3(al, a, b);
    p[0] = avg3(a, al, x);
    p[5] = avg3(a, al, x);
    p[10] = avg3(a, al, x);
    p[15] = avg3(a, al, x);
    p[1] = avg3(al, x, y);
    p[6] = avg3(al, x, y);
    p[11] = avg3(al, x, y);
    p[2] = avg3(x, y, z);
    p[7] = avg3(x, y, z);
    p[3] = avg3(y, z, w);
}

#[allow(dead_code)]
fn ff_vert_right_4(t: &[i32], al: i32, l: &[i32], p: &mut [i32]) {
    let (a, b, c) = (l[0], l[1], l[2]);
    let (x, y, z, w) = (t[0], t[1], t[2], t[3]);
    p[12] = avg3(a, b, c);
    p[8] = avg3(al, a, b);
    p[0] = avg2(al, x);
    p[6] = p[0];
    p[4] = avg3(a, al, x);
    p[7] = p[4];
    p[1] = avg2(x, y);
    p[10] = p[1];
    p[5] = avg3(al, x, y);
    p[11] = p[5];
    p[2] = avg2(y, z);
    p[14] = p[2];
    p[9] = avg3(x, y, z);
    p[15] = p[9];
    p[3] = avg2(z, w);
    p[13] = avg3(y, z, w);
}

#[allow(dead_code)]
fn ff_hor_down_4(t: &[i32], al: i32, l: &[i32], p: &mut [i32]) {
    let (a, b, c, d) = (l[0], l[1], l[2], l[3]);
    let (x, y, z) = (t[0], t[1], t[2]);
    p[2] = avg3(al, x, y);
    p[3] = avg3(x, y, z);
    p[0] = avg2(al, a);
    p[6] = p[0];
    p[1] = avg3(x, al, a);
    p[7] = p[1];
    p[4] = avg2(a, b);
    p[10] = p[4];
    p[5] = avg3(al, a, b);
    p[11] = p[5];
    p[8] = avg2(b, c);
    p[14] = p[8];
    p[9] = avg3(a, b, c);
    p[15] = p[9];
    p[12] = avg2(c, d);
    p[13] = avg3(b, c, d);
}

#[allow(dead_code)]
fn ff_vert_left_4(t: &[i32], _al: i32, _l: &[i32], p: &mut [i32]) {
    let (a0, a1, a2, a3, a4, _a5, _a6) = (t[0], t[1], t[2], t[3], t[4], t[5], t[6]);
    p[0] = avg2(a0, a1);
    p[4] = avg3(a0, a1, a2);
    p[8] = avg2(a1, a2);
    p[12] = avg3(a1, a2, a3);
    p[1] = avg3(a0, a1, a2);
    p[5] = avg2(a1, a2);
    p[9] = avg3(a1, a2, a3);
    p[13] = avg2(a2, a3);
    p[2] = avg2(a1, a2);
    p[6] = avg3(a1, a2, a3);
    p[10] = avg2(a2, a3);
    p[14] = (a2 + 3 * a3 + 2) >> 2;
    p[3] = avg3(a1, a2, a3);
    p[7] = avg2(a2, a3);
    p[11] = (a2 + 3 * a3 + 2) >> 2;
    p[15] = (a3 + 3 * a4 + 2) >> 2;
}

#[allow(dead_code)]
fn ff_hor_up_4(_t: &[i32], _al: i32, l: &[i32], p: &mut [i32]) {
    let (a, b, c, d) = (l[0], l[1], l[2], l[3]);
    p[0] = avg2(a, b);
    p[1] = avg3(a, b, c);
    p[4] = avg2(b, c);
    p[5] = avg3(b, c, d);
    p[8] = avg2(c, d);
    p[9] = (b + 3 * c + 2) >> 2;
    p[12] = d;
    p[13] = d;
    p[2] = avg2(b, c);
    p[3] = avg3(b, c, d);
    p[6] = avg2(c, d);
    p[7] = (b + 3 * c + 2) >> 2;
    p[10] = d;
    p[11] = d;
    p[14] = d;
    p[15] = d;
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn predict(
    frame: &mut Frame,
    plane: usize,
    x: usize,
    y: usize,
    size: usize,
    tx_size: u8,
    mode: u8,
    have_left: bool,
    have_above: bool,
    not_right: bool,
    above_shadow: bool,
) {
    let (max_x, max_y) = if plane == 0 {
        (frame.mi_cols * 8 - 1, frame.mi_rows * 8 - 1)
    } else {
        (
            ((frame.mi_cols * 8) >> frame.ss_x) - 1,
            ((frame.mi_rows * 8) >> frame.ss_y) - 1,
        )
    };
    let stride = frame.pstride(plane);
    // Section 8.5.1: the unavailable-sample fill values are centred on the
    // bit-depth midpoint, which is 127/129 only at 8 bits.
    let mid = 128i32 << (frame.depth - 8);
    let mut above = [0i32; 64];
    let mut left = [0i32; 32];
    // At the top of a superblock row the frame's previous row may already be
    // loop-filtered; the decoder keeps the pre-filter copy in `shadow`.
    let use_shadow = above_shadow && frame.shadow_valid;
    let above_base = if use_shadow {
        0
    } else {
        y.saturating_sub(1) * stride
    };
    {
        let src = frame.plane(plane);
        let src_above = if use_shadow { frame.shadow(plane) } else { src };
        for i in 0..size {
            above[i] = if have_above {
                i32::from(src_above[above_base + (x + i).min(max_x)])
            } else {
                mid - 1
            };
            left[i] = if have_left {
                i32::from(src[(y + i).min(max_y) * stride + x - 1])
            } else {
                mid + 1
            };
        }
        for i in size..2 * size {
            above[i] = if have_above && not_right && tx_size == 0 {
                i32::from(src_above[above_base + (x + i).min(max_x)])
            } else {
                above[size - 1]
            };
        }
    }
    let above_left = if have_above && have_left {
        let src = if use_shadow {
            frame.shadow(plane)
        } else {
            frame.plane(plane)
        };
        i32::from(src[above_base + (x - 1).min(max_x)])
    } else if have_above {
        mid + 1
    } else {
        mid - 1
    };

    let mut pred = [0i32; 32 * 32];
    let at = |i: usize, j: usize| i * size + j;
    match mode {
        V => {
            for i in 0..size {
                for j in 0..size {
                    pred[at(i, j)] = above[j];
                }
            }
        }
        H => {
            for i in 0..size {
                for j in 0..size {
                    pred[at(i, j)] = left[i];
                }
            }
        }
        D45 => {
            for i in 0..size {
                for j in 0..size {
                    pred[at(i, j)] = if i + j + 2 < size * 2 {
                        round2(above[i + j] + 2 * above[i + j + 1] + above[i + j + 2], 2)
                    } else {
                        above[2 * size - 1]
                    };
                }
            }
        }
        D135 => ff_diag_downright(&above, above_left, &left, size, &mut pred),
        D117 => ff_vert_right(&above, above_left, &left, size, &mut pred),
        D153 => ff_hor_down(&above, above_left, &left, size, &mut pred),
        D207 => ff_vert_left(&above, above_left, &left, size, &mut pred),
        D63 => ff_hor_up(&above, above_left, &left, size, &mut pred),
        TM => {
            for i in 0..size {
                for j in 0..size {
                    pred[at(i, j)] = (above[j] + left[i] - above_left).clamp(0, frame.max);
                }
            }
        }
        _ => {
            let dc = if have_left && have_above {
                let mut sum = 0;
                for k in 0..size {
                    sum += left[k] + above[k];
                }
                (sum + size as i32) >> (size.trailing_zeros() + 1)
            } else if have_left {
                let mut sum = 0;
                for k in 0..size {
                    sum += left[k];
                }
                (sum + (1 << (size.trailing_zeros() - 1))) >> size.trailing_zeros()
            } else if have_above {
                let mut sum = 0;
                for k in 0..size {
                    sum += above[k];
                }
                (sum + (1 << (size.trailing_zeros() - 1))) >> size.trailing_zeros()
            } else {
                128i32 << (frame.depth - 8)
            };
            for i in 0..size {
                for j in 0..size {
                    pred[at(i, j)] = dc;
                }
            }
        }
    }

    let max = frame.max;
    let dst = frame.plane_mut(plane);
    for i in 0..size {
        if y + i > max_y {
            break;
        }
        for j in 0..size {
            if x + j > max_x {
                break;
            }
            dst[(y + i) * stride + x + j] = pred[at(i, j)].clamp(0, max) as u16;
        }
    }
}
