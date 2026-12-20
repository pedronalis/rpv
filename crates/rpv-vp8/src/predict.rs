//! Intra and inter prediction for VP8.
use crate::frame::Frame;

#[inline]
fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn avg3(a: u8, b: u8, c: u8) -> u8 {
    ((i32::from(a) + 2 * i32::from(b) + i32::from(c) + 2) >> 2) as u8
}

#[inline]
fn avg2(a: u8, b: u8) -> u8 {
    ((i32::from(a) + i32::from(b) + 1) >> 1) as u8
}

pub(crate) fn dc_n(buf: &mut [u8], stride: usize, base: usize, n: usize) {
    let mut dc = 0i32;
    for i in 0..n {
        dc += i32::from(buf[base - 1 + i * stride]);
        dc += i32::from(buf[base - stride + i]);
    }
    let dc = match n {
        16 => (dc + 16) >> 5,
        8 => (dc + 8) >> 4,
        _ => (dc + 4) >> 3,
    } as u8;
    for y in 0..n {
        for x in 0..n {
            buf[base + y * stride + x] = dc;
        }
    }
}

pub(crate) fn v_n(buf: &mut [u8], stride: usize, base: usize, n: usize) {
    for y in 0..n {
        for x in 0..n {
            buf[base + y * stride + x] = buf[base - stride + x];
        }
    }
}

pub(crate) fn h_n(buf: &mut [u8], stride: usize, base: usize, n: usize) {
    for y in 0..n {
        let v = buf[base - 1 + y * stride];
        for x in 0..n {
            buf[base + y * stride + x] = v;
        }
    }
}

pub(crate) fn tm_n(buf: &mut [u8], stride: usize, base: usize, n: usize) {
    let p = i32::from(buf[base - stride - 1]);
    for y in 0..n {
        let left = i32::from(buf[base - 1 + y * stride]);
        for x in 0..n {
            let above = i32::from(buf[base - stride + x]);
            buf[base + y * stride + x] = clamp(left + above - p);
        }
    }
}

pub(crate) fn predict_n(buf: &mut [u8], stride: usize, base: usize, n: usize, mode: u8) {
    match mode {
        0 => dc_n(buf, stride, base, n),
        1 => v_n(buf, stride, base, n),
        2 => h_n(buf, stride, base, n),
        3 => tm_n(buf, stride, base, n),
        _ => {}
    }
}

pub(crate) fn predict_4(buf: &mut [u8], stride: usize, base: usize, mode: u8) {
    let above = base - stride;
    let left = base - 1;
    match mode {
        0 => dc_n(buf, stride, base, 4),
        1 => tm_n(buf, stride, base, 4),
        2 => {
            for x in 0..4 {
                let v = avg3(buf[above + x - 1], buf[above + x], buf[above + x + 1]);
                for y in 0..4 {
                    buf[base + y * stride + x] = v;
                }
            }
        }
        3 => {
            for y in 0..4 {
                let v = if y < 3 {
                    avg3(
                        buf[left + y * stride - stride],
                        buf[left + y * stride],
                        buf[left + (y + 1) * stride],
                    )
                } else {
                    avg3(
                        buf[left + 2 * stride],
                        buf[left + 3 * stride],
                        buf[left + 3 * stride],
                    )
                };
                for x in 0..4 {
                    buf[base + y * stride + x] = v;
                }
            }
        }
        4 => {
            // down-left
            let p = [
                avg3(buf[above], buf[above + 1], buf[above + 2]),
                avg3(buf[above + 1], buf[above + 2], buf[above + 3]),
                avg3(buf[above + 2], buf[above + 3], buf[above + 4]),
                avg3(buf[above + 3], buf[above + 4], buf[above + 5]),
                avg3(buf[above + 4], buf[above + 5], buf[above + 6]),
                avg3(buf[above + 5], buf[above + 6], buf[above + 7]),
                avg3(buf[above + 6], buf[above + 7], buf[above + 7]),
            ];
            for y in 0..4 {
                for x in 0..4 {
                    buf[base + y * stride + x] = p[x + y];
                }
            }
        }
        5 => {
            // down-right
            let p0 = avg3(buf[left], buf[above - 1], buf[above]);
            let p1 = avg3(buf[above - 1], buf[above], buf[above + 1]);
            let p2 = avg3(buf[above], buf[above + 1], buf[above + 2]);
            let p3 = avg3(buf[above + 1], buf[above + 2], buf[above + 3]);
            let p4 = avg3(buf[left + stride], buf[left], buf[above - 1]);
            let p5 = avg3(buf[left + 2 * stride], buf[left + stride], buf[left]);
            let p6 = avg3(
                buf[left + 3 * stride],
                buf[left + 2 * stride],
                buf[left + stride],
            );
            for x in 0..4 {
                buf[base + x] = [p0, p1, p2, p3][x];
            }
            for x in 0..4 {
                buf[base + stride + x] = [p4, p0, p1, p2][x];
            }
            for x in 0..4 {
                buf[base + 2 * stride + x] = [p5, p4, p0, p1][x];
            }
            for x in 0..4 {
                buf[base + 3 * stride + x] = [p6, p5, p4, p0][x];
            }
        }
        6 => {
            // vertical-right
            let p0 = avg2(buf[above - 1], buf[above]);
            let p1 = avg2(buf[above], buf[above + 1]);
            let p2 = avg2(buf[above + 1], buf[above + 2]);
            let p3 = avg2(buf[above + 2], buf[above + 3]);
            let p4 = avg3(buf[left], buf[above - 1], buf[above]);
            let p5 = avg3(buf[above - 1], buf[above], buf[above + 1]);
            let p6 = avg3(buf[above], buf[above + 1], buf[above + 2]);
            let p7 = avg3(buf[above + 1], buf[above + 2], buf[above + 3]);
            let p8 = avg3(buf[left + stride], buf[left], buf[above - 1]);
            let p9 = avg3(buf[left + 2 * stride], buf[left + stride], buf[left]);
            buf[base..base + 4].copy_from_slice(&[p0, p1, p2, p3]);
            buf[base + stride..base + stride + 4].copy_from_slice(&[p4, p5, p6, p7]);
            buf[base + 2 * stride..base + 2 * stride + 4].copy_from_slice(&[p8, p0, p1, p2]);
            buf[base + 3 * stride..base + 3 * stride + 4].copy_from_slice(&[p9, p4, p5, p6]);
        }
        7 => {
            // vertical-left
            let p0 = avg2(buf[above], buf[above + 1]);
            let p1 = avg2(buf[above + 1], buf[above + 2]);
            let p2 = avg2(buf[above + 2], buf[above + 3]);
            let p3 = avg2(buf[above + 3], buf[above + 4]);
            let p4 = avg3(buf[above], buf[above + 1], buf[above + 2]);
            let p5 = avg3(buf[above + 1], buf[above + 2], buf[above + 3]);
            let p6 = avg3(buf[above + 2], buf[above + 3], buf[above + 4]);
            let p7 = avg3(buf[above + 3], buf[above + 4], buf[above + 5]);
            let p8 = avg3(buf[above + 4], buf[above + 5], buf[above + 6]);
            let p9 = avg3(buf[above + 5], buf[above + 6], buf[above + 7]);
            buf[base..base + 4].copy_from_slice(&[p0, p1, p2, p3]);
            buf[base + stride..base + stride + 4].copy_from_slice(&[p4, p5, p6, p7]);
            buf[base + 2 * stride..base + 2 * stride + 4].copy_from_slice(&[p1, p2, p3, p8]);
            buf[base + 3 * stride..base + 3 * stride + 4].copy_from_slice(&[p5, p6, p7, p9]);
        }
        8 => {
            // horizontal-down
            let p0 = avg2(buf[left], buf[above - 1]);
            let p1 = avg3(buf[left], buf[above - 1], buf[above]);
            let p2 = avg3(buf[above - 1], buf[above], buf[above + 1]);
            let p3 = avg3(buf[above], buf[above + 1], buf[above + 2]);
            let p4 = avg2(buf[left + stride], buf[left]);
            let p5 = avg3(buf[left + stride], buf[left], buf[above - 1]);
            let p6 = avg2(buf[left + 2 * stride], buf[left + stride]);
            let p7 = avg3(buf[left + 2 * stride], buf[left + stride], buf[left]);
            let p8 = avg2(buf[left + 3 * stride], buf[left + 2 * stride]);
            let p9 = avg3(
                buf[left + 3 * stride],
                buf[left + 2 * stride],
                buf[left + stride],
            );
            buf[base..base + 4].copy_from_slice(&[p0, p1, p2, p3]);
            buf[base + stride..base + stride + 4].copy_from_slice(&[p4, p5, p0, p1]);
            buf[base + 2 * stride..base + 2 * stride + 4].copy_from_slice(&[p6, p7, p4, p5]);
            buf[base + 3 * stride..base + 3 * stride + 4].copy_from_slice(&[p8, p9, p6, p7]);
        }
        9 => {
            // horizontal-up
            let p0 = avg2(buf[left], buf[left + stride]);
            let p1 = avg3(buf[left], buf[left + stride], buf[left + 2 * stride]);
            let p2 = avg2(buf[left + stride], buf[left + 2 * stride]);
            let p3 = avg3(
                buf[left + stride],
                buf[left + 2 * stride],
                buf[left + 3 * stride],
            );
            let p4 = avg2(buf[left + 2 * stride], buf[left + 3 * stride]);
            let p5 = avg3(
                buf[left + 2 * stride],
                buf[left + 3 * stride],
                buf[left + 3 * stride],
            );
            let p6 = buf[left + 3 * stride];
            buf[base..base + 4].copy_from_slice(&[p0, p1, p2, p3]);
            buf[base + stride..base + stride + 4].copy_from_slice(&[p2, p3, p4, p5]);
            buf[base + 2 * stride..base + 2 * stride + 4].copy_from_slice(&[p4, p5, p6, p6]);
            buf[base + 3 * stride..base + 3 * stride + 4].copy_from_slice(&[p6, p6, p6, p6]);
        }
        _ => {}
    }
}

/// Six-tap and bilinear motion compensation of one block.
pub(crate) fn inter_block(
    dst: &mut [u8],
    dstride: usize,
    frame: &Frame,
    plane: usize,
    x: usize,
    y: usize,
    mv: (i32, i32),
    w: usize,
    h: usize,
    bilinear: bool,
) {
    let (src, stride) = frame.plane(plane);
    if mv == (0, 0) {
        let off = if plane == 0 {
            frame.offset(x, y)
        } else {
            frame.offset_uv(x, y)
        };
        for r in 0..h {
            dst[r * dstride..r * dstride + w]
                .copy_from_slice(&src[off + r * stride..off + r * stride + w]);
        }
        return;
    }
    let sx = x as isize + (mv.0 >> 3) as isize;
    let sy = y as isize + (mv.1 >> 3) as isize;
    let mx = (mv.0 & 7) as usize;
    let my = (mv.1 & 7) as usize;
    let b = frame.border as isize;
    let rows = src.len() / stride;
    let in_bounds = |x0: isize, x1: isize, y0: isize, y1: isize| -> bool {
        x0 + b >= 0 && x1 + b <= stride as isize && y0 + b >= 0 && y1 + b <= rows as isize
    };
    let at = |xx: isize, yy: isize| -> u8 {
        let px = (xx + b).clamp(0, stride as isize - 1) as usize;
        let py = (yy + b).clamp(0, rows as isize - 1) as usize;
        src[py * stride + px]
    };
    if bilinear {
        if mx == 0 && my == 0 {
            if in_bounds(sx, sx + w as isize, sy, sy + h as isize) {
                let bx = (sx + b) as usize;
                let by = (sy + b) as usize;
                for r in 0..h {
                    let row_off = (by + r) * stride + bx;
                    dst[r * dstride..r * dstride + w].copy_from_slice(&src[row_off..row_off + w]);
                }
            } else {
                for r in 0..h {
                    for c in 0..w {
                        dst[r * dstride + c] = at(sx + c as isize, sy + r as isize);
                    }
                }
            }
            return;
        }
        let mut tmp = [[0u8; 16]; 17];
        for r in 0..h + 1 {
            for c in 0..w {
                let a = i32::from(at(sx + c as isize, sy + r as isize));
                let bb = i32::from(at(sx + c as isize + 1, sy + r as isize));
                tmp[r][c] = (((8 - mx as i32) * a + mx as i32 * bb + 4) >> 3) as u8;
            }
        }
        for r in 0..h {
            for c in 0..w {
                let a = i32::from(tmp[r][c]);
                let bb = i32::from(tmp[r + 1][c]);
                dst[r * dstride + c] = (((8 - my as i32) * a + my as i32 * bb + 4) >> 3) as u8;
            }
        }
        return;
    }
    const F: [[i32; 6]; 8] = [
        [0, 0, 128, 0, 0, 0],
        [0, -6, 123, 12, -1, 0],
        [2, -11, 108, 36, -8, 1],
        [0, -9, 93, 50, -6, 0],
        [3, -16, 77, 77, -16, 3],
        [0, -6, 50, 93, -9, 0],
        [1, -8, 36, 108, -11, 2],
        [0, -1, 12, 123, -6, 0],
    ];
    let interior = in_bounds(sx - 2, sx + w as isize + 3, sy - 2, sy + h as isize + 3);
    if interior {
        let bx = (sx + b) as usize;
        let by = (sy + b) as usize;
        if my == 0 {
            let fx = F[mx];
            for r in 0..h {
                let row_off = (by + r) * stride + bx - 2;
                let s = &src[row_off..row_off + w + 5];
                for c in 0..w {
                    let v = 64
                        + i32::from(s[c]) * fx[0]
                        + i32::from(s[c + 1]) * fx[1]
                        + i32::from(s[c + 2]) * fx[2]
                        + i32::from(s[c + 3]) * fx[3]
                        + i32::from(s[c + 4]) * fx[4]
                        + i32::from(s[c + 5]) * fx[5];
                    dst[r * dstride + c] = clamp(v >> 7);
                }
            }
            return;
        }
        if mx == 0 {
            let fy = F[my];
            for r in 0..h {
                let base = (by + r - 2) * stride + bx;
                for c in 0..w {
                    let idx = base + c;
                    let v = 64
                        + i32::from(src[idx]) * fy[0]
                        + i32::from(src[idx + stride]) * fy[1]
                        + i32::from(src[idx + 2 * stride]) * fy[2]
                        + i32::from(src[idx + 3 * stride]) * fy[3]
                        + i32::from(src[idx + 4 * stride]) * fy[4]
                        + i32::from(src[idx + 5 * stride]) * fy[5];
                    dst[r * dstride + c] = clamp(v >> 7);
                }
            }
            return;
        }
        let fx = F[mx];
        let fy = F[my];
        let mut tmp = [[0u8; 16]; 21];
        for r in 0..h + 5 {
            let row_off = (by + r - 2) * stride + bx - 2;
            let s = &src[row_off..row_off + w + 5];
            for c in 0..w {
                let v = 64
                    + i32::from(s[c]) * fx[0]
                    + i32::from(s[c + 1]) * fx[1]
                    + i32::from(s[c + 2]) * fx[2]
                    + i32::from(s[c + 3]) * fx[3]
                    + i32::from(s[c + 4]) * fx[4]
                    + i32::from(s[c + 5]) * fx[5];
                tmp[r][c] = clamp(v >> 7);
            }
        }
        for r in 0..h {
            for c in 0..w {
                let v = 64
                    + i32::from(tmp[r][c]) * fy[0]
                    + i32::from(tmp[r + 1][c]) * fy[1]
                    + i32::from(tmp[r + 2][c]) * fy[2]
                    + i32::from(tmp[r + 3][c]) * fy[3]
                    + i32::from(tmp[r + 4][c]) * fy[4]
                    + i32::from(tmp[r + 5][c]) * fy[5];
                dst[r * dstride + c] = clamp(v >> 7);
            }
        }
        return;
    }
    let mut tmp = [[0u8; 16]; 21];
    for r in 0..h + 5 {
        for c in 0..w {
            let mut v = 64i32;
            for k in 0..6 {
                v +=
                    i32::from(at(sx + c as isize + k as isize - 2, sy + r as isize - 2)) * F[mx][k];
            }
            tmp[r][c] = clamp(v >> 7);
        }
    }
    for r in 0..h {
        for c in 0..w {
            let mut v = 64i32;
            for k in 0..6 {
                v += i32::from(tmp[r + k][c]) * F[my][k];
            }
            dst[r * dstride + c] = clamp(v >> 7);
        }
    }
}
