//! Deblocking filter process (spec clause 8.7).
//!
//! Runs after the entire picture is constructed ("performed on a macroblock
//! basis after the completion of the picture construction process prior to
//! deblocking filter process for the entire decoded picture"), in macroblock
//! address order: vertical edges left to right, then horizontal edges top to
//! bottom, luma before chroma, Cb before Cr.

use crate::picture::Picture;

/// Table 8-16: alpha as a function of indexA (8 bit).
const ALPHA: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 5, 6, 7, 8, 9, 10, 12, 13, 15, 17, 20,
    22, 25, 28, 32, 36, 40, 45, 50, 56, 63, 71, 80, 90, 101, 113, 127, 144, 162, 182, 203, 226,
    255, 255,
];

/// Table 8-16: beta as a function of indexB (8 bit).
const BETA: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 6, 6, 7, 7, 8, 8,
    9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 18, 18,
];

/// Table 8-17: tC0 as a function of indexA, rows bS 1..=3 (8 bit).
const TC0: [[u8; 52]; 3] = [
    [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1,
        1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 6, 6, 7, 8, 9, 10, 11, 13,
    ],
    [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1,
        1, 2, 2, 2, 2, 3, 3, 3, 4, 4, 5, 5, 6, 7, 8, 8, 10, 11, 12, 13, 15, 17,
    ],
    [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2,
        2, 3, 3, 3, 4, 4, 4, 5, 6, 6, 7, 8, 9, 10, 11, 13, 14, 16, 18, 20, 23, 25,
    ],
];

/// Thresholds for one 4-sample set across an edge (clause 8.7.2.2).
struct Thresholds {
    alpha: i32,
    beta: i32,
    tc0: i32,
    /// Largest representable sample of the plane being filtered.
    max: i32,
}

fn thresholds(b_s: u8, qp_avg: i32, alpha_off: i8, beta_off: i8, max: i32) -> Thresholds {
    // Macroblocks retain QP' for reconstruction. Equations 8-453..462
    // index tables with QP and scale thresholds to the coded depth.
    let depth_offset = (max + 1).trailing_zeros().saturating_sub(8);
    let qp_avg = qp_avg - 6 * depth_offset as i32;
    let scale = 1 << depth_offset;
    // FilterOffsetA/B are twice the parsed slice offsets (clause 7.4.3).
    let index_a = (qp_avg + 2 * alpha_off as i32).clamp(0, 51) as usize;
    let index_b = (qp_avg + 2 * beta_off as i32).clamp(0, 51) as usize;
    Thresholds {
        alpha: ALPHA[index_a] as i32 * scale,
        beta: BETA[index_b] as i32 * scale,
        tc0: if (1..4).contains(&b_s) {
            TC0[(b_s - 1) as usize][index_a] as i32 * scale
        } else {
            0
        },
        max,
    }
}

/// Filtering process for one set of samples (clauses 8.7.2.3, 8.7.2.4).
/// `p`/`q` hold p0..p3 / q0..q3; only p0..p2 and q0..q2 change. All
/// conditions and midpoints reference the unfiltered input samples, so the
/// inputs are kept separately from the mutated array slots.
fn filter_set(p: &mut [i32; 4], q: &mut [i32; 4], b_s: u8, t: &Thresholds, chroma: bool) {
    if b_s == 0 || t.alpha == 0 || t.beta == 0 {
        return;
    }
    let abs = |a: i32, b: i32| (a - b).abs();
    let max = t.max;
    let clip = |v: i32| v.clamp(0, max);
    // filterSamplesFlag, equation 8-460.
    if abs(p[0], q[0]) >= t.alpha || abs(p[1], p[0]) >= t.beta || abs(q[1], q[0]) >= t.beta {
        return;
    }
    let (p0, p1, p2, p3) = (p[0], p[1], p[2], p[3]);
    let (q0, q1, q2, q3) = (q[0], q[1], q[2], q[3]);
    let (ap, aq) = (abs(p[2], p[0]), abs(q[2], q[0]));
    if b_s < 4 {
        // Clause 8.7.2.3.
        let tc = if chroma {
            // chromaStyleFilteringFlag is 1 for ChromaArrayType 1 (equation
            // 8-466).
            t.tc0 + 1
        } else {
            t.tc0 + i32::from(ap < t.beta) + i32::from(aq < t.beta)
        };
        // p1'/q1' first, from the input p0/q0 (equations 8-470 and 8-472).
        if !chroma && ap < t.beta {
            let d = (p2 + ((p0 + q0 + 1) >> 1) - (p1 << 1)) >> 1;
            p[1] = clip(p1 + d.clamp(-t.tc0, t.tc0));
        }
        if !chroma && aq < t.beta {
            let d = (q2 + ((p0 + q0 + 1) >> 1) - (q1 << 1)) >> 1;
            q[1] = clip(q1 + d.clamp(-t.tc0, t.tc0));
        }
        let delta = (((q0 - p0) << 2) + (p1 - q1) + 4) >> 3;
        let delta = delta.clamp(-tc, tc);
        p[0] = clip(p0 + delta);
        q[0] = clip(q0 - delta);
    } else if chroma {
        // Clause 8.7.2.4 with chromaStyleFilteringFlag = 1: only p0/q0,
        // from the input samples.
        p[0] = clip((2 * p1 + p0 + q1 + 2) >> 2);
        q[0] = clip((2 * q1 + q0 + p1 + 2) >> 2);
    } else {
        // Clause 8.7.2.4 for luma, both sides conditioned on the input
        // samples (equations 8-476 and 8-483).
        if ap < t.beta && (p0 - q0).abs() < ((t.alpha >> 2) + 2) {
            p[0] = clip((p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3);
            p[1] = clip((p2 + p1 + p0 + q0 + 2) >> 2);
            p[2] = clip((2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3);
        } else {
            p[0] = clip((2 * p1 + p0 + q1 + 2) >> 2);
        }
        if aq < t.beta && (p0 - q0).abs() < ((t.alpha >> 2) + 2) {
            q[0] = clip((p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3);
            q[1] = clip((p0 + q0 + q1 + q2 + 2) >> 2);
            q[2] = clip((2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3);
        } else {
            q[0] = clip((2 * q1 + q0 + p1 + 2) >> 2);
        }
    }
}

/// Filters one edge: four segments of `per_group` positions, each with its
/// own `b_s` entry. For a vertical edge `edge` is the column and `start`
/// the first row; for a horizontal edge `edge` is the row and `start` the
/// first column.
#[allow(clippy::too_many_arguments)]
fn filter_edge(
    plane: &mut [u16],
    stride: usize,
    edge: usize,
    start: usize,
    vertical: bool,
    per_group: usize,
    b_s: &[u8; 4],
    qp_avg: i32,
    alpha_off: i8,
    beta_off: i8,
    sample_max: i32,
    chroma: bool,
) {
    if b_s.iter().all(|&b| b == 0) {
        return;
    }
    let t = [1, 2, 3, 4].map(|b| thresholds(b, qp_avg, alpha_off, beta_off, sample_max));
    let n = 4 * per_group;
    if vertical {
        for g in 0..4 {
            let b_s = b_s[g];
            if b_s == 0 {
                continue;
            }
            let t = &t[(b_s - 1) as usize];
            for pos in 0..per_group {
                let at = (start + g * per_group + pos) * stride + edge;
                // p3 p2 p1 p0 | q0 q1 q2 q3 of one row.
                let seg = &mut plane[at - 4..at + 4];
                let mut p = [3, 2, 1, 0].map(|i| i32::from(seg[i]));
                let mut q = [4, 5, 6, 7].map(|i| i32::from(seg[i]));
                filter_set(&mut p, &mut q, b_s, t, chroma);
                for i in 0..3 {
                    seg[3 - i] = p[i] as u16;
                    seg[4 + i] = q[i] as u16;
                }
            }
        }
        return;
    }
    // Horizontal edge: rows p3..p0 above the edge and q0..q3 below,
    // each limited to the `n` filtered columns.
    let (above, below) = plane.split_at_mut(edge * stride);
    let mut above = above[(edge - 4) * stride..].chunks_exact_mut(stride);
    let mut below = below[..4 * stride].chunks_exact_mut(stride);
    let rows: [&mut [u16]; 8] = std::array::from_fn(|i| {
        let row = if i < 4 { above.next() } else { below.next() };
        &mut row.expect("four rows on each side of an edge")[start..start + n]
    });
    for g in 0..4 {
        let b_s = b_s[g];
        if b_s == 0 {
            continue;
        }
        let t = &t[(b_s - 1) as usize];
        #[allow(clippy::needless_range_loop)] // `col` indexes eight rows
        for col in g * per_group..(g + 1) * per_group {
            let mut p = [3, 2, 1, 0].map(|i| i32::from(rows[i][col]));
            let mut q = [4, 5, 6, 7].map(|i| i32::from(rows[i][col]));
            filter_set(&mut p, &mut q, b_s, t, chroma);
            for i in 0..3 {
                rows[3 - i][col] = p[i] as u16;
                rows[4 + i][col] = q[i] as u16;
            }
        }
    }
}

/// QPC of one macroblock luma QP for a chroma component (clause 8.7.2.2
/// with 8.5.8); I_PCM macroblocks stored QP 0 already. The 8-bit table
/// plus the depth offset covers bit depths above 8.
fn chroma_qp(qp: i32, offset: i32, bd: i32) -> i32 {
    crate::transform::chroma_qp(qp - bd + offset, bd)
}

/// Boundary strength of one pair of 4x4 blocks across an edge (clause
/// 8.7.2.1, as the software oracle derives it): 4 or 3 with intra blocks,
/// 2 when either block has coefficients, otherwise 1 when the blocks use
/// different reference pictures or motion vectors and 0 when they match.
/// For B slices both lists participate, with the reference identity
/// comparison falling back to the swapped lists before the vectors.
fn boundary_strength(
    pic: &Picture,
    cur: usize,
    other: usize,
    mb_boundary: bool,
    b_slice: bool,
) -> u8 {
    if pic.mb[cur / 16].intra || pic.mb[other / 16].intra {
        return if mb_boundary { 4 } else { 3 };
    }
    let coded = |block: usize| {
        let mb = &pic.mb[block / 16];
        if mb.transform8 {
            // Equation 8-440 tests the entire 8x8 transform block,
            // not the interleaved CAVLC segment's TotalCoeff.
            mb.cbp8 & (1 << ((block % 16) / 4)) != 0
        } else {
            mb.nnz[block % 16] != 0
        }
    };
    if coded(cur) || coded(other) {
        return 2;
    }
    u8::from(check_mv(&pic.motion[cur], &pic.motion[other], b_slice))
}

/// The motion comparison of the oracle's loop filter: different reference
/// pictures or motion vectors (4 quarter samples or more) set the flag,
/// with B slices checking both lists and the swapped pair.
fn check_mv(m: &crate::picture::Motion, n: &crate::picture::Motion, b_slice: bool) -> bool {
    let ref_value = |pred: bool, id: u16| if pred { id } else { u16::MAX };
    let diff = |a: i16, b: i16| (a as i32 - b as i32).abs() >= 4;
    let mut v = ref_value(m.pred[0], m.refid[0]) != ref_value(n.pred[0], n.refid[0]);
    if !v && m.pred[0] {
        v = diff(m.mv[0][0], n.mv[0][0]) || diff(m.mv[0][1], n.mv[0][1]);
    }
    if b_slice {
        if !v {
            v = ref_value(m.pred[1], m.refid[1]) != ref_value(n.pred[1], n.refid[1])
                || diff(m.mv[1][0], n.mv[1][0])
                || diff(m.mv[1][1], n.mv[1][1]);
        }
        if v {
            // Bipredicted blocks referencing the same two pictures
            // through swapped lists are not different.
            if ref_value(m.pred[0], m.refid[0]) != ref_value(n.pred[1], n.refid[1])
                || ref_value(m.pred[1], m.refid[1]) != ref_value(n.pred[0], n.refid[0])
            {
                return true;
            }
            return diff(m.mv[0][0], n.mv[1][0])
                || diff(m.mv[0][1], n.mv[1][1])
                || diff(m.mv[1][0], n.mv[0][0])
                || diff(m.mv[1][1], n.mv[0][1]);
        }
    }
    v
}

/// The four boundary strengths of one luma edge of macroblock `mb`: the
/// segments top to bottom for a vertical edge, left to right for a
/// horizontal one. `edge` 0 is the macroblock boundary, 1 to 3 internal;
/// the caller filters macroblock boundaries only inside the picture.
fn edge_bs(pic: &Picture, mb: usize, vertical: bool, edge: usize) -> [u8; 4] {
    let width_mbs = pic.width_mbs;
    let b_slice = pic.slices[pic.mb[mb].slice as usize].b_slice;
    let mut out = [0u8; 4];
    for (seg, value) in out.iter_mut().enumerate() {
        // The blocks adjacent to edge segment `seg` follow the
        // luma4x4BlkIdx layout of Figure 6-10, not raster order.
        let p = 4 * seg;
        let idx = crate::intra::luma_block_idx;
        let (cur_block, other_block) = if vertical {
            (
                idx(edge * 4, p),
                if edge == 0 {
                    (mb - 1) * 16 + idx(12, p)
                } else {
                    mb * 16 + idx(edge * 4 - 4, p)
                },
            )
        } else if edge == 0 {
            (idx(p, 0), (mb - width_mbs) * 16 + idx(p, 12))
        } else {
            (idx(p, edge * 4), mb * 16 + idx(p, edge * 4 - 4))
        };
        *value = boundary_strength(pic, mb * 16 + cur_block, other_block, edge == 0, b_slice);
    }
    out
}

/// The edges of one macroblock in luma geometry: the boundary
/// strengths of the left/top macroblock edges (None when not filtered)
/// and of the three internal edges per direction.
struct MbEdges<'a> {
    x0: usize,
    y0: usize,
    left: Option<&'a [u8; 4]>,
    top: Option<&'a [u8; 4]>,
    internal: bool,
    transform8: bool,
    vertical: &'a [[u8; 4]; 3],
    horizontal: &'a [[u8; 4]; 3],
    alpha: i8,
    beta: i8,
    max: i32,
}

/// Filters the luma edges of one macroblock in `plane` (clause 8.7 steps
/// a to d): vertical edges left to right, then horizontal edges top to
/// bottom. `qps` are the averaged QP of the left edge, the macroblock QP
/// for internal edges and the averaged QP of the top edge. With the 8x8
/// transform the internal edges exist at the 8x8 block boundaries only.
fn filter_luma_edges(plane: &mut [u16], stride: usize, e: &MbEdges, qps: [i32; 3]) {
    let internal: &[usize] = if !e.internal {
        &[]
    } else if e.transform8 {
        &[1]
    } else {
        &[0, 1, 2]
    };
    if let Some(bs) = e.left {
        filter_edge(
            plane, stride, e.x0, e.y0, true, 4, bs, qps[0], e.alpha, e.beta, e.max, false,
        );
    }
    for &i in internal {
        filter_edge(
            plane,
            stride,
            e.x0 + 4 * (i + 1),
            e.y0,
            true,
            4,
            &e.vertical[i],
            qps[1],
            e.alpha,
            e.beta,
            e.max,
            false,
        );
    }
    if let Some(bs) = e.top {
        filter_edge(
            plane, stride, e.y0, e.x0, false, 4, bs, qps[2], e.alpha, e.beta, e.max, false,
        );
    }
    for &i in internal {
        filter_edge(
            plane,
            stride,
            e.y0 + 4 * (i + 1),
            e.x0,
            false,
            4,
            &e.horizontal[i],
            qps[1],
            e.alpha,
            e.beta,
            e.max,
            false,
        );
    }
}

/// Deblocks the macroblocks of row `mb_y` in address order. Filtering
/// the row reads and writes the three bottom sample rows of the row above
/// (already deblocked) and must precede the construction of no sample it
/// changes: the caller runs it once the row below has been constructed,
/// since intra prediction reads unfiltered samples.
pub fn deblock_row(pic: &mut Picture, mb_y: usize, chroma_offsets: [i32; 2]) {
    let stride = pic.stride;
    let chroma_stride = pic.chroma_stride;
    for mb in mb_y * pic.width_mbs..(mb_y + 1) * pic.width_mbs {
        let mb_x = mb % pic.width_mbs;
        let slice_idx = pic.mb[mb].slice as usize;
        let slice = &pic.slices[slice_idx];
        let disable = slice.disable;
        let internal = disable != 1;
        // Clause 8.7 step 2: availability per clause 6.4.8 (same slice).
        let same_left = mb_x > 0 && pic.mb[mb - 1].slice == pic.mb[mb].slice;
        let same_top = mb_y > 0 && pic.mb[mb - pic.width_mbs].slice == pic.mb[mb].slice;
        let filter_left = mb_x > 0
            && match disable {
                1 => false,
                2 => same_left,
                _ => true,
            };
        let filter_top = mb_y > 0
            && match disable {
                1 => false,
                2 => same_top,
                _ => true,
            };
        let (alpha, beta) = (slice.alpha, slice.beta);
        let max = pic.sample_max();
        let bd = pic.qp_bd_offset();
        let qp = pic.mb[mb].qp as i32;
        let qp_left = pic.mb[mb - if mb_x > 0 { 1 } else { 0 }].qp as i32;
        let qp_top = pic.mb[mb - if mb_y > 0 { pic.width_mbs } else { 0 }].qp as i32;
        let avg_l = (qp_left + qp + 1) >> 1;
        let avg_t = (qp_top + qp + 1) >> 1;
        let (x0, y0) = (mb_x * 16, mb_y * 16);
        let mut bs_left = [4u8; 4];
        let mut bs_top = [4u8; 4];
        if filter_left {
            bs_left = edge_bs(pic, mb, true, 0);
        }
        if filter_top {
            bs_top = edge_bs(pic, mb, false, 0);
        }
        let transform8 = pic.mb[mb].transform8;
        // Only the internal edges some plane filters: with the 8x8
        // transform luma (and 4:2:0/4:4:4 chroma) uses the middle edges,
        // while 4:2:2 chroma filters every horizontal one.
        let chroma422 = pic.chroma_mb_height == 16 && !pic.chroma444;
        let mut bs_v = [[0u8; 4]; 3];
        let mut bs_h = [[0u8; 4]; 3];
        if internal {
            for edge in 1..=3 {
                if !transform8 || edge == 2 {
                    bs_v[edge - 1] = edge_bs(pic, mb, true, edge);
                }
                if !transform8 || edge == 2 || chroma422 {
                    bs_h[edge - 1] = edge_bs(pic, mb, false, edge);
                }
            }
        }
        let edges = MbEdges {
            x0,
            y0,
            left: filter_left.then_some(&bs_left),
            top: filter_top.then_some(&bs_top),
            internal,
            transform8,
            vertical: &bs_v,
            horizontal: &bs_h,
            alpha,
            beta,
            max,
        };
        filter_luma_edges(&mut pic.luma, stride, &edges, [avg_l, qp, avg_t]);
        if pic.chroma444 {
            // 4:4:4 chroma edges follow the luma edges, transform size
            // included, with the luma-style filter (equation 8-450) and
            // the QPC of each component (clause 8.7.2.2).
            let chroma = |q: i32, offset: i32| chroma_qp(q, offset, bd);
            for (comp, &offset) in chroma_offsets.iter().enumerate() {
                let qp_c = chroma(qp, offset);
                let qps = [
                    (chroma(qp_left, offset) + qp_c + 1) >> 1,
                    qp_c,
                    (chroma(qp_top, offset) + qp_c + 1) >> 1,
                ];
                let plane = if comp == 0 { &mut pic.cb } else { &mut pic.cr };
                filter_luma_edges(plane, stride, &edges, qps);
            }
            continue;
        }
        // e: chroma, per component: vertical left, vertical internal at
        // the middle, horizontal top, horizontal internal at the middle.
        // Each chroma edge has four groups of two samples, sharing the
        // boundary strengths of the co-located luma edge segments.
        let chroma_height = pic.chroma_mb_height;
        let (cx, cy) = (mb_x * 8, mb_y * chroma_height);
        let bs_mid_v = bs_v[1];
        let bs_horizontal = bs_h;
        for (comp, &offset) in chroma_offsets.iter().enumerate() {
            let plane = if comp == 0 { &mut pic.cb } else { &mut pic.cr };
            if filter_left {
                let avg = (chroma_qp(qp_left, offset, bd) + chroma_qp(qp, offset, bd) + 1) >> 1;
                filter_edge(
                    plane,
                    chroma_stride,
                    cx,
                    cy,
                    true,
                    chroma_height / 4,
                    &bs_left,
                    avg,
                    alpha,
                    beta,
                    max,
                    true,
                );
            }
            if internal {
                let avg = chroma_qp(qp, offset, bd);
                filter_edge(
                    plane,
                    chroma_stride,
                    cx + 4,
                    cy,
                    true,
                    chroma_height / 4,
                    &bs_mid_v,
                    avg,
                    alpha,
                    beta,
                    max,
                    true,
                );
            }
            if filter_top {
                let avg = (chroma_qp(qp_top, offset, bd) + chroma_qp(qp, offset, bd) + 1) >> 1;
                filter_edge(
                    plane,
                    chroma_stride,
                    cy,
                    cx,
                    false,
                    2,
                    &bs_top,
                    avg,
                    alpha,
                    beta,
                    max,
                    true,
                );
            }
            if internal {
                let avg = chroma_qp(qp, offset, bd);
                for (edge, bs) in bs_horizontal.iter().enumerate() {
                    if chroma_height == 8 && edge != 1 {
                        continue;
                    }
                    filter_edge(
                        plane,
                        chroma_stride,
                        cy + (edge + 1) * chroma_height / 4,
                        cx,
                        false,
                        2,
                        bs,
                        avg,
                        alpha,
                        beta,
                        max,
                        true,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod high_depth_tests {
    use super::*;

    #[test]
    fn high10_thresholds_use_unprimed_qp_and_scaled_tables() {
        let t = thresholds(2, 40 + 12, 0, 0, 1023);
        assert_eq!(t.alpha, i32::from(ALPHA[40]) * 4);
        assert_eq!(t.beta, i32::from(BETA[40]) * 4);
        assert_eq!(t.tc0, i32::from(TC0[1][40]) * 4);
        assert_eq!(chroma_qp(12, -12, 12), 0);
    }
}
