//! Deblocking filter process (spec clause 8.7).
//!
//! Runs after the entire picture is constructed ("performed on a macroblock
//! basis after the completion of the picture construction process prior to
//! deblocking filter process for the entire decoded picture"), in macroblock
//! address order: vertical edges left to right, then horizontal edges top to
//! bottom, luma before chroma, Cb before Cr.

use crate::picture::{Motion, Picture};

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
#[cfg(test)]
struct Thresholds {
    alpha: i32,
    beta: i32,
    tc0: i32,
    /// Largest representable sample of the plane being filtered.
    max: i32,
}

/// indexA, indexB and the threshold scale of an edge with averaged QP' `qp_avg` (equations
/// 8-453..462).
#[inline(always)]
fn indices(qp_avg: i32, alpha_off: i8, beta_off: i8, max: i32) -> (usize, usize, i32) {
    // Macroblocks retain QP' for reconstruction. Equations 8-453..462
    // index tables with QP and scale thresholds to the coded depth.
    let depth_offset = (max + 1).trailing_zeros().saturating_sub(8);
    let qp_avg = qp_avg - 6 * depth_offset as i32;
    let scale = 1 << depth_offset;
    // FilterOffsetA/B are twice the parsed slice offsets (clause 7.4.3).
    let index_a = (qp_avg + 2 * alpha_off as i32).clamp(0, 51) as usize;
    let index_b = (qp_avg + 2 * beta_off as i32).clamp(0, 51) as usize;
    (index_a, index_b, scale)
}

/// Whether an edge with averaged QP' `qp_avg` leaves every sample unchanged: alpha or beta is zero
/// (Table 8-16 below index 16), exactly when [`filter_edge`] returns before filtering. Scaling by
/// the bit depth keeps a zero at zero.
#[inline(always)]
fn inert(qp_avg: i32, alpha_off: i8, beta_off: i8, max: i32) -> bool {
    let (index_a, index_b, _) = indices(qp_avg, alpha_off, beta_off, max);
    ALPHA[index_a] == 0 || BETA[index_b] == 0
}

#[cfg(test)]
fn thresholds(b_s: u8, qp_avg: i32, alpha_off: i8, beta_off: i8, max: i32) -> Thresholds {
    let (index_a, index_b, scale) = indices(qp_avg, alpha_off, beta_off, max);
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

/// The positions of an edge that pass equation 8-460, as masks, and whether there is any. Positions
/// with a negative `tc0` are not filtered.
#[inline(always)]
fn filtered<const N: usize>(
    r: &[[i16; N]; 8],
    alpha: i16,
    beta: i16,
    tc0: &[i16; N],
) -> ([i16; N], bool) {
    let [_, _, p1, p0, q0, q1, _, _] = r;
    let mut on = [0i16; N];
    let mut any = 0;
    for k in 0..N {
        let filter = (tc0[k] >= 0)
            & ((p0[k] - q0[k]).abs() < alpha)
            & ((p1[k] - p0[k]).abs() < beta)
            & ((q1[k] - q0[k]).abs() < beta);
        on[k] = -i16::from(filter);
        any |= on[k];
    }
    (on, any != 0)
}

/// Clause 8.7.2.3 (bS below 4) over the positions of an edge, rows p3..p0 and q0..q3 of `r`, in
/// sixteen-bit lanes without branches: samples have at most 10 bits, so no term passes 2^13.
#[inline(always)]
fn weak<const N: usize>(
    r: &mut [[i16; N]; 8],
    on: &[i16; N],
    beta: i16,
    tc0: &[i16; N],
    max: i16,
    chroma: bool,
) {
    let [_, p2, p1, p0, q0, q1, q2, _] = *r;
    let bound = |v: i16, t: i16| v.max(-t).min(t);
    let mut tc = *tc0;
    if chroma {
        for tc in &mut tc {
            *tc += 1;
        }
    } else {
        // One loop per side: a loop that writes both is not vectorised.
        let side = |x2: &[i16; N], x1: &[i16; N], x0: &[i16; N], tc: &mut [i16; N]| {
            let mut out = [0i16; N];
            for k in 0..N {
                let near = -i16::from((x2[k] - x0[k]).abs() < beta);
                let middle = (p0[k] + q0[k] + 1) >> 1;
                let d = bound((x2[k] + middle - (x1[k] << 1)) >> 1, tc0[k]);
                out[k] = x1[k] + (d & near & on[k]);
                tc[k] -= near;
            }
            out
        };
        r[2] = side(&p2, &p1, &p0, &mut tc);
        r[5] = side(&q2, &q1, &q0, &mut tc);
    }
    for k in 0..N {
        let d = bound((((q0[k] - p0[k]) << 2) + (p1[k] - q1[k]) + 4) >> 3, tc[k]) & on[k];
        r[3][k] = (p0[k] + d).max(0).min(max);
        r[4][k] = (q0[k] - d).max(0).min(max);
    }
}

/// Clause 8.7.2.4 (bS 4), as [`weak`].
#[inline(always)]
fn strong<const N: usize>(
    r: &mut [[i16; N]; 8],
    on: &[i16; N],
    alpha: i16,
    beta: i16,
    chroma: bool,
) {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *r;
    let pick = |mask: i16, a: i16, b: i16| (a & mask) | (b & !mask);
    for k in 0..N {
        let on = on[k];
        let short_p = (2 * p1[k] + p0[k] + q1[k] + 2) >> 2;
        let short_q = (2 * q1[k] + q0[k] + p1[k] + 2) >> 2;
        if chroma {
            r[3][k] = pick(on, short_p, p0[k]);
            r[4][k] = pick(on, short_q, q0[k]);
            continue;
        }
        let near = -i16::from((p0[k] - q0[k]).abs() < (alpha >> 2) + 2);
        let ap = near & -i16::from((p2[k] - p0[k]).abs() < beta);
        let aq = near & -i16::from((q2[k] - q0[k]).abs() < beta);
        let s = p0[k] + q0[k];
        let long_p = (p2[k] + 2 * p1[k] + 2 * s + q1[k] + 4) >> 3;
        let long_q = (q2[k] + 2 * q1[k] + 2 * s + p1[k] + 4) >> 3;
        r[3][k] = pick(on, pick(ap, long_p, short_p), p0[k]);
        r[2][k] = pick(on & ap, (p2[k] + p1[k] + s + 2) >> 2, p1[k]);
        r[1][k] = pick(on & ap, (2 * p3[k] + 3 * p2[k] + p1[k] + s + 4) >> 3, p2[k]);
        r[4][k] = pick(on, pick(aq, long_q, short_q), q0[k]);
        r[5][k] = pick(on & aq, (q2[k] + q1[k] + s + 2) >> 2, q1[k]);
        r[6][k] = pick(on & aq, (2 * q3[k] + 3 * q2[k] + q1[k] + s + 4) >> 3, q2[k]);
    }
}

/// Rows to columns, by interleaving the two halves of the rows three times.
#[inline(always)]
fn transposed(mut r: [[u16; 8]; 8]) -> [[u16; 8]; 8] {
    for _ in 0..3 {
        let half = |i: usize, at: usize| {
            let (a, b) = (&r[i / 2], &r[i / 2 + 4]);
            [
                a[at],
                b[at],
                a[at + 1],
                b[at + 1],
                a[at + 2],
                b[at + 2],
                a[at + 3],
                b[at + 3],
            ]
        };
        r = std::array::from_fn(|i| half(i, 4 * (i % 2)));
    }
    r
}

/// Filters the `N` positions of one edge, with `tc0` per segment (negative: not filtered). Rows on
/// each side of a vertical edge are gathered sample by sample, those of a horizontal one whole.
#[allow(clippy::too_many_arguments)]
fn filter_positions<const N: usize>(
    plane: &mut [u16],
    stride: usize,
    edge: usize,
    start: usize,
    vertical: bool,
    strong_edge: bool,
    (alpha, beta, max): (i16, i16, i16),
    segments: &[i16; 4],
    chroma: bool,
) {
    let mut tc0 = [0i16; N];
    #[allow(clippy::chunks_exact_to_as_chunks)]
    for (c, &t) in tc0.chunks_exact_mut(N / 4).zip(segments) {
        c.fill(t);
    }
    let mut r = [[0i16; N]; 8];
    let (base, len) = if vertical {
        (start * stride + edge - 4, (N - 1) * stride + 8)
    } else {
        ((edge - 4) * stride + start, 7 * stride + N)
    };
    let window = &mut plane[base..base + len];
    if vertical {
        // Equation 8-460 straight from the rows first: the transposition is only worth it for an
        // edge with something to filter.
        let any = (0..N).any(|k| {
            let row = &window[k * stride + 2..][..4];
            let [p1, p0, q0, q1] = [0, 1, 2, 3].map(|i| row[i] as i16);
            tc0[k] >= 0
                && (p0 - q0).abs() < alpha
                && (p1 - p0).abs() < beta
                && (q1 - q0).abs() < beta
        });
        if !any {
            return;
        }
        for (b, rows) in window.chunks_mut(8 * stride).enumerate() {
            let t = transposed(std::array::from_fn(|k| {
                *<&[u16; 8]>::try_from(&rows[k * stride..][..8]).unwrap()
            }));
            for (r, t) in r.iter_mut().zip(&t) {
                r[8 * b..][..8].copy_from_slice(&t.map(|v| v as i16));
            }
        }
    } else {
        for (i, r) in r.iter_mut().enumerate() {
            let row: &[u16; N] = window[i * stride..][..N].try_into().unwrap();
            *r = row.map(|v| v as i16);
        }
    }
    let (on, any) = filtered(&r, alpha, beta, &tc0);
    if !any {
        return;
    }
    // The boundary strength is 4 over a whole edge or over none of it: it follows the macroblocks.
    if strong_edge {
        strong(&mut r, &on, alpha, beta, chroma);
    } else {
        weak(&mut r, &on, beta, &tc0, max, chroma);
    }
    if vertical {
        for (b, rows) in window.chunks_mut(8 * stride).enumerate() {
            let t = transposed(std::array::from_fn(|i| {
                <[i16; 8]>::try_from(&r[i][8 * b..][..8])
                    .unwrap()
                    .map(|v| v as u16)
            }));
            for (k, t) in t.iter().enumerate() {
                rows[k * stride..][..8].copy_from_slice(t);
            }
        }
    } else {
        for (i, r) in r.iter().enumerate().take(7).skip(1) {
            window[i * stride..][..N].copy_from_slice(&r.map(|v| v as u16));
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
    if *b_s == [0; 4] {
        return;
    }
    debug_assert!(b_s.iter().all(|&b| (b == 4) == (b_s[0] == 4)));
    debug_assert!(sample_max <= 1023, "the lanes hold ten bits");
    let Some((limits, segments)) = edge_limits(b_s, qp_avg, alpha_off, beta_off, sample_max) else {
        return;
    };
    if per_group == 4 {
        filter_positions::<16>(
            plane,
            stride,
            edge,
            start,
            vertical,
            b_s[0] == 4,
            limits,
            &segments,
            chroma,
        );
    } else {
        filter_positions::<8>(
            plane,
            stride,
            edge,
            start,
            vertical,
            b_s[0] == 4,
            limits,
            &segments,
            chroma,
        );
    }
}

/// The thresholds of one edge, looked up once: alpha, beta and the largest sample, and tC0 per
/// segment (-1 where the strength is 0, 0 where it is 4). None when no sample can change.
#[inline(always)]
fn edge_limits(
    b_s: &[u8; 4],
    qp_avg: i32,
    alpha_off: i8,
    beta_off: i8,
    max: i32,
) -> Option<((i16, i16, i16), [i16; 4])> {
    let (index_a, index_b, scale) = indices(qp_avg, alpha_off, beta_off, max);
    let (alpha, beta) = (ALPHA[index_a] as i32 * scale, BETA[index_b] as i32 * scale);
    if alpha == 0 || beta == 0 {
        return None;
    }
    let segments = b_s.map(|b| match b {
        0 => -1,
        1..4 => (TC0[(b - 1) as usize][index_a] as i32 * scale) as i16,
        _ => 0,
    });
    Some(((alpha as i16, beta as i16, max as i16), segments))
}

/// One edge for the AVX2 kernels; None when it changes no sample.
fn kernel_edge(
    b_s: &[u8; 4],
    qp_avg: i32,
    alpha_off: i8,
    beta_off: i8,
    max: i32,
) -> Option<crate::simd::Edge> {
    if *b_s == [0; 4] {
        return None;
    }
    let ((alpha, beta, max), tc0) = edge_limits(b_s, qp_avg, alpha_off, beta_off, max)?;
    Some(crate::simd::Edge {
        alpha,
        beta,
        max,
        tc0,
        strong: b_s[0] == 4,
    })
}

/// QPC of one macroblock luma QP for a chroma component (clause 8.7.2.2
/// with 8.5.8); I_PCM macroblocks stored QP 0 already. The 8-bit table
/// plus the depth offset covers bit depths above 8.
fn chroma_qp(qp: i32, offset: i32, bd: i32) -> i32 {
    crate::transform::chroma_qp(qp - bd + offset, bd)
}

/// The motion comparison of the oracle's loop filter: different reference
/// pictures or motion vectors (4 quarter samples or more) set the flag,
/// with B slices checking both lists and the swapped pair.
fn check_mv(m: &Motion, n: &Motion, b_slice: bool) -> bool {
    if (m.mv, m.refid, m.pred) == (n.mv, n.refid, n.pred) {
        return false;
    }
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

/// The blocks of the four columns top to bottom and of the four rows left to right, in the
/// luma4x4BlkIdx layout of Figure 6-10.
const COLUMNS: [[usize; 4]; 4] = [[0, 2, 8, 10], [1, 3, 9, 11], [4, 6, 12, 14], [5, 7, 13, 15]];
const ROWS: [[usize; 4]; 4] = [[0, 1, 4, 5], [2, 3, 6, 7], [8, 9, 12, 13], [10, 11, 14, 15]];

/// Raster position (4 * row + column) of each luma4x4BlkIdx.
const RASTER: [u8; 16] = [0, 1, 4, 5, 2, 3, 6, 7, 8, 9, 12, 13, 10, 11, 14, 15];

/// The motion fields the strength compares; equal keys give strength 0 (see [`check_mv`]).
#[inline(always)]
fn motion_key(m: &Motion) -> ([[i16; 2]; 2], [u16; 2], [bool; 2]) {
    (m.mv, m.refid, m.pred)
}

/// What the strength of an edge needs of the macroblock on one side of it, derived once per
/// macroblock.
#[derive(Clone, Copy)]
struct Side {
    mb: usize,
    intra: bool,
    /// The 4x4 blocks with coefficients, one bit per block in raster order (bit 4 * row + column).
    coded: u16,
    /// All sixteen blocks share one motion key: no edge inside the macroblock differs in motion.
    uniform: bool,
}

impl Side {
    fn of(pic: &Picture, mb: usize) -> Self {
        let state = &pic.mb[mb];
        if state.intra {
            return Self {
                mb,
                intra: true,
                coded: 0,
                uniform: true,
            };
        }
        let mut coded = 0;
        if state.transform8 {
            // Equation 8-440 tests the entire 8x8 transform block,
            // not the interleaved CAVLC segment's TotalCoeff.
            for (b, quadrant) in [0x0033u16, 0x00cc, 0x3300, 0xcc00].into_iter().enumerate() {
                coded |= quadrant * u16::from((state.cbp8 >> b) & 1);
            }
        } else {
            for (&n, &at) in state.nnz[..16].iter().zip(&RASTER) {
                coded |= u16::from(n != 0) << at;
            }
        }
        let motion = &pic.motion[mb * 16..][..16];
        let first = motion_key(&motion[0]);
        Self {
            mb,
            intra: false,
            coded,
            uniform: motion[1..].iter().all(|m| motion_key(m) == first),
        }
    }
}

/// The four bits of column `c` (rows top to bottom) of a raster block mask.
#[inline(always)]
fn column_bits(m: u16, c: u32) -> u8 {
    let x = (m >> c) & 0x1111;
    (x | x >> 3 | x >> 6 | x >> 9) as u8 & 0xf
}

/// The four bits of row `r` (columns left to right) of a raster block mask.
#[inline(always)]
fn row_bits(m: u16, r: u32) -> u8 {
    (m >> (4 * r)) as u8 & 0xf
}

/// Boundary strengths of the four pairs of 4x4 blocks across an edge (clause
/// 8.7.2.1, as the software oracle derives it): `intra` with intra blocks,
/// 2 when either block has coefficients (bit k of `coded`), otherwise 1 when
/// the blocks use different reference pictures or motion vectors and 0 when
/// they match. `same_motion` says every pair matches. For B slices both lists
/// participate, with the reference identity comparison falling back to the
/// swapped lists before the vectors.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn edge_bs(
    motion: &[Motion],
    (cur, p): (&Side, [usize; 4]),
    (other, q): (&Side, [usize; 4]),
    coded: u8,
    same_motion: bool,
    intra: u8,
    b_slice: bool,
) -> [u8; 4] {
    if cur.intra || other.intra {
        return [intra; 4];
    }
    if same_motion {
        return std::array::from_fn(|k| 2 * ((coded >> k) & 1));
    }
    std::array::from_fn(|k| {
        if (coded >> k) & 1 != 0 {
            2
        } else {
            let (m, n) = (&motion[cur.mb * 16 + p[k]], &motion[other.mb * 16 + q[k]]);
            u8::from(check_mv(m, n, b_slice))
        }
    })
}

/// Whether two macroblocks on either side of an edge match in motion across all of it.
#[inline(always)]
fn same_motion_across(motion: &[Motion], a: &Side, b: &Side) -> bool {
    a.uniform && b.uniform && motion_key(&motion[a.mb * 16]) == motion_key(&motion[b.mb * 16])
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
fn filter_luma_edges(plane: &mut [u16], stride: usize, e: &MbEdges, qps: [i32; 3], simd: bool) {
    let internal: &[usize] = if !e.internal {
        &[]
    } else if e.transform8 {
        &[1]
    } else {
        &[0, 1, 2]
    };
    if simd {
        let edge = |bs: &[u8; 4], qp: i32| kernel_edge(bs, qp, e.alpha, e.beta, e.max);
        let mut vertical = [None; 4];
        if let Some(bs) = e.left {
            vertical[0] = edge(bs, qps[0]);
        }
        for &i in internal {
            vertical[i + 1] = edge(&e.vertical[i], qps[1]);
        }
        if crate::simd::deblock_luma_vertical(plane, stride, e.x0, e.y0, &vertical) {
            if let Some(t) = e.top.and_then(|bs| edge(bs, qps[2])) {
                crate::simd::deblock_luma_horizontal(plane, stride, e.y0, e.x0, &t);
            }
            for &i in internal {
                if let Some(t) = edge(&e.horizontal[i], qps[1]) {
                    let y = e.y0 + 4 * (i + 1);
                    crate::simd::deblock_luma_horizontal(plane, stride, y, e.x0, &t);
                }
            }
            return;
        }
    }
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

/// The boundary strengths of one macroblock's edges: left and top (4 where not filtered), the
/// three internal vertical and horizontal edges (0 where no plane filters them).
#[derive(Debug, PartialEq)]
struct Strengths {
    left: [u8; 4],
    top: [u8; 4],
    vertical: [[u8; 4]; 3],
    horizontal: [[u8; 4]; 3],
}

/// The boundary strengths of macroblock `cur`, from its coded-block mask and motion: intra sides
/// settle an edge at once, and a macroblock of one motion leaves only the coded blocks.
fn strengths(
    pic: &Picture,
    cur: &Side,
    left: Option<&Side>,
    filter_top: bool,
    internal: bool,
    b_slice: bool,
) -> Strengths {
    let motion = &pic.motion[..];
    let mb = cur.mb;
    let mut out = Strengths {
        left: [4; 4],
        top: [4; 4],
        vertical: [[0; 4]; 3],
        horizontal: [[0; 4]; 3],
    };
    let c = cur.coded;
    if let Some(left) = left {
        let coded = column_bits(c, 0) | column_bits(left.coded, 3);
        let same = same_motion_across(motion, cur, left);
        out.left = edge_bs(
            motion,
            (cur, COLUMNS[0]),
            (left, COLUMNS[3]),
            coded,
            same,
            4,
            b_slice,
        );
    }
    if filter_top {
        let top = Side::of(pic, mb - pic.width_mbs);
        let coded = row_bits(c, 0) | row_bits(top.coded, 3);
        let same = same_motion_across(motion, cur, &top);
        out.top = edge_bs(
            motion,
            (cur, ROWS[0]),
            (&top, ROWS[3]),
            coded,
            same,
            4,
            b_slice,
        );
    }
    if !internal {
        return out;
    }
    let transform8 = pic.mb[mb].transform8;
    // Only the internal edges some plane filters: with the 8x8
    // transform luma (and 4:2:0/4:4:4 chroma) uses the middle edges,
    // while 4:2:2 chroma filters every horizontal one.
    let chroma422 = pic.chroma_mb_height == 16 && !pic.chroma444;
    // Coded on either side of vertical edge e: column e or e - 1; of horizontal edge e: row e or
    // e - 1.
    let (across_v, across_h) = (c | c << 1, c | c << 4);
    for edge in 1..=3 {
        if !transform8 || edge == 2 {
            let (p, q) = (COLUMNS[edge], COLUMNS[edge - 1]);
            let coded = column_bits(across_v, edge as u32);
            out.vertical[edge - 1] =
                edge_bs(motion, (cur, p), (cur, q), coded, cur.uniform, 3, b_slice);
        }
        if !transform8 || edge == 2 || chroma422 {
            let (p, q) = (ROWS[edge], ROWS[edge - 1]);
            let coded = row_bits(across_h, edge as u32);
            out.horizontal[edge - 1] =
                edge_bs(motion, (cur, p), (cur, q), coded, cur.uniform, 3, b_slice);
        }
    }
    out
}

/// Deblocks the macroblocks of row `mb_y` in address order. Filtering
/// the row reads and writes the three bottom sample rows of the row above
/// (already deblocked) and must precede the construction of no sample it
/// changes: the caller runs it once the row below has been constructed,
/// since intra prediction reads unfiltered samples.
pub fn deblock_row(pic: &mut Picture, mb_y: usize, chroma_offsets: [i32; 2]) {
    deblock_row_with::<true>(pic, mb_y, chroma_offsets, crate::simd::avx2());
}

/// [`deblock_row`], with `SHORTCUT` skipping macroblocks whose every filtered edge is [`inert`]
/// (the test compares it with the full path), and `simd` taking the AVX2 filters where they
/// exist. Returns the number of skipped macroblocks.
fn deblock_row_with<const SHORTCUT: bool>(
    pic: &mut Picture,
    mb_y: usize,
    chroma_offsets: [i32; 2],
    simd: bool,
) -> usize {
    let mut skipped = 0;
    let stride = pic.stride;
    let chroma_stride = pic.chroma_stride;
    // The previous macroblock's side, the left side of the next one.
    let mut prev: Option<Side> = None;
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
        if SHORTCUT {
            // Every edge this macroblock filters, in each plane, with the QP the filter would use:
            // when all of them have a zero alpha or beta no sample changes, and the boundary
            // strengths need not be derived.
            let quiet = |l: i32, c: i32, t: i32| {
                (!filter_left || inert(l, alpha, beta, max))
                    && (!internal || inert(c, alpha, beta, max))
                    && (!filter_top || inert(t, alpha, beta, max))
            };
            if quiet(avg_l, qp, avg_t)
                && chroma_offsets.iter().all(|&offset| {
                    let qp_c = chroma_qp(qp, offset, bd);
                    quiet(
                        (chroma_qp(qp_left, offset, bd) + qp_c + 1) >> 1,
                        qp_c,
                        (chroma_qp(qp_top, offset, bd) + qp_c + 1) >> 1,
                    )
                })
            {
                skipped += 1;
                continue;
            }
        }
        let (x0, y0) = (mb_x * 16, mb_y * 16);
        let transform8 = pic.mb[mb].transform8;
        let cur = Side::of(pic, mb);
        let left = (filter_left).then(|| match prev {
            Some(side) if side.mb + 1 == mb => side,
            _ => Side::of(pic, mb - 1),
        });
        let s = strengths(
            pic,
            &cur,
            left.as_ref(),
            filter_top,
            internal,
            slice.b_slice,
        );
        prev = Some(cur);
        let (bs_left, bs_top, bs_v, bs_h) = (s.left, s.top, s.vertical, s.horizontal);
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
        filter_luma_edges(&mut pic.luma, stride, &edges, [avg_l, qp, avg_t], simd);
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
                filter_luma_edges(plane, stride, &edges, qps, simd);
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
        if simd && (chroma_height == 8 || chroma_height == 16) {
            // Cb and Cr side by side in the kernels, each with its own thresholds.
            // Plain code on purpose: array `map` and `dyn` closures here were out-of-line calls.
            let qp_c = [
                chroma_qp(qp, chroma_offsets[0], bd),
                chroma_qp(qp, chroma_offsets[1], bd),
            ];
            let edge = |on: bool, bs: &[u8; 4], neighbour: Option<i32>| {
                if !on || *bs == [0; 4] {
                    return None;
                }
                let qp_of = |c: usize| match neighbour {
                    Some(q) => (chroma_qp(q, chroma_offsets[c], bd) + qp_c[c] + 1) >> 1,
                    None => qp_c[c],
                };
                let cb = kernel_edge(bs, qp_of(0), alpha, beta, max);
                let cr = kernel_edge(bs, qp_of(1), alpha, beta, max);
                if cb.is_none() && cr.is_none() {
                    return None;
                }
                let off = crate::simd::Edge::OFF;
                Some([cb.unwrap_or(off), cr.unwrap_or(off)])
            };
            let v0 = edge(filter_left, &bs_left, Some(qp_left));
            let v1 = edge(internal, &bs_mid_v, None);
            let top = edge(filter_top, &bs_top, Some(qp_top));
            if chroma_height == 8 {
                let vertical = [v0, v1];
                let middle = edge(internal, &bs_horizontal[1], None);
                let planes = [&mut pic.cb[..], &mut pic.cr[..]];
                if crate::simd::deblock_chroma420_vertical(planes, chroma_stride, cx, cy, &vertical)
                {
                    if let Some(t) = top {
                        let planes = [&mut pic.cb[..], &mut pic.cr[..]];
                        crate::simd::deblock_chroma420_horizontal(
                            planes,
                            chroma_stride,
                            cy,
                            cx,
                            &t,
                        );
                    }
                    if let Some(t) = middle {
                        let planes = [&mut pic.cb[..], &mut pic.cr[..]];
                        crate::simd::deblock_chroma420_horizontal(
                            planes,
                            chroma_stride,
                            cy + 4,
                            cx,
                            &t,
                        );
                    }
                    continue;
                }
            } else {
                // 4:2:2 has 16 rows per macroblock (4 rows per bs segment): split vertically
                // into two 8-row halves so `tc8!` broadcasts each tc0 entry across 4 rows.
                let half = |pair: [crate::simd::Edge; 2], at: usize| -> [crate::simd::Edge; 2] {
                    pair.map(|mut e| {
                        e.tc0 = [e.tc0[at], e.tc0[at], e.tc0[at + 1], e.tc0[at + 1]];
                        e
                    })
                };
                let vert_top = [v0.map(|p| half(p, 0)), v1.map(|p| half(p, 0))];
                let vert_bot = [v0.map(|p| half(p, 2)), v1.map(|p| half(p, 2))];
                let planes = [&mut pic.cb[..], &mut pic.cr[..]];
                if crate::simd::deblock_chroma420_vertical(planes, chroma_stride, cx, cy, &vert_top)
                {
                    let planes = [&mut pic.cb[..], &mut pic.cr[..]];
                    crate::simd::deblock_chroma420_vertical(
                        planes,
                        chroma_stride,
                        cx,
                        cy + 8,
                        &vert_bot,
                    );
                    if let Some(t) = top {
                        let planes = [&mut pic.cb[..], &mut pic.cr[..]];
                        crate::simd::deblock_chroma420_horizontal(
                            planes,
                            chroma_stride,
                            cy,
                            cx,
                            &t,
                        );
                    }
                    if internal {
                        for (idx, bs) in bs_horizontal.iter().enumerate() {
                            if let Some(t) = edge(true, bs, None) {
                                let planes = [&mut pic.cb[..], &mut pic.cr[..]];
                                crate::simd::deblock_chroma420_horizontal(
                                    planes,
                                    chroma_stride,
                                    cy + (idx + 1) * 4,
                                    cx,
                                    &t,
                                );
                            }
                        }
                    }
                    continue;
                }
            }
        }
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
    skipped
}

/// The strength derivation before the per-macroblock masks, kept as the oracle of the test.
#[cfg(test)]
mod bs_oracle {
    use super::check_mv;
    use crate::picture::{Motion, Picture};

    /// What the strength of an edge needs of the macroblock on one side of it.
    pub struct Side<'a> {
        intra: bool,
        /// The 4x4 blocks with coefficients.
        coded: u16,
        motion: &'a [Motion; 16],
    }

    impl<'a> Side<'a> {
        pub fn of(pic: &'a Picture, mb: usize) -> Self {
            let state = &pic.mb[mb];
            let mut coded = 0;
            if state.transform8 {
                // Equation 8-440 tests the entire 8x8 transform block,
                // not the interleaved CAVLC segment's TotalCoeff.
                for b in 0..4 {
                    coded |= (u16::from((state.cbp8 >> b) & 1) * 0xf) << (4 * b);
                }
            } else {
                for (b, &n) in state.nnz[..16].iter().enumerate() {
                    coded |= u16::from(n != 0) << b;
                }
            }
            Self {
                intra: state.intra,
                coded,
                motion: pic.motion[mb * 16..][..16].try_into().unwrap(),
            }
        }
    }

    /// Boundary strengths of the four pairs of 4x4 blocks across an edge (clause
    /// 8.7.2.1, as the software oracle derives it): `intra` with intra blocks,
    /// 2 when either block has coefficients, otherwise 1 when the blocks use
    /// different reference pictures or motion vectors and 0 when they match.
    /// For B slices both lists participate, with the reference identity
    /// comparison falling back to the swapped lists before the vectors.
    pub fn edge_bs(
        (cur, p): (&Side, [usize; 4]),
        (other, q): (&Side, [usize; 4]),
        intra: u8,
        b_slice: bool,
    ) -> [u8; 4] {
        if cur.intra || other.intra {
            return [intra; 4];
        }
        std::array::from_fn(|k| {
            let (p, q) = (p[k], q[k]);
            if (cur.coded >> p | other.coded >> q) & 1 != 0 {
                2
            } else {
                u8::from(check_mv(&cur.motion[p], &other.motion[q], b_slice))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn every_edge_filters_as_the_equations_sample_by_sample() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) % n
        };
        const STRIDE: usize = 24;
        let mut changed = [0; 5];
        for round in 0..40_000 {
            let depth = [8, 9, 10][round % 3];
            let max = (1i32 << depth) - 1;
            let (vertical, chroma) = (round & 4 != 0, round & 8 != 0);
            let per_group = if round & 16 != 0 { 4 } else { 2 };
            // Smooth pictures let the filters through; loud ones stop them and clip.
            let noise = [1, 4, 16, 60, 2000][round % 5];
            let level = next(max as u64 + 1) as i32;
            let mut plane: Vec<u16> = (0..STRIDE * STRIDE)
                .map(|_| (level + next(2 * noise + 1) as i32 - noise as i32).clamp(0, max) as u16)
                .collect();
            let b_s = match next(4) {
                0 => [4; 4],
                1 => [3; 4],
                _ => std::array::from_fn(|_| next(4) as u8),
            };
            let qp = 6 * (depth - 8) + next(52) as i32;
            let offsets = [next(13) as i8 - 6, next(13) as i8 - 6];
            let mut expected = plane.clone();
            for pos in 0..4 * per_group {
                let b = b_s[pos / per_group];
                let t = thresholds(b, qp, offsets[0], offsets[1], max);
                let at = |i: usize| {
                    if vertical {
                        (4 + pos) * STRIDE + 4 + i
                    } else {
                        (4 + i) * STRIDE + 4 + pos
                    }
                };
                let mut p = [3, 2, 1, 0].map(|i| i32::from(expected[at(i)]));
                let mut q = [4, 5, 6, 7].map(|i| i32::from(expected[at(i)]));
                let before = (p, q);
                filter_set(&mut p, &mut q, b, &t, chroma);
                changed[b as usize] += usize::from(before != (p, q));
                for i in 0..4 {
                    expected[at(3 - i)] = p[i] as u16;
                    expected[at(4 + i)] = q[i] as u16;
                }
            }
            filter_edge(
                &mut plane, STRIDE, 8, 4, vertical, per_group, &b_s, qp, offsets[0], offsets[1],
                max, chroma,
            );
            assert_eq!(plane, expected, "round {round}");
        }
        assert!(
            changed[0] == 0 && changed[1..].iter().all(|&n| n > 1000),
            "{changed:?}"
        );
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;
    use crate::picture::SliceParams;

    /// A random picture around the inert threshold: macroblock QPs whose averaged indexA/indexB
    /// land near 15 and 16 with either sign of the slice offsets, I_PCM-like QP 0, slices with
    /// each disable_deblocking_filter_idc, intra and inter blocks with random coefficients and
    /// motion, over smooth samples the filter changes when it may.
    fn random_picture(next: &mut impl FnMut(u64) -> u64, chroma: u8, depth: u8) -> Picture {
        let mut sps = crate::tests::test_sps();
        (sps.chroma, sps.depth_luma, sps.depth_chroma) = (chroma.into(), depth, depth);
        (sps.width_mbs, sps.height_map_units) = (4, 3);
        let mut pic = Picture::new(&sps);
        let bd = pic.qp_bd_offset();
        let max = pic.sample_max();
        let slices = 1 + next(3) as usize;
        for _ in 0..slices {
            pic.slices.push(SliceParams {
                disable: [0, 0, 1, 2][next(4) as usize],
                alpha: next(13) as i8 - 6,
                beta: next(13) as i8 - 6,
                b_slice: next(2) == 1,
            });
        }
        let total = pic.mb.len();
        let mut cuts: Vec<usize> = (1..slices).map(|_| next(total as u64) as usize).collect();
        cuts.sort_unstable();
        for mb in 0..total {
            let slice = cuts.iter().filter(|&&c| c <= mb).count();
            let off = pic.slices[slice].alpha.min(pic.slices[slice].beta) as i32;
            let q = if next(8) == 0 {
                0
            } else {
                (16 - 2 * off + next(9) as i32 - 4).clamp(0, 51)
            };
            let state = &mut pic.mb[mb];
            state.slice = slice as u32;
            state.qp = (q + bd) as u8;
            state.intra = next(4) == 0;
            state.transform8 = next(3) == 0;
            state.cbp8 = next(16) as u8;
            for n in &mut state.nnz[..16] {
                *n = if next(3) == 0 { 1 + next(4) as u8 } else { 0 };
            }
            for m in &mut pic.motion[mb * 16..][..16] {
                m.pred = [next(4) != 0, next(2) == 0];
                m.refid = [next(2) as u16, next(2) as u16];
                m.mv = std::array::from_fn(|_| std::array::from_fn(|_| next(9) as i16 - 4));
            }
        }
        let level = next(max as u64 + 1) as i32;
        for plane in 0..3 {
            for v in pic.plane_mut(plane) {
                *v = (level + next(9) as i32 - 4).clamp(0, max) as u16;
            }
        }
        pic
    }

    fn rng(mut seed: u64) -> impl FnMut(u64) -> u64 {
        move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) % n
        }
    }

    /// Gives about half the macroblocks one motion over all sixteen blocks, and a quarter of
    /// those the motion of the macroblock before, so that the per-macroblock shortcuts of the
    /// strength derivation fire.
    fn uniform_motion(pic: &mut Picture, next: &mut impl FnMut(u64) -> u64) {
        for mb in 0..pic.mb.len() {
            if next(2) == 0 {
                continue;
            }
            let first = if mb > 0 && next(4) == 0 {
                pic.motion[mb * 16 - 16]
            } else {
                pic.motion[mb * 16]
            };
            pic.motion[mb * 16..][..16].fill(first);
        }
    }

    /// The strengths as derived before the masks: every pair of blocks compared.
    fn pairwise(pic: &Picture, mb: usize, left: bool, top: bool, internal: bool) -> Strengths {
        use super::bs_oracle::{Side, edge_bs};
        let b_slice = pic.slices[pic.mb[mb].slice as usize].b_slice;
        let cur = Side::of(pic, mb);
        let mut out = Strengths {
            left: [4; 4],
            top: [4; 4],
            vertical: [[0; 4]; 3],
            horizontal: [[0; 4]; 3],
        };
        if left {
            let l = Side::of(pic, mb - 1);
            out.left = edge_bs((&cur, COLUMNS[0]), (&l, COLUMNS[3]), 4, b_slice);
        }
        if top {
            let t = Side::of(pic, mb - pic.width_mbs);
            out.top = edge_bs((&cur, ROWS[0]), (&t, ROWS[3]), 4, b_slice);
        }
        let transform8 = pic.mb[mb].transform8;
        let chroma422 = pic.chroma_mb_height == 16 && !pic.chroma444;
        if internal {
            for edge in 1..=3 {
                if !transform8 || edge == 2 {
                    let (p, q) = (COLUMNS[edge], COLUMNS[edge - 1]);
                    out.vertical[edge - 1] = edge_bs((&cur, p), (&cur, q), 3, b_slice);
                }
                if !transform8 || edge == 2 || chroma422 {
                    let (p, q) = (ROWS[edge], ROWS[edge - 1]);
                    out.horizontal[edge - 1] = edge_bs((&cur, p), (&cur, q), 3, b_slice);
                }
            }
        }
        out
    }

    #[test]
    fn strength_masks_match_the_pairwise_derivation() {
        let mut next = rng(0x2b99_2ddf_a232_49d6);
        let mut seen = [0usize; 5];
        let mut cases = 0;
        for round in 0..3_000 {
            let chroma = [1, 2, 3][round % 3];
            let mut pic = random_picture(&mut next, chroma, [8, 10][(round / 3) % 2]);
            uniform_motion(&mut pic, &mut next);
            for mb in 0..pic.mb.len() {
                let (mb_x, mb_y) = (mb % pic.width_mbs, mb / pic.width_mbs);
                let b_slice = pic.slices[pic.mb[mb].slice as usize].b_slice;
                for (left, top, internal) in [
                    (mb_x > 0, mb_y > 0, true),
                    (false, mb_y > 0, true),
                    (mb_x > 0, false, false),
                ] {
                    let cur = Side::of(&pic, mb);
                    let l = left.then(|| Side::of(&pic, mb - 1));
                    let got = strengths(&pic, &cur, l.as_ref(), top, internal, b_slice);
                    let expected = pairwise(&pic, mb, left, top, internal);
                    assert_eq!(got, expected, "round {round} mb {mb}");
                    for b in got.vertical.iter().chain(&got.horizontal).flatten() {
                        seen[*b as usize] += 1;
                    }
                    for b in got.left.iter().chain(&got.top) {
                        seen[*b as usize] += 1;
                    }
                    cases += 1;
                }
            }
        }
        assert!(
            seen.iter().all(|&n| n > 10_000),
            "{seen:?} over {cases} cases"
        );
    }

    /// Rewrites the samples of `pic`: 0 keeps the smooth samples of [`random_picture`], 1 takes
    /// only 0 and the largest sample, 2 any sample, 3 runs near 0 or near the largest sample, so
    /// that the filters clip. With `wide_qp` the macroblock QPs cover the whole range.
    fn resample(pic: &mut Picture, mode: usize, wide_qp: bool, next: &mut impl FnMut(u64) -> u64) {
        let (bd, max) = (pic.qp_bd_offset(), pic.sample_max());
        if wide_qp {
            for state in &mut pic.mb {
                state.qp = (bd + next(52) as i32) as u8;
            }
        }
        if mode == 0 {
            return;
        }
        let edge = next(2) as i32 * max;
        for plane in 0..3 {
            for v in pic.plane_mut(plane) {
                *v = match mode {
                    1 => next(2) as i32 * max,
                    2 => next(max as u64 + 1) as i32,
                    _ => (edge + next(7) as i32 - 3).clamp(0, max),
                } as u16;
            }
        }
    }

    #[test]
    fn avx2_filters_match_the_scalar_filters() {
        assert!(crate::simd::avx2(), "the test needs an AVX2 processor");
        let mut next = rng(0x6a09_e667_f3bc_c909);
        let mut changed = [[0usize; 4]; 3];
        for round in 0..6_000 {
            let chroma = [1, 3, 2][round % 3];
            let depth = [8, 10][(round / 3) % 2];
            let mode = (round / 6) % 4;
            let wide_qp = (round / 24) % 2 == 1;
            let offsets = [next(25) as i32 - 12, next(25) as i32 - 12];
            let seed = next(u64::MAX) | 1;
            let make = || {
                let mut g = rng(seed);
                let mut pic = random_picture(&mut g, chroma, depth);
                uniform_motion(&mut pic, &mut g);
                resample(&mut pic, mode, wide_qp, &mut g);
                pic
            };
            let (mut scalar, mut vector) = (make(), make());
            let before = [0, 1, 2].map(|p| scalar.plane(p).to_vec());
            for mb_y in 0..scalar.height_mbs {
                deblock_row_with::<true>(&mut scalar, mb_y, offsets, false);
                deblock_row_with::<true>(&mut vector, mb_y, offsets, true);
            }
            for (p, orig) in before.iter().enumerate() {
                assert!(
                    scalar.plane(p) == vector.plane(p),
                    "round {round} chroma {chroma} depth {depth} mode {mode} plane {p}"
                );
                changed[round % 3][mode] += usize::from(scalar.plane(p) != orig.as_slice());
            }
        }
        // Every format and sample mode had planes the filters changed.
        assert!(changed.iter().flatten().all(|&n| n > 50), "{changed:?}");
    }

    #[test]
    fn inert_macroblock_shortcut_matches_the_full_filter() {
        let mut next = rng(0x9e37_79b9_7f4a_7c15);
        let (mut skipped, mut changed, mut total) = (0, 0, 0);
        for round in 0..4_000 {
            let chroma = [1, 3][round % 2];
            let depth = [8, 10][(round / 2) % 2];
            let offsets = [next(25) as i32 - 12, next(25) as i32 - 12];
            let seed = next(u64::MAX) | 1;
            let mut full = random_picture(&mut rng(seed), chroma, depth);
            let mut short = random_picture(&mut rng(seed), chroma, depth);
            let before = [0, 1, 2].map(|p| full.plane(p).to_vec());
            for mb_y in 0..full.height_mbs {
                assert_eq!(
                    deblock_row_with::<false>(&mut full, mb_y, offsets, false),
                    0
                );
                skipped += deblock_row_with::<true>(&mut short, mb_y, offsets, false);
            }
            total += full.mb.len();
            for (p, orig) in before.iter().enumerate() {
                assert!(full.plane(p) == short.plane(p), "round {round} plane {p}");
                changed += usize::from(full.plane(p) != orig.as_slice());
            }
        }
        // Both sides of the threshold are exercised: many macroblocks skipped, many planes filtered.
        assert!(
            skipped > total / 5 && skipped < total * 4 / 5 && changed > 4_000,
            "skipped {skipped} of {total}, changed {changed}"
        );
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
