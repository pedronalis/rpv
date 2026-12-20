//! Intra prediction for I macroblocks (spec clauses 8.3.1-8.3.5).
//!
//! All block indexing follows the scan of Figure 6-10 (`luma4x4BlkIdx`).
//! Availability follows clause 6.4.8: a neighbouring macroblock is unavailable
//! when it is outside the picture or in a different slice;
//! `constrained_intra_pred_flag` additionally excludes inter macroblocks.

use crate::picture::{MbAvailability, Picture};

/// `luma4x4BlkIdx` to block origin `(x, y)` per Figure 6-10.
pub const LUMA_BLOCK_POS: [(usize, usize); 16] = [
    (0, 0),
    (4, 0),
    (0, 4),
    (4, 4),
    (8, 0),
    (12, 0),
    (8, 4),
    (12, 4),
    (0, 8),
    (4, 8),
    (0, 12),
    (4, 12),
    (8, 8),
    (12, 8),
    (8, 12),
    (12, 12),
];

/// Block origin to `luma4x4BlkIdx` (inverse of `LUMA_BLOCK_POS`).
pub fn luma_block_idx(x: usize, y: usize) -> usize {
    const BY_ORIGIN: [[u8; 4]; 4] = [[0, 1, 4, 5], [2, 3, 6, 7], [8, 9, 12, 13], [10, 11, 14, 15]];
    BY_ORIGIN[y / 4][x / 4] as usize
}

/// The 4x4 luma prediction of one block using precomputed macroblock neighbour availability.
pub fn predict_4x4_with_avail(
    pic: &Picture,
    plane: usize,
    mb_x: usize,
    mb_y: usize,
    blk: usize,
    mode: u8,
    avail: MbAvailability,
) -> [[u16; 4]; 4] {
    let samples = pic.plane(plane);
    let stride = pic.stride;
    let (bx, by) = LUMA_BLOCK_POS[blk];
    let (gx, gy) = (mb_x * 16 + bx, mb_y * 16 + by);

    let top4 = by > 0 || avail.top;
    // Blocks 3, 7, 11, 13 and 15 never use real top-right samples (clause 8.3.1.2 / 6.4.12);
    // block 5 reads them from the macroblock above-right.
    let topright_real = match blk {
        3 | 7 | 11 | 13 | 15 => false,
        5 => avail.top_right,
        _ => by > 0 || avail.top,
    };
    let mut t = [0u32; 8];
    if top4 {
        let row = &samples[(gy - 1) * stride + gx..];
        for i in 0..4 {
            t[i] = u32::from(row[i]);
        }
        if topright_real {
            for i in 4..8 {
                t[i] = u32::from(row[i]);
            }
        } else {
            let edge = t[3];
            t[4..8].fill(edge);
        }
    }
    let top8 = top4;

    let left4 = bx > 0 || avail.left;
    let mut l = [0u32; 4];
    if left4 {
        let base = gy * stride + gx - 1;
        for (i, slot) in l.iter_mut().enumerate() {
            *slot = u32::from(samples[base + i * stride]);
        }
    }

    let tl_ok = match (bx > 0, by > 0) {
        (true, true) => true,
        (false, false) => avail.topleft,
        (false, true) => avail.left,
        (true, false) => avail.top,
    };
    let tl = if tl_ok {
        u32::from(samples[(gy - 1) * stride + gx - 1])
    } else {
        0
    };
    let diag = top4 && left4 && tl_ok;

    // Mode validity per the "shall be used only when" clauses; fallback to DC.
    let mode = match mode {
        0 if !top4 => 2,
        1 | 8 if !left4 => 2,
        3 | 7 if !top8 => 2,
        4..=6 if !diag => 2,
        _ => mode,
    };

    let mut out = [[0u16; 4]; 4];
    match mode {
        // Vertical, 8-46.
        0 => {
            let row = [t[0] as u16, t[1] as u16, t[2] as u16, t[3] as u16];
            out = [row; 4];
        }
        // Horizontal, 8-47.
        1 => {
            for (y, row) in out.iter_mut().enumerate() {
                row.fill(l[y] as u16);
            }
        }
        // DC, 8-48 to 8-51.
        2 => {
            let v = if top4 && left4 {
                ((t[0] + t[1] + t[2] + t[3] + l[0] + l[1] + l[2] + l[3] + 4) >> 3) as u16
            } else if left4 {
                ((l[0] + l[1] + l[2] + l[3] + 2) >> 2) as u16
            } else if top4 {
                ((t[0] + t[1] + t[2] + t[3] + 2) >> 2) as u16
            } else {
                (1u32 << (pic.depth - 1)) as u16
            };
            out = [[v; 4]; 4];
        }
        // Diagonal down-left, 8-52 and 8-53.
        3 => {
            let f = |k: usize| ((t[k] + 2 * t[k + 1] + t[k + 2] + 2) >> 2) as u16;
            let s = [f(0), f(1), f(2), f(3), f(4), f(5)];
            let c33 = ((t[6] + 3 * t[7] + 2) >> 2) as u16;
            out = [
                [s[0], s[1], s[2], s[3]],
                [s[1], s[2], s[3], s[4]],
                [s[2], s[3], s[4], s[5]],
                [s[3], s[4], s[5], c33],
            ];
        }
        // Diagonal down-right, 8-54 to 8-56.
        4 => {
            let f = |a: u32, b: u32, c: u32| ((a + 2 * b + c + 2) >> 2) as u16;
            let d = [
                f(l[3], l[2], l[1]),
                f(l[2], l[1], l[0]),
                f(l[1], l[0], tl),
                f(l[0], tl, t[0]),
                f(tl, t[0], t[1]),
                f(t[0], t[1], t[2]),
                f(t[1], t[2], t[3]),
            ];
            out = [
                [d[3], d[4], d[5], d[6]],
                [d[2], d[3], d[4], d[5]],
                [d[1], d[2], d[3], d[4]],
                [d[0], d[1], d[2], d[3]],
            ];
        }
        // Vertical-right, 8-57 to 8-60.
        5 => {
            let h = |a: u32, b: u32| ((a + b + 1) >> 1) as u16;
            let f = |a: u32, b: u32, c: u32| ((a + 2 * b + c + 2) >> 2) as u16;
            let (e0, e1, e2, e3) = (h(tl, t[0]), h(t[0], t[1]), h(t[1], t[2]), h(t[2], t[3]));
            let (o0, o1, o2, o3) = (
                f(l[0], tl, t[0]),
                f(tl, t[0], t[1]),
                f(t[0], t[1], t[2]),
                f(t[1], t[2], t[3]),
            );
            let (l1, l2) = (f(l[1], l[0], tl), f(l[2], l[1], l[0]));
            out = [
                [e0, e1, e2, e3],
                [o0, o1, o2, o3],
                [l1, e0, e1, e2],
                [l2, o0, o1, o2],
            ];
        }
        // Horizontal-down, 8-61 to 8-64.
        6 => {
            let h = |a: u32, b: u32| ((a + b + 1) >> 1) as u16;
            let f = |a: u32, b: u32, c: u32| ((a + 2 * b + c + 2) >> 2) as u16;
            let (e0, e1, e2, e3) = (h(tl, l[0]), h(l[0], l[1]), h(l[1], l[2]), h(l[2], l[3]));
            let (o0, o1, o2, o3) = (
                f(t[0], tl, l[0]),
                f(tl, l[0], l[1]),
                f(l[0], l[1], l[2]),
                f(l[1], l[2], l[3]),
            );
            let (t1, t2) = (f(t[1], t[0], tl), f(t[2], t[1], t[0]));
            out = [
                [e0, o0, t1, t2],
                [e1, o1, e0, o0],
                [e2, o2, e1, o1],
                [e3, o3, e2, o2],
            ];
        }
        // Vertical-left, 8-65 and 8-66.
        7 => {
            let h = |a: u32, b: u32| ((a + b + 1) >> 1) as u16;
            let f = |a: u32, b: u32, c: u32| ((a + 2 * b + c + 2) >> 2) as u16;
            let (e0, e1, e2, e3, e4) = (
                h(t[0], t[1]),
                h(t[1], t[2]),
                h(t[2], t[3]),
                h(t[3], t[4]),
                h(t[4], t[5]),
            );
            let (o0, o1, o2, o3, o4) = (
                f(t[0], t[1], t[2]),
                f(t[1], t[2], t[3]),
                f(t[2], t[3], t[4]),
                f(t[3], t[4], t[5]),
                f(t[4], t[5], t[6]),
            );
            out = [
                [e0, e1, e2, e3],
                [o0, o1, o2, o3],
                [e1, e2, e3, e4],
                [o1, o2, o3, o4],
            ];
        }
        // Horizontal-up, 8-67 to 8-70.
        _ => {
            let e0 = ((l[0] + l[1] + 1) >> 1) as u16;
            let e2 = ((l[1] + l[2] + 1) >> 1) as u16;
            let e4 = ((l[2] + l[3] + 1) >> 1) as u16;
            let o1 = ((l[0] + 2 * l[1] + l[2] + 2) >> 2) as u16;
            let o3 = ((l[1] + 2 * l[2] + l[3] + 2) >> 2) as u16;
            let c5 = ((l[2] + 3 * l[3] + 2) >> 2) as u16;
            let l3 = l[3] as u16;
            out = [
                [e0, o1, e2, o3],
                [e2, o3, e4, c5],
                [e4, c5, l3, l3],
                [l3, l3, l3, l3],
            ];
        }
    }
    out
}

/// The 16x16 luma prediction of an Intra_16x16 macroblock using precomputed neighbour availability.
pub fn predict_16x16_with_avail(
    pic: &Picture,
    plane: usize,
    mb_x: usize,
    mb_y: usize,
    mode: u8,
    avail: MbAvailability,
) -> [[u16; 16]; 16] {
    let samples = pic.plane(plane);
    let stride = pic.stride;
    let x0 = mb_x * 16;
    let y0 = mb_y * 16;
    let top_ok = avail.top;
    let left_ok = avail.left;
    let mut out = [[0u16; 16]; 16];
    match mode {
        // Vertical, 8-116.
        0 if top_ok => {
            let top = &samples[(y0 - 1) * stride + x0..][..16];
            for row in &mut out {
                row.copy_from_slice(top);
            }
        }
        // Horizontal, 8-117.
        1 if left_ok => {
            let mut base = y0 * stride + x0 - 1;
            for row in &mut out {
                row.fill(samples[base]);
                base += stride;
            }
        }
        // Plane, 8-122 to 8-127; requires the full border including the corner.
        3 if top_ok && left_ok && avail.topleft => {
            let top: [u16; 16] = samples[(y0 - 1) * stride + x0..][..16]
                .try_into()
                .expect("top row has 16 samples");
            let mut left = [0u16; 16];
            let mut base = y0 * stride + x0 - 1;
            for slot in &mut left {
                *slot = samples[base];
                base += stride;
            }
            let tl = samples[(y0 - 1) * stride + x0 - 1];
            crate::simd::intra_16x16_plane(&top, &left, tl, pic.sample_max(), &mut out);
        }
        // DC, 8-118 to 8-121.
        _ => {
            let sum_top = || crate::simd::intra_16x16_sum(&samples[(y0 - 1) * stride + x0..][..16]);
            let sum_left = || -> u32 {
                let mut sum = 0u32;
                let mut base = y0 * stride + x0 - 1;
                for _ in 0..16 {
                    sum += u32::from(samples[base]);
                    base += stride;
                }
                sum
            };
            let value = if top_ok && left_ok {
                (sum_top() + sum_left() + 16) >> 5
            } else if left_ok {
                (sum_left() + 8) >> 4
            } else if top_ok {
                (sum_top() + 8) >> 4
            } else {
                1u32 << (pic.depth - 1)
            };
            for row in &mut out {
                row.fill(value as u16);
            }
        }
    }
    out
}

/// The 8x8 chroma prediction of one chroma component using precomputed neighbour availability.
pub fn predict_chroma_with_avail(
    pic: &Picture,
    mb_x: usize,
    mb_y: usize,
    comp: usize,
    mode: u8,
    avail: MbAvailability,
) -> [[u16; 8]; 16] {
    let x0 = mb_x * 8;
    let height = pic.chroma_mb_height;
    let y0 = mb_y * height;
    let plane = if comp == 0 { &pic.cb } else { &pic.cr };
    let stride = pic.stride / 2;
    let top_ok = avail.top;
    let left_ok = avail.left;
    let mut out = [[0u16; 8]; 16];
    match mode {
        // Horizontal, 8-142.
        1 if left_ok => {
            let mut base = y0 * stride + x0 - 1;
            for row in out.iter_mut().take(height) {
                row.fill(plane[base]);
                base += stride;
            }
        }
        // Vertical, 8-143.
        2 if top_ok => {
            let top = &plane[(y0 - 1) * stride + x0..][..8];
            for row in out.iter_mut().take(height) {
                row.copy_from_slice(top);
            }
        }
        // Plane, 8-144 to 8-149 (ChromaArrayType 1: xCF = yCF = 0).
        3 if top_ok && left_ok && avail.topleft => {
            let top: [u16; 8] = plane[(y0 - 1) * stride + x0..][..8]
                .try_into()
                .expect("chroma top row has 8 samples");
            let mut left = [0u16; 16];
            let mut base = y0 * stride + x0 - 1;
            for slot in left.iter_mut().take(height) {
                *slot = plane[base];
                base += stride;
            }
            let tl = plane[(y0 - 1) * stride + x0 - 1];
            crate::simd::intra_chroma_plane(&top, &left, tl, height, pic.sample_max(), &mut out);
        }
        // DC, 8-132 to 8-141, per 4x4 chroma block.
        _ => {
            let top_row = top_ok.then(|| &plane[(y0 - 1) * stride + x0..][..8]);
            let mut left_col = [0u16; 16];
            if left_ok {
                let mut base = y0 * stride + x0 - 1;
                for slot in left_col.iter_mut().take(height) {
                    *slot = plane[base];
                    base += stride;
                }
            }
            let mid = (1u32 << (pic.depth_chroma - 1)) as u16;
            for blk in 0..height / 2 {
                let (bx, by) = (if blk % 2 == 0 { 0 } else { 4 }, (blk / 2) * 4);
                let top_sum = top_row.map(|r| {
                    u32::from(r[bx])
                        + u32::from(r[bx + 1])
                        + u32::from(r[bx + 2])
                        + u32::from(r[bx + 3])
                });
                let left_sum = left_ok.then(|| {
                    u32::from(left_col[by])
                        + u32::from(left_col[by + 1])
                        + u32::from(left_col[by + 2])
                        + u32::from(left_col[by + 3])
                });
                let value = if bx == 0 && by == 0 || bx > 0 && by > 0 {
                    match (top_sum, left_sum) {
                        (Some(ts), Some(ls)) => ((ts + ls + 4) >> 3) as u16,
                        (None, Some(ls)) => ((ls + 2) >> 2) as u16,
                        (Some(ts), None) => ((ts + 2) >> 2) as u16,
                        (None, None) => mid,
                    }
                } else if bx > 0 {
                    if let Some(ts) = top_sum {
                        ((ts + 2) >> 2) as u16
                    } else if let Some(ls) = left_sum {
                        ((ls + 2) >> 2) as u16
                    } else {
                        mid
                    }
                } else if let Some(ls) = left_sum {
                    ((ls + 2) >> 2) as u16
                } else if let Some(ts) = top_sum {
                    ((ts + 2) >> 2) as u16
                } else {
                    (1u32 << (pic.depth - 1)) as u16
                };
                for y in 0..4 {
                    out[by + y][bx..bx + 4].fill(value);
                }
            }
        }
    }
    out
}

/// The 8x8 luma prediction of one Intra_8x8 block (clause 8.3.2), with
/// the reference sample filtering of clause 8.3.2.1: the top and left
/// references are filtered with the (1, 2, 1)/4 tap, the corner input
/// and the top-right samples substitute the nearest available ones, and
/// every mode (DC included) predicts from the filtered samples, like
/// the software oracle. Modes that would read unavailable samples fall
/// back to the DC variant of what is available.
#[cfg(test)]
pub fn predict_8x8(
    pic: &Picture,
    plane: usize,
    mb_x: usize,
    mb_y: usize,
    blk: usize,
    mode: u8,
) -> [[u16; 8]; 8] {
    predict_8x8_with_avail(
        pic,
        plane,
        mb_x,
        mb_y,
        blk,
        mode,
        pic.availability(mb_x, mb_y),
    )
}

/// [`predict_8x8`] with precomputed macroblock neighbour availability.
pub fn predict_8x8_with_avail(
    pic: &Picture,
    plane: usize,
    mb_x: usize,
    mb_y: usize,
    blk: usize,
    mode: u8,
    avail: MbAvailability,
) -> [[u16; 8]; 8] {
    let samples = pic.plane(plane);
    let stride = pic.stride;
    let (bx, by) = (8 * (blk & 1), 8 * (blk >> 1));
    let (gx, gy) = (mb_x * 16 + bx, mb_y * 16 + by);
    let top_ok = by == 0 && avail.top || by > 0;
    let left_ok = bx == 0 && avail.left || bx > 0;
    let topleft_ok = match (bx, by) {
        (0, 0) => avail.topleft,
        (8, 0) => avail.top,
        (0, 8) => avail.left,
        _ => true,
    };
    let topright_ok = match (bx, by) {
        (0, 0) => avail.top,
        (8, 0) => avail.top_right,
        (0, 8) => true,
        _ => false,
    };

    let mut topv = [0u32; 16];
    if top_ok {
        let row = &samples[(gy - 1) * stride + gx..];
        for (k, slot) in topv[..8].iter_mut().enumerate() {
            *slot = u32::from(row[k]);
        }
    }
    if topright_ok {
        let row = &samples[(gy - 1) * stride + gx + 8..];
        for (k, slot) in topv[8..].iter_mut().enumerate() {
            *slot = u32::from(row[k]);
        }
    }
    if !topright_ok {
        let last = topv[7];
        topv[8..].fill(last);
    }

    let mut leftv = [0u32; 8];
    if left_ok {
        let mut base = gy * stride + gx - 1;
        for slot in &mut leftv {
            *slot = u32::from(samples[base]);
            base += stride;
        }
    }
    let tl = if topleft_ok {
        u32::from(samples[(gy - 1) * stride + gx - 1])
    } else {
        0
    };

    let tf_u32 = [
        ((if topleft_ok { tl } else { topv[0] }) + 2 * topv[0] + topv[1] + 2) >> 2,
        (topv[0] + 2 * topv[1] + topv[2] + 2) >> 2,
        (topv[1] + 2 * topv[2] + topv[3] + 2) >> 2,
        (topv[2] + 2 * topv[3] + topv[4] + 2) >> 2,
        (topv[3] + 2 * topv[4] + topv[5] + 2) >> 2,
        (topv[4] + 2 * topv[5] + topv[6] + 2) >> 2,
        (topv[5] + 2 * topv[6] + topv[7] + 2) >> 2,
        (topv[6] + 2 * topv[7] + topv[8] + 2) >> 2,
    ];
    let lf_u32 = [
        ((if topleft_ok { tl } else { leftv[0] }) + 2 * leftv[0] + leftv[1] + 2) >> 2,
        (leftv[0] + 2 * leftv[1] + leftv[2] + 2) >> 2,
        (leftv[1] + 2 * leftv[2] + leftv[3] + 2) >> 2,
        (leftv[2] + 2 * leftv[3] + leftv[4] + 2) >> 2,
        (leftv[3] + 2 * leftv[4] + leftv[5] + 2) >> 2,
        (leftv[4] + 2 * leftv[5] + leftv[6] + 2) >> 2,
        (leftv[5] + 2 * leftv[6] + leftv[7] + 2) >> 2,
        (leftv[6] + 3 * leftv[7] + 2) >> 2,
    ];
    let tr_u32 = if topright_ok {
        [
            (topv[7] + 2 * topv[8] + topv[9] + 2) >> 2,
            (topv[8] + 2 * topv[9] + topv[10] + 2) >> 2,
            (topv[9] + 2 * topv[10] + topv[11] + 2) >> 2,
            (topv[10] + 2 * topv[11] + topv[12] + 2) >> 2,
            (topv[11] + 2 * topv[12] + topv[13] + 2) >> 2,
            (topv[12] + 2 * topv[13] + topv[14] + 2) >> 2,
            (topv[13] + 2 * topv[14] + topv[15] + 2) >> 2,
            (topv[14] + 3 * topv[15] + 2) >> 2,
        ]
    } else {
        [topv[7]; 8]
    };
    let tl_f = match (top_ok, left_ok) {
        (true, true) => (topv[0] + 2 * tl + leftv[0] + 2) >> 2,
        (true, false) => (3 * tl + topv[0] + 2) >> 2,
        (false, true) => (3 * tl + leftv[0] + 2) >> 2,
        _ => tl,
    };

    // Mode validity: modes that would read unavailable samples fall back to DC.
    let mode = match mode {
        0 if !top_ok => 2,
        1 if !left_ok => 2,
        3 | 7 if !top_ok => 2,
        4..=6 if !(top_ok && left_ok && topleft_ok) => 2,
        _ => mode,
    };
    let max = pic.sample_max();
    let max_u32 = max as u32;
    let mut out = [[0u16; 8]; 8];
    match mode {
        // Vertical, 8-95.
        0 => {
            let row = tf_u32.map(|v| v.clamp(0, max_u32) as u16);
            out = [row; 8];
        }
        // Horizontal, 8-96.
        1 => {
            for (row, &l) in out.iter_mut().zip(&lf_u32) {
                row.fill(l.clamp(0, max_u32) as u16);
            }
        }
        // DC over the filtered samples, per availability.
        2 => {
            let value = if top_ok && left_ok {
                (tf_u32.iter().sum::<u32>() + lf_u32.iter().sum::<u32>() + 8) >> 4
            } else if left_ok {
                (lf_u32.iter().sum::<u32>() + 4) >> 3
            } else if top_ok {
                (tf_u32.iter().sum::<u32>() + 4) >> 3
            } else {
                1u32 << (pic.depth - 1)
            };
            out = [[value.clamp(0, max_u32) as u16; 8]; 8];
        }
        // Directional modes 3..=8.
        _ => {
            let tf = tf_u32.map(|v| v as u16);
            let tr = tr_u32.map(|v| v as u16);
            let lf = lf_u32.map(|v| v as u16);
            crate::simd::intra_8x8_predict(mode, &tf, &tr, &lf, tl_f as u16, max, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod high_tests {
    use super::*;

    fn picture() -> Picture {
        let nals =
            rpv_core::bits::nal_units(include_bytes!("../tests/data/high8-intra8-cabac.h264"), 0)
                .unwrap();
        let sps = nals.iter().find(|n| n[0] & 31 == 7).unwrap();
        let mut sps = rpv_h264::syntax::parse_sps(sps).unwrap();
        sps.width_mbs = 3;
        sps.height_map_units = 2;
        let mut pic = Picture::new(&sps);
        for mb in &mut pic.mb {
            mb.slice = 0;
            mb.intra = true;
        }
        pic
    }

    #[test]
    fn intra8_angular_negative_phase_accounts_for_both_coordinates() {
        let mut pic = picture();
        for k in 0..8 {
            pic.luma[(16 + k) * pic.stride + 15] = 20 * (k as u16 + 1);
            pic.luma[15 * pic.stride + 16 + k] = 20 * (k as u16 + 1);
        }
        assert_eq!(predict_8x8(&pic, 0, 1, 1, 0, 5)[5][1], 40);
        assert_eq!(predict_8x8(&pic, 0, 1, 1, 0, 6)[1][5], 40);
    }

    #[test]
    fn intra8_top_right_inside_the_above_macroblock_is_available() {
        let mut pic = picture();
        // The upper-left 8x8 uses x=8 of the same macroblock above;
        // the absence of an above-right macroblock must not hide it.
        pic.luma[15 * pic.stride + 40] = 200;
        assert_eq!(predict_8x8(&pic, 0, 2, 1, 0, 0)[0][7], 50);
    }

    #[test]
    fn intra8_lower_left_uses_the_already_decoded_upper_right_block() {
        let mut pic = picture();
        pic.luma[7 * pic.stride + 40] = 200;
        assert_eq!(predict_8x8(&pic, 0, 2, 0, 2, 0)[0][7], 50);
    }

    #[test]
    fn intra8_diagonal_uses_the_filtered_corner() {
        let mut pic = picture();
        pic.luma[15 * pic.stride + 15] = 100;
        assert_eq!(predict_8x8(&pic, 0, 1, 1, 0, 4)[0][0], 38);
    }
}
