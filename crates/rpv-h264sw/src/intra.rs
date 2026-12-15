//! Intra prediction for I macroblocks (spec clauses 8.3.1-8.3.5).
//!
//! All block indexing follows the scan of Figure 6-10 (`luma4x4BlkIdx`).
//! Availability follows clause 6.4.8: a neighbouring macroblock is unavailable
//! when it is outside the picture or in a different slice;
//! `constrained_intra_pred_flag` additionally excludes inter macroblocks.

use crate::picture::Picture;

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

/// The 4x4 luma prediction of one block; `mode` is `Intra4x4PredMode`.
pub fn predict_4x4(
    pic: &Picture,
    plane: usize,
    mb_x: usize,
    mb_y: usize,
    blk: usize,
    mode: u8,
) -> [[u16; 4]; 4] {
    let samples = pic.plane(plane);
    let (bx, by) = LUMA_BLOCK_POS[blk];
    let x0 = mb_x * 16;
    let y0 = mb_y * 16;
    let idx = blk;
    let avail = pic.availability(mb_x, mb_y);
    // Sample accessor for positions relative to the block (clause 6.4.12
    // with Table 6-3): macroblock-relative coordinates select the neighbour,
    // picture-absolute coordinates read the sample.
    let sample = |x: isize, y: isize| -> Option<u16> {
        let (rx, ry) = (bx as isize + x, by as isize + y);
        // CurrMbAddr.
        if (0..16).contains(&rx) && (0..16).contains(&ry) {
            let at = (y0 + ry as usize) * pic.stride + x0 + rx as usize;
            return Some(samples[at]);
        }
        // mbAddrD, above-left.
        if rx < 0 && ry < 0 {
            return avail
                .topleft
                .then(|| samples[(y0 - 1) * pic.stride + x0 - 1]);
        }
        // mbAddrA, left.
        if rx < 0 {
            return avail
                .left
                .then(|| samples[(y0 + ry as usize) * pic.stride + x0 - 1]);
        }
        // mbAddrB, above (macroblock columns 0..15).
        if ry < 0 && rx < 16 {
            return avail
                .top
                .then(|| samples[(y0 - 1) * pic.stride + x0 + rx as usize]);
        }
        // mbAddrC, above-right; only reachable for the top-right block.
        if ry < 0 {
            debug_assert!(idx == 5);
            return avail
                .top_right
                .then(|| samples[(y0 - 1) * pic.stride + x0 + rx as usize]);
        }
        // Right and below neighbours are never available (Table 6-3).
        None
    };
    // Top samples p[0..7, -1] with the top-right substitution rule.
    let mut top = [0u16; 8];
    let mut top_ok = [false; 8];
    for i in 0..4 {
        if let Some(v) = sample(i as isize, -1) {
            top[i] = v;
            top_ok[i] = true;
        }
    }
    for i in 4..8 {
        // Blocks 3, 7, 11, 13 and 15 never use real top-right samples
        // (clause 8.3.1.2 last marking rule; blocks 7, 11 and 15 have none by
        // clause 6.4.12); block 5 reads them from the macroblock above-right.
        if ![3usize, 7, 11, 13, 15].contains(&idx)
            && let Some(v) = sample(i as isize, -1)
        {
            top[i] = v;
            top_ok[i] = true;
        }
    }
    if top_ok[4..8].iter().all(|ok| !ok) && top_ok[3] {
        for i in 4..8 {
            top[i] = top[3];
            top_ok[i] = true;
        }
    }
    let mut left = [0u16; 4];
    let mut left_ok = [false; 4];
    for (i, slot) in left.iter_mut().enumerate() {
        if let Some(v) = sample(-1, i as isize) {
            *slot = v;
            left_ok[i] = true;
        }
    }
    let topleft = sample(-1, -1);
    let p = |x: isize, y: isize| -> u32 {
        match (x, y) {
            (x, -1) if (0..8).contains(&x) => u32::from(top[x as usize]),
            (-1, y) if (0..4).contains(&y) => u32::from(left[y as usize]),
            (-1, -1) => u32::from(topleft.unwrap_or(0)),
            _ => unreachable!("validated modes only read gathered samples"),
        }
    };
    let top4 = top_ok[..4].iter().all(|ok| *ok);
    let top8 = top_ok.iter().all(|ok| *ok);
    let left4 = left_ok.iter().all(|ok| *ok);
    let diag = top4 && left4 && topleft.is_some();
    // Mode validity per the "shall be used only when" clauses; the reference
    // decoder falls back to DC for invalid combinations.
    let mode = match mode {
        0 if !top4 => 2,
        1 | 8 if !left4 => 2,
        3 | 7 if !top8 => 2,
        4..=6 if !diag => 2,
        _ => mode,
    };
    let mut out = [[0u16; 4]; 4];
    for y in 0..4usize {
        for x in 0..4usize {
            let (x, y) = (x as isize, y as isize);
            out[y as usize][x as usize] = match mode {
                // Vertical, 8-46.
                0 => p(x, -1) as u16,
                // Horizontal, 8-47.
                1 => p(-1, y) as u16,
                // DC, 8-48 to 8-51.
                2 => {
                    if top4 && left4 {
                        ((p(0, -1)
                            + p(1, -1)
                            + p(2, -1)
                            + p(3, -1)
                            + p(-1, 0)
                            + p(-1, 1)
                            + p(-1, 2)
                            + p(-1, 3)
                            + 4)
                            >> 3) as u16
                    } else if left4 {
                        ((p(-1, 0) + p(-1, 1) + p(-1, 2) + p(-1, 3) + 2) >> 2) as u16
                    } else if top4 {
                        ((p(0, -1) + p(1, -1) + p(2, -1) + p(3, -1) + 2) >> 2) as u16
                    } else {
                        (1u32 << (pic.depth - 1)) as u16
                    }
                }
                // Diagonal down-left, 8-52 and 8-53.
                3 => {
                    if x == 3 && y == 3 {
                        ((p(6, -1) + 3 * p(7, -1) + 2) >> 2) as u16
                    } else {
                        let k = x + y;
                        ((p(k, -1) + 2 * p(k + 1, -1) + p(k + 2, -1) + 2) >> 2) as u16
                    }
                }
                // Diagonal down-right, 8-54 to 8-56.
                4 => {
                    if x > y {
                        let k = x - y;
                        ((p(k - 2, -1) + 2 * p(k - 1, -1) + p(k, -1) + 2) >> 2) as u16
                    } else if x < y {
                        let k = y - x;
                        ((p(-1, k - 2) + 2 * p(-1, k - 1) + p(-1, k) + 2) >> 2) as u16
                    } else {
                        ((p(0, -1) + 2 * p(-1, -1) + p(-1, 0) + 2) >> 2) as u16
                    }
                }
                // Vertical-right, 8-57 to 8-60.
                5 => {
                    let z = 2 * x - y;
                    if z == 0 || z == 2 || z == 4 || z == 6 {
                        let k = x - (y >> 1);
                        ((p(k - 1, -1) + p(k, -1) + 1) >> 1) as u16
                    } else if z == 1 || z == 3 || z == 5 {
                        let k = x - (y >> 1);
                        ((p(k - 2, -1) + 2 * p(k - 1, -1) + p(k, -1) + 2) >> 2) as u16
                    } else if z == -1 {
                        ((p(-1, 0) + 2 * p(-1, -1) + p(0, -1) + 2) >> 2) as u16
                    } else {
                        ((p(-1, y - 1) + 2 * p(-1, y - 2) + p(-1, y - 3) + 2) >> 2) as u16
                    }
                }
                // Horizontal-down, 8-61 to 8-64.
                6 => {
                    let z = 2 * y - x;
                    if z == 0 || z == 2 || z == 4 || z == 6 {
                        let k = y - (x >> 1);
                        ((p(-1, k - 1) + p(-1, k) + 1) >> 1) as u16
                    } else if z == 1 || z == 3 || z == 5 {
                        let k = y - (x >> 1);
                        ((p(-1, k - 2) + 2 * p(-1, k - 1) + p(-1, k) + 2) >> 2) as u16
                    } else if z == -1 {
                        ((p(-1, 0) + 2 * p(-1, -1) + p(0, -1) + 2) >> 2) as u16
                    } else {
                        ((p(x - 1, -1) + 2 * p(x - 2, -1) + p(x - 3, -1) + 2) >> 2) as u16
                    }
                }
                // Vertical-left, 8-65 and 8-66.
                7 => {
                    let k = x + (y >> 1);
                    if y == 0 || y == 2 {
                        ((p(k, -1) + p(k + 1, -1) + 1) >> 1) as u16
                    } else {
                        ((p(k, -1) + 2 * p(k + 1, -1) + p(k + 2, -1) + 2) >> 2) as u16
                    }
                }
                // Horizontal-up, 8-67 to 8-70.
                _ => {
                    let z = x + 2 * y;
                    if z == 0 || z == 2 || z == 4 {
                        let k = y + (x >> 1);
                        ((p(-1, k) + p(-1, k + 1) + 1) >> 1) as u16
                    } else if z == 1 || z == 3 {
                        let k = y + (x >> 1);
                        ((p(-1, k) + 2 * p(-1, k + 1) + p(-1, k + 2) + 2) >> 2) as u16
                    } else if z == 5 {
                        ((p(-1, 2) + 3 * p(-1, 3) + 2) >> 2) as u16
                    } else {
                        p(-1, 3) as u16
                    }
                }
            };
        }
    }
    out
}

/// The 16x16 luma prediction of an Intra_16x16 macroblock.
pub fn predict_16x16(
    pic: &Picture,
    plane: usize,
    mb_x: usize,
    mb_y: usize,
    mode: u8,
) -> [[u16; 16]; 16] {
    let samples = pic.plane(plane);
    let x0 = mb_x * 16;
    let y0 = mb_y * 16;
    let avail = pic.availability(mb_x, mb_y);
    let sample = |x: isize, y: isize| -> Option<u16> {
        if (0..16).contains(&x) && (0..16).contains(&y) {
            return Some(samples[(y0 + y as usize) * pic.stride + x0 + x as usize]);
        }
        if x < 0 && y < 0 {
            return avail
                .topleft
                .then(|| samples[(y0 - 1) * pic.stride + x0 - 1]);
        }
        if x < 0 {
            return avail
                .left
                .then(|| samples[(y0 + y as usize) * pic.stride + x0 - 1]);
        }
        avail
            .top
            .then(|| samples[(y0 - 1) * pic.stride + x0 + x as usize])
    };
    let top_ok = avail.top;
    let left_ok = avail.left;
    let mut out = [[0u16; 16]; 16];
    match mode {
        // Vertical, 8-116.
        0 if top_ok => {
            for row in &mut out {
                for (x, slot) in row.iter_mut().enumerate() {
                    *slot = sample(x as isize, -1).unwrap();
                }
            }
        }
        // Horizontal, 8-117.
        1 if left_ok => {
            for (y, row) in out.iter_mut().enumerate() {
                for slot in row.iter_mut() {
                    *slot = sample(-1, y as isize).unwrap();
                }
            }
        }
        // Plane, 8-122 to 8-127; requires the full border including the corner.
        3 if top_ok && left_ok && sample(-1, -1).is_some() => {
            let a = 16 * (sample(-1, 15).unwrap() as u32 + sample(15, -1).unwrap() as u32);
            let h: i32 = (0..8)
                .map(|i| {
                    (i + 1)
                        * (sample((8 + i) as isize, -1).unwrap() as i32
                            - sample((6 - i) as isize, -1).unwrap() as i32)
                })
                .sum();
            let v: i32 = (0..8)
                .map(|i| {
                    (i + 1)
                        * (sample(-1, (8 + i) as isize).unwrap() as i32
                            - sample(-1, (6 - i) as isize).unwrap() as i32)
                })
                .sum();
            let b = (5 * h + 32) >> 6;
            let c = (5 * v + 32) >> 6;
            for y in 0..16isize {
                for x in 0..16isize {
                    let value = (a as i32 + b * (x as i32 - 7) + c * (y as i32 - 7) + 16) >> 5;
                    out[y as usize][x as usize] = value.clamp(0, pic.sample_max()) as u16;
                }
            }
        }
        // DC, 8-118 to 8-121.
        _ => {
            let value = if top_ok && left_ok {
                ((0..16)
                    .map(|x| sample(x as isize, -1).unwrap() as u32)
                    .sum::<u32>()
                    + (0..16)
                        .map(|y| sample(-1, y as isize).unwrap() as u32)
                        .sum::<u32>()
                    + 16)
                    >> 5
            } else if left_ok {
                ((0..16)
                    .map(|y| sample(-1, y as isize).unwrap() as u32)
                    .sum::<u32>()
                    + 8)
                    >> 4
            } else if top_ok {
                ((0..16)
                    .map(|x| sample(x as isize, -1).unwrap() as u32)
                    .sum::<u32>()
                    + 8)
                    >> 4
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

/// The 8x8 chroma prediction of one chroma component.
pub fn predict_chroma(
    pic: &Picture,
    mb_x: usize,
    mb_y: usize,
    comp: usize,
    mode: u8,
) -> [[u16; 8]; 16] {
    let x0 = mb_x * 8;
    let height = pic.chroma_mb_height;
    let y0 = mb_y * height;
    let avail = pic.availability(mb_x, mb_y);
    let plane = if comp == 0 { &pic.cb } else { &pic.cr };
    let stride = pic.stride / 2;
    let sample = |x: isize, y: isize| -> Option<u16> {
        if (0..8).contains(&x) && (0..height as isize).contains(&y) {
            return Some(plane[(y0 + y as usize) * stride + x0 + x as usize]);
        }
        if x < 0 && y < 0 {
            return avail.topleft.then(|| plane[(y0 - 1) * stride + x0 - 1]);
        }
        if x < 0 {
            return avail
                .left
                .then(|| plane[(y0 + y as usize) * stride + x0 - 1]);
        }
        avail
            .top
            .then(|| plane[(y0 - 1) * stride + x0 + x as usize])
    };
    let top_ok = avail.top;
    let left_ok = avail.left;
    let mut out = [[0u16; 8]; 16];
    match mode {
        // Horizontal, 8-142.
        1 if left_ok => {
            for (y, row) in out.iter_mut().take(height).enumerate() {
                for slot in row.iter_mut() {
                    *slot = sample(-1, y as isize).unwrap();
                }
            }
        }
        // Vertical, 8-143.
        2 if top_ok => {
            for row in out.iter_mut().take(height) {
                for (x, slot) in row.iter_mut().enumerate() {
                    *slot = sample(x as isize, -1).unwrap();
                }
            }
        }
        // Plane, 8-144 to 8-149 (ChromaArrayType 1: xCF = yCF = 0).
        3 if top_ok && left_ok && sample(-1, -1).is_some() => {
            let half = height as i32 / 2;
            let a = 16
                * (sample(-1, height as isize - 1).unwrap() as u32 + sample(7, -1).unwrap() as u32);
            let h: i32 = (0..4)
                .map(|i| {
                    (i + 1)
                        * (sample((4 + i) as isize, -1).unwrap() as i32
                            - sample((2 - i) as isize, -1).unwrap() as i32)
                })
                .sum();
            let v: i32 = (0..half)
                .map(|i| {
                    (i + 1)
                        * (sample(-1, (half + i) as isize).unwrap() as i32
                            - sample(-1, (half - 2 - i) as isize).unwrap() as i32)
                })
                .sum();
            let b = (34 * h + 32) >> 6;
            let c = ((if height == 16 { 5 } else { 34 }) * v + 32) >> 6;
            for y in 0..height as isize {
                for x in 0..8isize {
                    let value =
                        (a as i32 + b * (x as i32 - 3) + c * (y as i32 - half + 1) + 16) >> 5;
                    out[y as usize][x as usize] = value.clamp(0, pic.sample_max()) as u16;
                }
            }
        }
        // DC, 8-132 to 8-141, per 4x4 chroma block. The neighbours are
        // segments of the macroblock-external border: `p[x + xO, -1]` of the
        // row above and `p[-1, y + yO]` of the column to the left.
        _ => {
            for blk in 0..height / 2 {
                let (bx, by) = (if blk % 2 == 0 { 0 } else { 4 }, (blk / 2) * 4);
                let top = |x: usize| sample(bx as isize + x as isize, -1);
                let left = |y: usize| sample(-1, by as isize + y as isize);
                // A neighbour segment counts only when all four samples
                // exist; the sums below are read only in that case.
                fn gather(get: impl Fn(usize) -> Option<u16>) -> Option<[u16; 4]> {
                    Some([get(0)?, get(1)?, get(2)?, get(3)?])
                }
                let (tops, lefts) = (gather(&top), gather(&left));
                let (top_all, left_all) = (tops.is_some(), lefts.is_some());
                let tops = tops.unwrap_or_default();
                let lefts = lefts.unwrap_or_default();
                let value = if bx == 0 && by == 0 || bx > 0 && by > 0 {
                    match (top_all, left_all) {
                        (true, true) => {
                            ((tops.iter().map(|&s| u32::from(s)).sum::<u32>()
                                + lefts.iter().map(|&s| u32::from(s)).sum::<u32>()
                                + 4)
                                >> 3) as u16
                        }
                        (false, true) => {
                            ((lefts.iter().map(|&s| u32::from(s)).sum::<u32>() + 2) >> 2) as u16
                        }
                        (true, false) => {
                            ((tops.iter().map(|&s| u32::from(s)).sum::<u32>() + 2) >> 2) as u16
                        }
                        (false, false) => (1u32 << (pic.depth_chroma - 1)) as u16,
                    }
                } else if bx > 0 {
                    // Top row, right column block: prefer the top samples.
                    if top_all {
                        ((tops.iter().map(|&s| u32::from(s)).sum::<u32>() + 2) >> 2) as u16
                    } else if left_all {
                        ((lefts.iter().map(|&s| u32::from(s)).sum::<u32>() + 2) >> 2) as u16
                    } else {
                        (1u32 << (pic.depth_chroma - 1)) as u16
                    }
                } else {
                    // Left column, bottom row block: prefer the left samples.
                    if left_all {
                        ((lefts.iter().map(|&s| u32::from(s)).sum::<u32>() + 2) >> 2) as u16
                    } else if top_all {
                        ((tops.iter().map(|&s| u32::from(s)).sum::<u32>() + 2) >> 2) as u16
                    } else {
                        (1u32 << (pic.depth - 1)) as u16
                    }
                };
                for y in 0..4 {
                    for x in 0..4 {
                        out[by + y][bx + x] = value;
                    }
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
pub fn predict_8x8(
    pic: &Picture,
    plane: usize,
    mb_x: usize,
    mb_y: usize,
    blk: usize,
    mode: u8,
) -> [[u16; 8]; 8] {
    let samples = pic.plane(plane);
    let (bx, by) = (8 * (blk & 1), 8 * (blk >> 1));
    let x0 = mb_x * 16;
    let y0 = mb_y * 16;
    let avail = pic.availability(mb_x, mb_y);
    // Sample accessor over macroblock-relative coordinates (clause
    // 6.4.12): positions outside resolve to the left, above, above-left
    // and above-right macroblocks; positions inside are always decoded
    // (the 8x8 blocks decode in index order).
    let sample = |x: isize, y: isize| -> Option<u16> {
        if (0..16).contains(&x) && (0..16).contains(&y) {
            return Some(samples[(y0 + y as usize) * pic.stride + x0 + x as usize]);
        }
        if y < 0 && x >= 16 {
            return avail.top_right.then(|| {
                let at = (y0 - 1) * pic.stride + x0 + x as usize;
                samples[at]
            });
        }
        if y < 0 && x < 0 {
            return avail
                .topleft
                .then(|| samples[(y0 - 1) * pic.stride + x0 - 1]);
        }
        if x < 0 {
            return avail
                .left
                .then(|| samples[(y0 + y as usize) * pic.stride + x0 - 1]);
        }
        avail
            .top
            .then(|| samples[(y0 - 1) * pic.stride + x0 + x as usize])
    };
    // Region availability of this block: the top row of the lower
    // blocks and the left column of the right blocks sit inside the
    // current macroblock and are always decoded; the top-right region
    // exists for the upper-left block only, in the macroblock above.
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
    let raw = |x: isize, y: isize| -> u32 {
        sample(bx as isize + x, by as isize + y).map_or(0, u32::from)
    };
    // The top row: samples 0..7 above the block, 8..15 above its right
    // half. Without the top-right region the raw sample 7 substitutes
    // (unfiltered, clause 8.3.2.1).
    let mut topv = [0u32; 16];
    if top_ok {
        for (k, slot) in topv[..8].iter_mut().enumerate() {
            *slot = raw(k as isize, -1);
        }
    }
    if topright_ok {
        for (k, slot) in topv[8..].iter_mut().enumerate() {
            *slot = raw(8 + k as isize, -1);
        }
    }
    if !topright_ok {
        let last = topv[7];
        topv[8..].fill(last);
    }
    let leftv = [
        raw(-1, 0),
        raw(-1, 1),
        raw(-1, 2),
        raw(-1, 3),
        raw(-1, 4),
        raw(-1, 5),
        raw(-1, 6),
        raw(-1, 7),
    ];
    let tl = raw(-1, -1);
    // Filtered references with the corner substitutions.
    let tf = [
        ((if topleft_ok { tl } else { topv[0] }) + 2 * topv[0] + topv[1] + 2) >> 2,
        (topv[0] + 2 * topv[1] + topv[2] + 2) >> 2,
        (topv[1] + 2 * topv[2] + topv[3] + 2) >> 2,
        (topv[2] + 2 * topv[3] + topv[4] + 2) >> 2,
        (topv[3] + 2 * topv[4] + topv[5] + 2) >> 2,
        (topv[4] + 2 * topv[5] + topv[6] + 2) >> 2,
        (topv[5] + 2 * topv[6] + topv[7] + 2) >> 2,
        (topv[6] + 2 * topv[7] + topv[8] + 2) >> 2,
    ];
    let lf = [
        ((if topleft_ok { tl } else { leftv[0] }) + 2 * leftv[0] + leftv[1] + 2) >> 2,
        (leftv[0] + 2 * leftv[1] + leftv[2] + 2) >> 2,
        (leftv[1] + 2 * leftv[2] + leftv[3] + 2) >> 2,
        (leftv[2] + 2 * leftv[3] + leftv[4] + 2) >> 2,
        (leftv[3] + 2 * leftv[4] + leftv[5] + 2) >> 2,
        (leftv[4] + 2 * leftv[5] + leftv[6] + 2) >> 2,
        (leftv[5] + 2 * leftv[6] + leftv[7] + 2) >> 2,
        (leftv[6] + 3 * leftv[7] + 2) >> 2,
    ];
    let mut tr = [0u32; 8];
    if topright_ok {
        for k in 0..7 {
            tr[k] = (topv[7 + k] + 2 * topv[8 + k] + topv[9 + k] + 2) >> 2;
        }
        tr[7] = (topv[14] + 3 * topv[15] + 2) >> 2;
    } else {
        tr.fill(topv[7]);
    }
    let tl = match (top_ok, left_ok) {
        (true, true) => (topv[0] + 2 * tl + leftv[0] + 2) >> 2,
        (true, false) => (3 * tl + topv[0] + 2) >> 2,
        (false, true) => (3 * tl + leftv[0] + 2) >> 2,
        _ => tl,
    };
    let t = |k: isize| -> u32 {
        if k < 0 {
            tl
        } else if k < 8 {
            tf[k as usize]
        } else {
            tr[(k - 8) as usize]
        }
    };
    let l = |k: isize| -> u32 { if k < 0 { tl } else { lf[k as usize] } };
    // Mode validity: the modes that would read unavailable samples fall
    // back to DC (the reference decoder's check).
    let mode = match mode {
        0 if !top_ok => 2,
        1 if !left_ok => 2,
        3 | 7 if !top_ok => 2,
        4..=6 if !(top_ok && left_ok && topleft_ok) => 2,
        _ => mode,
    };
    let mid = 1u32 << (pic.depth - 1);
    let mut out = [[0u16; 8]; 8];
    for (y, row) in out.iter_mut().enumerate() {
        for (x, slot) in row.iter_mut().enumerate() {
            let value = match mode {
                // Vertical, 8-95.
                0 => t(x as isize),
                // Horizontal, 8-96.
                1 => l(y as isize),
                // DC over the filtered samples, per availability.
                2 => {
                    if top_ok && left_ok {
                        (tf.iter().sum::<u32>() + lf.iter().sum::<u32>() + 8) >> 4
                    } else if left_ok {
                        (lf.iter().sum::<u32>() + 4) >> 3
                    } else if top_ok {
                        (tf.iter().sum::<u32>() + 4) >> 3
                    } else {
                        mid
                    }
                }
                // Diagonal down-left, 8-97 and 8-98.
                3 => {
                    if x == 7 && y == 7 {
                        (t(14) + 3 * t(15) + 2) >> 2
                    } else {
                        let k = (x + y) as isize;
                        (t(k) + 2 * t(k + 1) + t(k + 2) + 2) >> 2
                    }
                }
                // Diagonal down-right, 8-99 to 8-101.
                4 => {
                    if x > y {
                        let k = (x - y) as isize;
                        (t(k - 2) + 2 * t(k - 1) + t(k) + 2) >> 2
                    } else if x < y {
                        let k = (y - x) as isize;
                        (l(k) + 2 * l(k - 1) + l(k - 2) + 2) >> 2
                    } else {
                        (t(0) + 2 * tl + l(0) + 2) >> 2
                    }
                }
                // Vertical-right, 8-102 to 8-105.
                5 => {
                    let z = 2 * x as isize - y as isize;
                    let k = x as isize - (y >> 1) as isize;
                    if z % 2 == 0 && z >= 0 {
                        (t(k - 1) + t(k) + 1) >> 1
                    } else if z % 2 != 0 && z > 0 {
                        (t(k - 2) + 2 * t(k - 1) + t(k) + 2) >> 2
                    } else if z == -1 {
                        (l(0) + 2 * tl + t(0) + 2) >> 2
                    } else {
                        // z < -1: the left column below the corner.
                        let ly = y as isize - 2 * x as isize;
                        (l(ly - 1) + 2 * l(ly - 2) + l(ly - 3) + 2) >> 2
                    }
                }
                // Horizontal-down, 8-106 to 8-109.
                6 => {
                    let z = 2 * y as isize - x as isize;
                    let k = y as isize - (x >> 1) as isize;
                    if z % 2 == 0 && z >= 0 {
                        (l(k - 1) + l(k) + 1) >> 1
                    } else if z % 2 != 0 && z > 0 {
                        (l(k - 2) + 2 * l(k - 1) + l(k) + 2) >> 2
                    } else if z == -1 {
                        (l(0) + 2 * tl + t(0) + 2) >> 2
                    } else {
                        // z < -1: the top row right of the corner.
                        let tx = x as isize - 2 * y as isize;
                        (t(tx - 1) + 2 * t(tx - 2) + t(tx - 3) + 2) >> 2
                    }
                }
                // Vertical-left, 8-110 and 8-111.
                7 => {
                    let k = (x + (y >> 1)) as isize;
                    if y % 2 == 0 {
                        (t(k) + t(k + 1) + 1) >> 1
                    } else {
                        (t(k) + 2 * t(k + 1) + t(k + 2) + 2) >> 2
                    }
                }
                // Horizontal-up, 8-112 to 8-115.
                _ => {
                    let z = x + 2 * y;
                    let k = (y + (x >> 1)) as isize;
                    if z % 2 == 0 && z <= 12 {
                        (l(k) + l(k + 1) + 1) >> 1
                    } else if z % 2 == 1 && z <= 11 {
                        (l(k) + 2 * l(k + 1) + l(k + 2) + 2) >> 2
                    } else if z == 13 {
                        (l(6) + 3 * l(7) + 2) >> 2
                    } else {
                        l(7)
                    }
                }
            };
            *slot = value.clamp(0, pic.sample_max() as u32) as u16;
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
