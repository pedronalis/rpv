//! Motion compensation (spec clauses 8.4.2.2.1 and 8.4.2.2.2): luma
//! interpolation with the 6-tap half-sample filter and quarter-sample
//! averaging, chroma bilinear interpolation at eighth-sample precision,
//! both with per-sample edge replication outside the picture.

/// A reference picture: the padded, deblocked planes of a decoded picture.
pub struct RefPic<'a> {
    pub luma: &'a [u16],
    pub cb: &'a [u16],
    pub cr: &'a [u16],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
    /// Bit depth of the reference samples, for the clip to the
    /// representable range of equation 8-238.
    pub depth: u32,
}

impl RefPic<'_> {
    fn chroma_plane(&self, comp: usize) -> &[u16] {
        if comp == 0 { self.cb } else { self.cr }
    }

    fn sample_max(&self) -> i32 {
        (1i32 << self.depth) - 1
    }
}

/// Clip1 of the spec: clamp to the representable sample range.
fn clip1(max: i32, v: i32) -> i32 {
    v.clamp(0, max)
}

/// The 6-tap filter with tap values (1, -5, 20, 20, -5, 1).
fn tap6(a: i32, b: i32, c: i32, d: i32, e: i32, f: i32) -> i32 {
    a - 5 * b + 20 * c + 20 * d - 5 * e + f
}

/// One predicted luma sample at full-sample position `(x, y)` and
/// fractional offset `(fx, fy)` in quarter samples (clause 8.4.2.2.1,
/// Table 8-12); samples outside the picture are edge replicated
/// (equations 8-239 and 8-240).
fn pred_luma(pic: &RefPic, x: i32, y: i32, fx: i32, fy: i32) -> i32 {
    let at = |cx: i32, cy: i32| -> i32 {
        let (cx, cy) = (
            cx.clamp(0, pic.width as i32 - 1),
            cy.clamp(0, pic.height as i32 - 1),
        );
        i32::from(pic.luma[cy as usize * pic.stride + cx as usize])
    };
    match (fx, fy) {
        (0, 0) => at(x, y),
        (0, _) => {
            // Vertical half sample `h` between rows y and y+1.
            let h1 = tap6(
                at(x, y - 2),
                at(x, y - 1),
                at(x, y),
                at(x, y + 1),
                at(x, y + 2),
                at(x, y + 3),
            );
            let h = ((h1 + 16) >> 5).clamp(0, pic.sample_max());
            clip1(
                pic.sample_max(),
                match fy {
                    1 => (at(x, y) + h + 1) >> 1,
                    2 => h,
                    _ => (at(x, y + 1) + h + 1) >> 1,
                },
            )
        }
        (_, 0) => {
            // Horizontal half sample `b` between columns x and x+1.
            let b1 = tap6(
                at(x - 2, y),
                at(x - 1, y),
                at(x, y),
                at(x + 1, y),
                at(x + 2, y),
                at(x + 3, y),
            );
            let b = ((b1 + 16) >> 5).clamp(0, pic.sample_max());
            clip1(
                pic.sample_max(),
                match fx {
                    1 => (at(x, y) + b + 1) >> 1,
                    2 => b,
                    _ => (at(x + 1, y) + b + 1) >> 1,
                },
            )
        }
        (_, _) => {
            // Diagonal positions need the half samples b, h, m, s and j.
            let half_row = |r: i32| {
                tap6(
                    at(x - 2, y + r),
                    at(x - 1, y + r),
                    at(x, y + r),
                    at(x + 1, y + r),
                    at(x + 2, y + r),
                    at(x + 3, y + r),
                )
            };
            let b = ((half_row(0) + 16) >> 5).clamp(0, pic.sample_max());
            let s = ((half_row(1) + 16) >> 5).clamp(0, pic.sample_max());
            let half_col = |c: i32| {
                tap6(
                    at(c, y - 2),
                    at(c, y - 1),
                    at(c, y),
                    at(c, y + 1),
                    at(c, y + 2),
                    at(c, y + 3),
                )
            };
            let h = ((half_col(x) + 16) >> 5).clamp(0, pic.sample_max());
            let m = ((half_col(x + 1) + 16) >> 5).clamp(0, pic.sample_max());
            let j1 = half_row(-2) - 5 * half_row(-1) + 20 * half_row(0) + 20 * half_row(1)
                - 5 * half_row(2)
                + half_row(3);
            let j = ((j1 + 512) >> 10).clamp(0, pic.sample_max());
            clip1(
                pic.sample_max(),
                match (fx, fy) {
                    (1, 1) => (b + h + 1) >> 1,
                    (1, 2) => (h + j + 1) >> 1,
                    (1, 3) => (h + s + 1) >> 1,
                    (2, 1) => (b + j + 1) >> 1,
                    (2, 2) => j,
                    (2, 3) => (j + s + 1) >> 1,
                    (3, 1) => (b + m + 1) >> 1,
                    (3, 2) => (j + m + 1) >> 1,
                    _ => (m + s + 1) >> 1,
                },
            )
        }
    }
}

/// Predicts one luma partition of `w`x`h` samples at full-sample origin
/// `(x, y)` of the current picture with motion vector `mv` in quarter
/// samples (clause 8.4.2.2, equations 8-223 to 8-226). `out` is row major
/// with `w` samples per row.
pub fn luma_block(pic: &RefPic, x: i32, y: i32, mv: [i32; 2], w: usize, h: usize, out: &mut [u16]) {
    for dy in 0..h as i32 {
        for dx in 0..w as i32 {
            let px = pred_luma(
                pic,
                x + (mv[0] >> 2) + dx,
                y + (mv[1] >> 2) + dy,
                mv[0] & 3,
                mv[1] & 3,
            );
            out[dy as usize * w + dx as usize] = px as u16;
        }
    }
}

/// Predicts one chroma partition of `w`x`h` samples for component `comp`
/// (0 = Cb, 1 = Cr); `(x, y)` is the luma origin of the partition and `mv`
/// the luma motion vector in quarter samples. The chroma motion vector is
/// numerically equal to the luma one for 4:2:0 frames (equation 8-221),
/// with eighth-sample precision (equations 8-227 to 8-230, 8-270).
#[allow(clippy::too_many_arguments)]
pub fn chroma_block(
    pic: &RefPic,
    comp: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    w: usize,
    h: usize,
    out: &mut [u16],
) {
    let plane = pic.chroma_plane(comp);
    let (cw, ch) = (pic.width / 2, pic.height / 2);
    let stride = pic.stride / 2;
    let at = |cx: i32, cy: i32| -> i32 {
        let (cx, cy) = (cx.clamp(0, cw as i32 - 1), cy.clamp(0, ch as i32 - 1));
        i32::from(plane[cy as usize * stride + cx as usize])
    };
    let (x0, y0) = (x / 2, y / 2);
    let (fx, fy) = (mv[0] & 7, mv[1] & 7);
    for dy in 0..h as i32 {
        for dx in 0..w as i32 {
            let cx = x0 + (mv[0] >> 3) + dx;
            let cy = y0 + (mv[1] >> 3) + dy;
            let a = at(cx, cy);
            let b = at(cx + 1, cy);
            let c = at(cx, cy + 1);
            let d = at(cx + 1, cy + 1);
            let value = ((8 - fx) * (8 - fy) * a
                + fx * (8 - fy) * b
                + (8 - fx) * fy * c
                + fx * fy * d
                + 32)
                >> 6;
            out[dy as usize * w + dx as usize] = value.clamp(0, pic.sample_max()) as u16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 12x4 ramp luma plane with stride 16.
    fn ramp_buf() -> Vec<u16> {
        let (w, h, stride) = (12usize, 4usize, 16usize);
        let mut buf = vec![0u16; stride * h];
        for y in 0..h {
            for x in 0..w {
                buf[y * stride + x] = (x * 17 + y * 3) as u16;
            }
        }
        buf
    }

    fn refpic(buf: &[u16], w: usize, h: usize) -> RefPic<'_> {
        RefPic {
            luma: buf,
            cb: buf,
            cr: buf,
            stride: 16,
            width: w,
            height: h,
            depth: 8,
        }
    }

    #[test]
    fn integer_vectors_copy_the_reference_samples() {
        let buf = ramp_buf();
        let pic = refpic(&buf, 12, 4);
        let mut out = [0u16; 8];
        // Two samples right, one down from (2, 1).
        luma_block(&pic, 2, 1, [8, 4], 4, 2, &mut out);
        assert_eq!(
            out[..4],
            [
                4 * 17 + 2 * 3,
                5 * 17 + 2 * 3,
                6 * 17 + 2 * 3,
                7 * 17 + 2 * 3
            ]
        );
        assert_eq!(
            out[4..],
            [
                4 * 17 + 3 * 3,
                5 * 17 + 3 * 3,
                6 * 17 + 3 * 3,
                7 * 17 + 3 * 3
            ]
        );
    }

    #[test]
    fn half_sample_filter_matches_the_spec_equation() {
        // A delta at G makes the taps readable: G is 32, the rest 0.
        // b = (20*32 + 16) >> 5 = 20, so the quarter sample a is
        // (G + b + 1) >> 1 = 26.
        let (w, h, stride) = (9usize, 9usize, 16usize);
        let mut buf = vec![0u16; stride * h];
        buf[4 * stride + 4] = 32;
        let pic = refpic(&buf, w, h);
        let mut out = [0u16; 1];
        // The quarter sample a = (G + b + 1) >> 1 = 26.
        luma_block(&pic, 4, 4, [1, 0], 1, 1, &mut out);
        assert_eq!(out[0], 26);
        // The half sample itself is b = 20.
        luma_block(&pic, 4, 4, [2, 0], 1, 1, &mut out);
        assert_eq!(out[0], 20);
        // The vertical half sample h = 20; the quarter sample below it,
        // n = (M + h + 1) >> 1 with M = 0, is 10.
        luma_block(&pic, 4, 4, [0, 2], 1, 1, &mut out);
        assert_eq!(out[0], 20);
        luma_block(&pic, 4, 4, [0, 3], 1, 1, &mut out);
        assert_eq!(out[0], 10);
    }

    #[test]
    fn j_samples_filter_the_half_samples() {
        // With G = 32 only, the diagonal half sample j is the 6-tap filter
        // of the raw horizontal half samples: only row y contributes
        // b1(y) = 20*32 = 640, so j = clip((20*640 + 512) >> 10) = 13.
        let (w, h, stride) = (9usize, 9usize, 16usize);
        let mut buf = vec![0u16; stride * h];
        buf[4 * stride + 4] = 32;
        let pic = refpic(&buf, w, h);
        let mut out = [0u16; 1];
        luma_block(&pic, 4, 4, [2, 2], 1, 1, &mut out);
        assert_eq!(out[0], 13);
    }

    #[test]
    fn samples_outside_the_picture_are_edge_replicated() {
        let buf = ramp_buf();
        let pic = refpic(&buf, 12, 4);
        let mut out = [0u16; 4];
        // Motion vector far outside; every fetched sample clamps to the
        // top-left corner sample 0, so the prediction is 0.
        luma_block(&pic, 2, 2, [-4096, -4096], 2, 2, &mut out);
        assert!(out.iter().all(|&v| v == 0));
        // Clamping to the right edge: the last column sample 11*17 = 187.
        luma_block(&pic, 0, 0, [12 * 4, 0], 1, 1, &mut out);
        assert_eq!(out[0], 11 * 17);
    }

    #[test]
    fn chroma_interpolation_is_bilinear_at_eighths() {
        let (w, h, stride) = (8usize, 8usize, 16usize);
        let mut buf = vec![0u16; stride * h / 2];
        // Chroma plane: 64 at (2,2), neighbours zero.
        buf[2 * (stride / 2) + 2] = 64;
        let pic = refpic(&buf, w, h);
        let mut out = [0u16; 1];
        // fx=fy=4: (4*4*64 + 32) >> 6 = 16.
        chroma_block(&pic, 0, 4, 4, [4, 4], 1, 1, &mut out);
        assert_eq!(out[0], 16);
        // fx=0, fy=0 copies the integer sample.
        chroma_block(&pic, 0, 4, 4, [0, 0], 1, 1, &mut out);
        assert_eq!(out[0], 64);
        // fx=7, fy=0 leans towards the right neighbour: (1*8*64 + 32) >> 6 = 8.
        chroma_block(&pic, 0, 4, 4, [7, 0], 1, 1, &mut out);
        assert_eq!(out[0], 8);
    }
}
