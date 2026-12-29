//! Inter macroblock layer for P and B slices with CAVLC (spec clauses
//! 7.3.5, 7.3.5.1, 7.3.5.2, 8.4.1, 8.4.2, 8.4.3): motion vector prediction
//! and derivation, P_Skip, spatial and temporal B_Direct, motion
//! compensation with weighted prediction. Residual parsing stays in the
//! picture driver; this module consumes the bitstream up to and including
//! the motion vector data and produces the predicted samples.
//!
//! The derivation mirrors the software oracle exactly where the spec text
//! leaves room: unavailable neighbours contribute zero vectors (the
//! median then sees zeros), P_Skip keeps the median prediction unless a
//! neighbouring block references index zero with a zero vector, and the
//! colocated 8x8 block of B_Direct is represented by the 4x4 block at
//! `(3*x8, 3*y8)` while its reference index comes from the top-left 4x4
//! block of the 8x8.

use crate::entropy::{Entropy, Front};
use crate::mc::{RefPic, chroma_block, luma_block};
use crate::picture::{Motion, Picture, store_mvd, store_refidx};
use crate::refs::Parity;
use crate::simd;
use rpv_core::{Error, Result};
use rpv_h264::syntax::{Pps, PredWeights, Slice, Sps};

/// Packs `(slot, parity)` into a `u16` identity for deblocking and colocated mapping.
#[inline]
pub fn pack_refid(slot: u8, parity: Parity) -> u16 {
    (u16::from(slot) << 2) | (parity as u16)
}

/// One resolved entry of a slice's reference picture list.
#[derive(Clone, Copy)]
pub struct ResolvedRef<'a> {
    pub poc: i32,
    pub long: bool,
    pub slot: u8,
    pub parity: Parity,
    pub pic: &'a RefPic<'a>,
}

fn invalid(s: &str) -> Error {
    Error::Invalid(format!("H.264 inter: {s}"))
}

/// One of the three neighbouring partitions of clause 8.4.1.3.2:
/// `NotAvailable` is outside the picture, in another slice or not decoded
/// yet (the oracle's PART_NOT_AVAILABLE), `NotUsed` covers intra
/// macroblocks and partitions that do not predict from this list
/// (LIST_NOT_USED); both carry a zero motion vector.
#[derive(Clone, Copy, PartialEq)]
enum Nb {
    NotAvailable,
    NotUsed,
    Used { refidx: u8, mv: [i32; 2] },
}

impl Nb {
    fn mv(&self) -> [i32; 2] {
        match self {
            Nb::Used { mv, .. } => *mv,
            _ => [0; 2],
        }
    }

    fn refidx(&self) -> i32 {
        match self {
            Nb::Used { refidx, .. } => i32::from(*refidx),
            _ => -2,
        }
    }

    fn used(&self) -> bool {
        matches!(self, Nb::Used { .. })
    }
}

/// Motion data of the neighbouring partition covering luma 4x4 block
/// `(x, y)` relative to macroblock `mb` (Table 6-3 with clause 6.4.9).
/// Coordinates can span into the macroblock to the right (the C
/// neighbour of a 16 wide partition sits at `x + w == 16`).
fn nb(pic: &Picture, mb: usize, x: i32, y: i32, list: usize) -> Nb {
    let Some((target, xm, ym)) = pic.neighbour_block(mb, x, y, 16, 16) else {
        return Nb::NotAvailable;
    };
    if pic.mb[target].slice != pic.mb[mb].slice {
        return Nb::NotAvailable;
    }
    let idx = crate::intra::luma_block_idx(xm, ym);
    let motion = &pic.motion[target * 16 + idx];
    // The U marks of the current macroblock (clause 8.4.1.3.1's C fallback
    // to D): blocks (8,0) and (8,8) read as unavailable for `list` until
    // their sub-macroblock's turn, even when earlier derivation (B_Direct)
    // already stored motion there.
    if target == mb && matches!(idx, 4 | 12) && motion.u_not_avail[list] {
        return Nb::NotAvailable;
    }
    if !motion.written || motion.intra || !motion.pred[list] {
        return Nb::NotUsed;
    }
    let mut refidx = motion.refidx[list];
    let mut mv = [i32::from(motion.mv[list][0]), i32::from(motion.mv[list][1])];
    if pic.mbaff {
        let cur_field = pic.mb[mb].field_mb;
        let nb_field = pic.mb[target].field_mb;
        if !cur_field && nb_field {
            refidx >>= 1;
            mv[1] *= 2;
        } else if cur_field && !nb_field {
            refidx <<= 1;
            mv[1] /= 2;
        }
    }
    Nb::Used { refidx, mv }
}

/// The C neighbour of a partition at `(x, y)` with width `w` in samples
/// (clauses 6.4.11.7 and 6.4.9): the partition to the top right, falling
/// back to D when that is unavailable.
fn nb_c(pic: &Picture, mb: usize, x: i32, y: i32, w: i32, list: usize) -> Nb {
    let c = nb(pic, mb, x + w, y - 1, list);
    if c == Nb::NotAvailable {
        nb(pic, mb, x - 1, y - 1, list)
    } else {
        c
    }
}

fn median3(a: i32, b: i32, c: i32) -> i32 {
    a.max(b).min(c.max(a.min(b)))
}

/// The median prediction process with the single match rule of clause
/// 8.4.1.3.1: neighbours with the same reference index vote, more than one
/// votes the median, exactly one takes that vector, and none takes A when
/// only the top and diagonal are missing (the median otherwise, with
/// missing neighbours contributing zero vectors).
fn predict_mv(
    pic: &Picture,
    mb: usize,
    x: i32,
    y: i32,
    w: i32,
    refidx: u8,
    list: usize,
) -> [i32; 2] {
    let a = nb(pic, mb, x - 1, y, list);
    let b = nb(pic, mb, x, y - 1, list);
    let c = nb_c(pic, mb, x, y, w, list);
    predict_from(a, b, c, refidx)
}

/// [`predict_mv`] over the neighbours A, B and C.
fn predict_from(a: Nb, b: Nb, c: Nb, refidx: u8) -> [i32; 2] {
    let same = |n: Nb| n.refidx() == i32::from(refidx);
    let median = || {
        [
            median3(a.mv()[0], b.mv()[0], c.mv()[0]),
            median3(a.mv()[1], b.mv()[1], c.mv()[1]),
        ]
    };
    match [same(a), same(b), same(c)].iter().filter(|&&v| v).count() {
        0 => {
            if b == Nb::NotAvailable && c == Nb::NotAvailable && a != Nb::NotAvailable {
                a.mv()
            } else {
                median()
            }
        }
        1 => {
            if same(a) {
                a.mv()
            } else if same(b) {
                b.mv()
            } else {
                c.mv()
            }
        }
        _ => median(),
    }
}

/// Directional prediction of 16x8 partitions (clause 8.4.1.3, cases 2 and
/// 3): the top half takes B when its reference matches, the bottom half A.
fn predict_16x8(pic: &Picture, mb: usize, part: usize, refidx: u8, list: usize) -> [i32; 2] {
    let (x, y) = if part == 0 { (0, 0) } else { (0, 8) };
    let n = if part == 0 {
        nb(pic, mb, x, y - 1, list)
    } else {
        nb(pic, mb, x - 1, y, list)
    };
    if n.refidx() == i32::from(refidx) {
        return n.mv();
    }
    predict_mv(pic, mb, x, y, 16, refidx, list)
}

/// Directional prediction of 8x16 partitions (clause 8.4.1.3, cases 4 and
/// 5): the left half takes A when its reference matches, the right half C.
fn predict_8x16(pic: &Picture, mb: usize, part: usize, refidx: u8, list: usize) -> [i32; 2] {
    let (x, y) = if part == 0 { (0, 0) } else { (8, 0) };
    if part == 0 {
        let a = nb(pic, mb, x - 1, y, list);
        if a.refidx() == i32::from(refidx) {
            return a.mv();
        }
    } else {
        let c = nb_c(pic, mb, x, y, 8, list);
        if c.refidx() == i32::from(refidx) {
            return c.mv();
        }
    }
    predict_mv(pic, mb, x, y, 8, refidx, list)
}

/// P_Skip motion derivation (clause 8.4.1.1) as the oracle implements it:
/// refIdxL0 is zero and the vector is the median prediction, except that
/// an available left or top neighbour referencing index zero with a zero
/// vector, or a missing left or top neighbour, gives the zero vector.
fn predict_p_skip(pic: &Picture, mb: usize) -> [i32; 2] {
    let a = nb(pic, mb, -1, 0, 0);
    if a == Nb::NotAvailable {
        return [0; 2];
    }
    // An available left or top neighbour referencing index zero with a
    // zero vector makes the whole prediction the zero vector.
    let zero = |n: Nb| matches!(n, Nb::Used { refidx: 0, mv } if mv == [0; 2]);
    if zero(a) {
        return [0; 2];
    }
    let b = nb(pic, mb, 0, -1, 0);
    if b == Nb::NotAvailable {
        return [0; 2];
    }
    if zero(b) {
        return [0; 2];
    }
    let c = nb_c(pic, mb, 0, 0, 16, 0);
    let matches = |n: Nb| matches!(n, Nb::Used { refidx: 0, .. });
    let median = || {
        [
            median3(a.mv()[0], b.mv()[0], c.mv()[0]),
            median3(a.mv()[1], b.mv()[1], c.mv()[1]),
        ]
    };
    match [matches(a), matches(b), matches(c)]
        .iter()
        .filter(|&&v| v)
        .count()
    {
        1 => {
            if matches(a) {
                a.mv()
            } else if matches(b) {
                b.mv()
            } else {
                c.mv()
            }
        }
        _ => median(),
    }
}

/// How the two list predictions of one component combine (clauses 8.4.2.3
/// and 8.4.3): default averaging, explicit weights from the prediction
/// weight table, or implicit weights from the picture order counts.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Weighting {
    Default,
    /// `(log2_denom, weight_l0, weight_l1, offset_l0, offset_l1)`.
    Explicit(i32, i32, i32, i32, i32),
}

impl Weighting {
    /// One predicted sample of the component (equations 8-273 to 8-276).
    #[cfg(test)]
    fn sample(self, pred: [bool; 2], s0: i32, s1: i32, max: i32) -> i32 {
        match (self, pred) {
            (Weighting::Default, [true, false]) | (Weighting::Default, [false, true]) => {
                if pred[0] { s0 } else { s1 }
            }
            (Weighting::Default, [true, true]) => (s0 + s1 + 1) >> 1,
            (Weighting::Default, [false, false]) => 0,
            (Weighting::Explicit(..), [true, false]) => {
                let (log2, w, _, o, _) = self.explicit();
                Self::single(log2, w, o, s0, max)
            }
            (Weighting::Explicit(..), [false, true]) => {
                let (log2, _, w, _, o) = self.explicit();
                Self::single(log2, w, o, s1, max)
            }
            (Weighting::Explicit(..), [true, true]) => {
                let (log2, w0, w1, o0, o1) = self.explicit();
                // The oracle folds ((o0+o1+1)>>1) into the shifted sum via
                // ((o0+o1+1)|1) << log2, which equals the spec formula.
                ((s0 * w0 + s1 * w1 + (((o0 + o1 + 1) | 1) << log2)) >> (log2 + 1)).clamp(0, max)
            }
            (Weighting::Explicit(..), [false, false]) => 0,
        }
    }

    /// Combines the `W` sample wide predictions of the two lists into `dst`, whose rows are `row`
    /// samples apart: [`Self::sample`] with the weighting decided once. A list `pred` leaves out
    /// is not read.
    fn blend<const W: usize>(
        self,
        pred: [bool; 2],
        l0: &[u16],
        l1: &[u16],
        max: i32,
        dst: &mut [u16],
        row: usize,
    ) {
        let vector = match (self, pred) {
            (Weighting::Explicit(log2, w0, w1, o0, o1), [true, true]) => {
                let round = ((o0 + o1 + 1) | 1) << log2;
                simd::bi_weight::<W>(l0, l1, (w0, w1, round, log2), max, dst, row)
            }
            (Weighting::Explicit(log2, w0, w1, o0, o1), [first, second]) if first != second => {
                let (s, w, o) = if first { (l0, w0, o0) } else { (l1, w1, o1) };
                simd::weight::<W>(s, (w, o, log2), max, dst, row)
            }
            _ => false,
        };
        if vector {
            return;
        }
        match (self, pred) {
            (_, [false, false]) => rows::<W>(l0, l1, dst, row, |_, _, d| *d = [0; W]),
            (Weighting::Default, [true, false]) => rows::<W>(l0, l1, dst, row, |a, _, d| *d = *a),
            (Weighting::Default, [false, true]) => rows::<W>(l0, l1, dst, row, |_, b, d| *d = *b),
            (Weighting::Default, [true, true]) => rows::<W>(l0, l1, dst, row, |a, b, d| {
                for k in 0..W {
                    d[k] = ((u32::from(a[k]) + u32::from(b[k]) + 1) >> 1) as u16;
                }
            }),
            (Weighting::Explicit(log2, w0, w1, o0, o1), [true, true]) => {
                // Weights have eight bits and a sign, samples at most ten.
                let (w0, w1) = (w0 as i16, w1 as i16);
                let round = ((o0 + o1 + 1) | 1) << log2;
                rows::<W>(l0, l1, dst, row, |a, b, d| {
                    for k in 0..W {
                        let sum = i32::from(a[k] as i16) * i32::from(w0)
                            + i32::from(b[k] as i16) * i32::from(w1);
                        d[k] = ((sum + round) >> (log2 + 1)).clamp(0, max) as u16;
                    }
                });
            }
            (Weighting::Explicit(log2, w0, w1, o0, o1), [first, _]) => {
                let (w, o) = if first { (w0, o0) } else { (w1, o1) };
                rows::<W>(l0, l1, dst, row, |a, b, d| {
                    let s = if first { a } else { b };
                    for k in 0..W {
                        d[k] = Self::single(log2, w, o, i32::from(s[k]), max) as u16;
                    }
                });
            }
        }
    }

    #[cfg(test)]
    fn explicit(self) -> (i32, i32, i32, i32, i32) {
        match self {
            Weighting::Explicit(log2, w0, w1, o0, o1) => (log2, w0, w1, o0, o1),
            _ => (0, 0, 0, 0, 0),
        }
    }

    fn single(log2: i32, w: i32, o: i32, sample: i32, max: i32) -> i32 {
        let v = if log2 > 0 {
            ((sample * w + (1 << (log2 - 1))) >> log2) + o
        } else {
            sample * w + o
        };
        v.clamp(0, max)
    }
}

/// Runs `f` over the `W` sample wide rows of two predictions and of `dst`, `row` samples apart.
#[inline(always)]
fn rows<const W: usize>(
    l0: &[u16],
    l1: &[u16],
    dst: &mut [u16],
    row: usize,
    f: impl Fn(&[u16; W], &[u16; W], &mut [u16; W]),
) {
    let lists = l0.as_chunks::<W>().0.iter().zip(l1.as_chunks::<W>().0);
    for (y, (a, b)) in lists.enumerate() {
        f(a, b, (&mut dst[y * row..][..W]).try_into().unwrap());
    }
}

/// Everything an inter macroblock needs from outside the picture.
pub struct InterCtx<'a> {
    pub sps: &'a Sps,
    pub pps: &'a Pps,
    pub slice: &'a Slice,
    /// Resolved reference picture lists for this slice.
    pub list0: &'a [ResolvedRef<'a>],
    pub list1: &'a [ResolvedRef<'a>],
    /// Expanded MBAFF field reference lists `[top, bottom]` (empty when not MBAFF).
    pub field_list0: [&'a [ResolvedRef<'a>]; 2],
    pub field_list1: [&'a [ResolvedRef<'a>]; 2],
    /// Colocated picture of B_Direct; `None` when list 1 is empty.
    pub col: Option<&'a Colocated<'a>>,
    /// Picture order count of the current picture (field POC for field slices).
    pub poc: i32,
    /// Top/bottom field POCs of the current frame (used for MBAFF field MBs).
    pub field_poc: [i32; 2],
    /// Parity of the current picture (`Frame`, `Top`, or `Bottom`).
    pub curr_parity: Parity,
    /// The slice's explicit weight table has a non-default entry.
    pub use_weight: bool,
    pub weights: &'a PredWeights,
    /// The slice's weighted prediction, resolved once by [`InterCtx::resolve_weights`].
    pub weight_mode: WeightMode,
    /// Implicit list 0 weight per reference pair, `list1.len()` per list 0 entry
    /// ([`WeightMode::Implicit`] only).
    pub implicit: Vec<i32>,
    /// Implicit weights for MBAFF `[top, bottom]` field macroblocks.
    pub implicit_field: [Vec<i32>; 2],
}

/// The weighted prediction of a slice (clauses 8.4.2.3 and 8.4.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WeightMode {
    Default,
    /// The explicit table, on list 0 of P slices or both lists of B slices.
    Explicit {
        bipred: bool,
    },
    /// Implicit weights on bipredicted samples of B slices.
    Implicit,
}

impl<'a> InterCtx<'a> {
    /// Resolves the slice's weighted prediction once, instead of once per partition and
    /// component.
    pub fn resolve_weights(&mut self) {
        self.weight_mode = if self.slice.kind % 5 == 1 {
            match self.pps.weighted_bipred {
                1 if self.use_weight => WeightMode::Explicit { bipred: true },
                2 => WeightMode::Implicit,
                _ => WeightMode::Default,
            }
        } else if self.pps.weighted && self.use_weight {
            WeightMode::Explicit { bipred: false }
        } else {
            WeightMode::Default
        };
        if self.weight_mode == WeightMode::Implicit {
            self.implicit = (0..self.list0.len())
                .flat_map(|r0| (0..self.list1.len()).map(move |r1| (r0, r1)))
                .map(|(r0, r1)| implicit_weight_pair(self.poc, self.list0, self.list1, r0, r1))
                .collect();
            self.implicit_field = std::array::from_fn(|b| {
                let (l0, l1) = (self.field_list0[b], self.field_list1[b]);
                if l0.is_empty() || l1.is_empty() {
                    return Vec::new();
                }
                (0..l0.len())
                    .flat_map(|r0| (0..l1.len()).map(move |r1| (r0, r1)))
                    .map(|(r0, r1)| implicit_weight_pair(self.field_poc[b], l0, l1, r0, r1))
                    .collect()
            });
        } else {
            self.implicit = Vec::new();
            self.implicit_field = [Vec::new(), Vec::new()];
        }
    }

    #[inline]
    fn list_for(&self, mbaff_field: bool, bottom: usize, list: usize) -> &'a [ResolvedRef<'a>] {
        if mbaff_field {
            if list == 0 {
                self.field_list0[bottom]
            } else {
                self.field_list1[bottom]
            }
        } else if list == 0 {
            self.list0
        } else {
            self.list1
        }
    }

    #[inline]
    fn active_refs(&self, pic: &Picture, mb: usize, list: usize) -> usize {
        let base = self.slice.active_refs[list] as usize;
        if pic.mbaff && pic.mb[mb].field_mb {
            base * 2
        } else {
            base
        }
    }

    #[inline]
    fn mb_poc(&self, pic: &Picture, mb: usize) -> i32 {
        if pic.mbaff && pic.mb[mb].field_mb {
            let bottom = (mb / pic.width_mbs) & 1;
            self.field_poc[bottom]
        } else {
            self.poc
        }
    }
}

/// Where the motion data and slice map of a colocated picture live.
pub enum ColSource<'a> {
    /// Per 4x4 block motion data and the slice index of every macroblock
    /// of the whole picture.
    #[cfg_attr(not(test), allow(dead_code))]
    Flat {
        motion: &'a [Motion],
        mb_slice: &'a [u16],
    },
    /// The published rows of a (possibly still decoding) picture; read
    /// through `colocated`, which waits for the macroblock's row.
    Banded(&'a crate::Decoded),
}

impl ColSource<'_> {
    fn blocks(&self, mb: usize) -> &[Motion] {
        match self {
            ColSource::Flat { motion, .. } => &motion[mb * 16..mb * 16 + 16],
            ColSource::Banded(decoded) => decoded.mb_motion(mb),
        }
    }

    fn mb_slice(&self, mb: usize) -> Option<u16> {
        match self {
            ColSource::Flat { mb_slice, .. } => mb_slice.get(mb).copied(),
            ColSource::Banded(decoded) => decoded.mb_slice(mb),
        }
    }

    fn mb_field(&self, mb: usize) -> bool {
        match self {
            ColSource::Flat { .. } => false,
            ColSource::Banded(decoded) => decoded.mb_field(mb),
        }
    }
}

/// The colocated picture of B_Direct (clause 8.4.1.2).
pub struct Colocated<'a> {
    pub source: ColSource<'a>,
    /// Both fields when `RefPicList1[0]` is a PAFF complementary field pair (Table 8-5).
    pub field_source: Option<[ColSource<'a>; 2]>,
    /// Per slice of the colocated picture: the packed `(slot << 2) | parity`
    /// identity (or `u16::MAX` for none) of list 0 and list 1 entries.
    pub lists: [&'a [[u16; 32]]; 2],
    /// Per-field lists matching `field_source`.
    pub field_lists: Option<[[&'a [[u16; 32]]; 2]; 2]>,
    /// Whether the colocated picture is field-coded.
    pub field_pic: bool,
    /// Whether the colocated picture is an MBAFF frame.
    pub mbaff: bool,
    /// Whether the colocated picture is a long-term reference.
    pub long_term: bool,
    /// Per-field long-term flags (top, bottom).
    pub field_long: [bool; 2],
    /// POC of the colocated picture (Table 8-5 field POC when selected).
    pub poc: i32,
    /// Top/bottom field POCs of the colocated frame or field pair.
    pub field_poc: [i32; 2],
}

/// Resolved colocated picture view for one macroblock.
struct ColTarget<'a> {
    source: &'a ColSource<'a>,
    lists: [&'a [[u16; 32]]; 2],
    poc: i32,
    long_term: bool,
    col_field_pic: bool,
    col_mb_field: bool,
    col_mb_bot: bool,
    col_mbaff_field: bool,
}

/// The colocated picture of B_Direct for macroblock `mb`, once the
/// colocated macroblock rows are final.
fn colocated<'c>(ctx: &'c InterCtx<'c>, pic: &Picture, mb: usize) -> Result<ColTarget<'c>> {
    let col = ctx.col.ok_or_else(|| invalid("B slice without list 1"))?;
    let width_mbs = ctx.sps.width_mbs as usize;
    let mb_x = mb % width_mbs;
    let mb_y = mb / width_mbs;
    let cur_field_mb = pic.is_field_mb(mb);
    let cur_bottom = if pic.mbaff {
        (mb_y & 1) != 0
    } else {
        ctx.curr_parity == Parity::Bottom
    };
    let wait_src = |src: &ColSource<'_>, row: usize| -> Result<()> {
        if let ColSource::Banded(decoded) = src {
            decoded.wait_rows(row.min(decoded.height_mbs()))?;
        }
        Ok(())
    };
    if pic.mbaff
        && cur_field_mb
        && let (Some(fsrc), Some(flists)) = (&col.field_source, &col.field_lists)
    {
        let b = usize::from(cur_bottom);
        wait_src(&fsrc[b], mb_y / 2 + 1)?;
        return Ok(ColTarget {
            source: &fsrc[b],
            lists: flists[b],
            poc: col.field_poc[b],
            long_term: col.field_long[b],
            col_field_pic: true,
            col_mb_field: true,
            col_mb_bot: cur_bottom,
            col_mbaff_field: false,
        });
    }
    let wait_row = if pic.mbaff {
        if col.field_pic {
            mb_y / 2 + 1
        } else {
            (mb_y & !1) + 2
        }
    } else if cur_field_mb && !col.field_pic {
        2 * mb_y + 2
    } else if !cur_field_mb && col.field_pic {
        mb_y / 2 + 1
    } else if col.mbaff {
        (mb_y & !1) + 2
    } else {
        mb_y + 1
    };
    wait_src(&col.source, wait_row)?;
    let (target_poc, target_long_term) = if pic.mbaff && cur_field_mb {
        let b = usize::from(cur_bottom);
        (col.field_poc[b], col.field_long[b])
    } else {
        (col.poc, col.long_term)
    };
    if col.mbaff {
        let pair_y = if cur_field_mb && !pic.mbaff {
            mb_y
        } else {
            mb_y / 2
        };
        let col_top_mb = (2 * pair_y) * width_mbs + mb_x;
        let col_pair_field = col.source.mb_field(col_top_mb);
        if col_pair_field {
            let col_mb_bot = if cur_field_mb {
                cur_bottom
            } else {
                let cur_poc = ctx.mb_poc(pic, mb);
                (i64::from(col.field_poc[0]) - i64::from(cur_poc)).abs()
                    >= (i64::from(col.field_poc[1]) - i64::from(cur_poc)).abs()
            };
            return Ok(ColTarget {
                source: &col.source,
                lists: col.lists,
                poc: target_poc,
                long_term: target_long_term,
                col_field_pic: false,
                col_mb_field: true,
                col_mb_bot,
                col_mbaff_field: true,
            });
        }
    }
    Ok(ColTarget {
        source: &col.source,
        lists: col.lists,
        poc: target_poc,
        long_term: target_long_term,
        col_field_pic: col.field_pic,
        col_mb_field: col.field_pic,
        col_mb_bot: cur_bottom,
        col_mbaff_field: false,
    })
}

/// Maps a current MB and 8x8/4x4 block position to `(col_mb, col_i8, col_blk)`
/// per Table 8-8.
fn col_coords_for(
    ctx: &InterCtx,
    pic: &Picture,
    target: &ColTarget,
    mb: usize,
    i8: usize,
    four_i4: Option<usize>,
) -> (usize, usize, usize) {
    let width_mbs = ctx.sps.width_mbs as usize;
    let mb_x = mb % width_mbs;
    let mb_y = mb / width_mbs;
    let cur_field_mb = pic.is_field_mb(mb);
    let cur_pair_y = if cur_field_mb && !pic.mbaff {
        mb_y
    } else {
        mb_y / 2
    };
    let (x4, y4) = match four_i4 {
        Some(i4) => (2 * (i8 & 1) + (i4 & 1), 2 * (i8 >> 1) + (i4 >> 1)),
        None => (3 * (i8 & 1), 3 * (i8 >> 1)),
    };
    let y_col = y4 * 4;
    let (col_mb_y, col_x4, col_y4) = if cur_field_mb && !target.col_mb_field {
        let row_off = y_col / 8;
        let y_m = (2 * y_col) % 16;
        (2 * cur_pair_y + row_off, x4, y_m / 4)
    } else if !cur_field_mb && target.col_mb_field {
        let y_m = 8 * (mb_y & 1) + y_col / 2;
        let col_mb_y = if target.col_mbaff_field {
            2 * cur_pair_y + usize::from(target.col_mb_bot)
        } else {
            cur_pair_y
        };
        (col_mb_y, x4, y_m / 4)
    } else {
        let col_mb_y = if cur_field_mb && target.col_mbaff_field {
            2 * cur_pair_y + usize::from(target.col_mb_bot)
        } else if cur_field_mb && target.col_field_pic {
            cur_pair_y
        } else {
            mb_y
        };
        (col_mb_y, x4, y4)
    };
    let col_mb = col_mb_y * width_mbs + mb_x;
    let col_i8 = ((col_y4 >> 1) << 1) | (col_x4 >> 1);
    let col_blk = crate::intra::luma_block_idx(col_x4 * 4, col_y4 * 4);
    (col_mb, col_i8, col_blk)
}

#[cfg(test)]
fn col_coords(
    ctx: &InterCtx,
    col: &Colocated,
    mb: usize,
    i8: usize,
    four_i4: Option<usize>,
) -> (usize, usize, usize) {
    let mut pic = Picture::shaped_with_pool(ctx.sps, None, None);
    pic.field_pic = ctx.curr_parity.is_field();
    let target = ColTarget {
        source: &col.source,
        lists: col.lists,
        poc: col.poc,
        long_term: col.long_term,
        col_field_pic: col.field_pic,
        col_mb_field: col.field_pic,
        col_mb_bot: ctx.curr_parity == Parity::Bottom,
        col_mbaff_field: false,
    };
    col_coords_for(ctx, &pic, &target, mb, i8, four_i4)
}

impl ColTarget<'_> {
    fn blocks(&self, mb: usize) -> &[Motion] {
        self.source.blocks(mb)
    }

    fn mb_slice(&self, mb: usize) -> Option<u16> {
        self.source.mb_slice(mb)
    }

    /// The reference index the colocated 8x8 `i8` used on `list`
    /// (stored per 8x8, taken from the top-left 4x4 block), or negative
    /// when it did not use the list.
    fn refidx(&self, mb: usize, i8: usize, list: usize) -> i32 {
        let m = &self.blocks(mb)[8 * (i8 >> 1) + 4 * (i8 & 1)];
        if m.written && !m.intra && m.pred[list] {
            i32::from(m.refidx[list])
        } else if !m.written {
            0
        } else {
            -2
        }
    }

    /// The motion vector of Figure 6-10 block `blk`.
    fn mv_blk(&self, mb: usize, blk: usize, list: usize) -> [i32; 2] {
        let m = &self.blocks(mb)[blk];
        [i32::from(m.mv[list][0]), i32::from(m.mv[list][1])]
    }

    /// Maps a reference index the colocated picture used on `col_list`
    /// to the matching entry in the current list 0, defaulting to zero.
    fn map_to_list0(
        &self,
        ctx: &InterCtx,
        pic: &Picture,
        cur_mb: usize,
        col_mb: usize,
        col_list: usize,
        idx: i32,
    ) -> usize {
        if idx < 0 {
            return 0;
        }
        let Some(slice) = self.mb_slice(col_mb) else {
            return 0;
        };
        let Some(ids) = self.lists[col_list].get(slice as usize) else {
            return 0;
        };
        let mbaff_cur_field = pic.mbaff && pic.mb[cur_mb].field_mb;
        let cur_bottom = (cur_mb / pic.width_mbs) & 1;
        let list0 = ctx.list_for(mbaff_cur_field, cur_bottom, 0);
        if self.col_mbaff_field {
            let frame_idx = (idx >> 1) as usize;
            if frame_idx >= 32 {
                return 0;
            }
            let target = ids[frame_idx];
            if target == u16::MAX {
                return 0;
            }
            let target_slot = (target >> 2) as u8;
            let target_parity = Parity::from_bottom(self.col_mb_bot ^ ((idx & 1) != 0));
            if pic.is_field_mb(cur_mb)
                && let Some(pos) = list0
                    .iter()
                    .position(|r| r.slot == target_slot && r.parity == target_parity)
            {
                return pos;
            }
            return list0
                .iter()
                .position(|r| r.slot == target_slot)
                .unwrap_or(0);
        }
        if idx as usize >= 32 {
            return 0;
        }
        let target = ids[idx as usize];
        if target == u16::MAX {
            return 0;
        }
        if let Some(pos) = list0
            .iter()
            .position(|r| pack_refid(r.slot, r.parity) == target)
        {
            return pos;
        }
        let target_slot = (target >> 2) as u8;
        let target_parity = target & 3;
        let cur_field_parity = if pic.mbaff && pic.mb[cur_mb].field_mb {
            Parity::from_bottom(cur_bottom == 1)
        } else {
            ctx.curr_parity
        };
        if pic.is_field_mb(cur_mb)
            && target_parity == 0
            && let Some(pos) = list0
                .iter()
                .position(|r| r.slot == target_slot && r.parity == cur_field_parity)
        {
            return pos;
        }
        list0
            .iter()
            .position(|r| r.slot == target_slot)
            .unwrap_or(0)
    }

    fn intra(&self, mb: usize) -> bool {
        self.blocks(mb)[0].intra
    }

    fn uniform(&self, mb: usize) -> bool {
        let blocks = self.blocks(mb);
        let f = &blocks[0];
        blocks
            .iter()
            .all(|m| m.intra == f.intra && m.pred == f.pred && m.refidx == f.refidx && m.mv == f.mv)
    }

    fn halves(&self, mb: usize, rows: bool) -> bool {
        let same = |blocks: &[Motion]| {
            let f = &blocks[0];
            blocks.iter().all(|m| {
                m.intra == f.intra && m.pred == f.pred && m.refidx == f.refidx && m.mv == f.mv
            })
        };
        let blocks = self.blocks(mb);
        if rows {
            same(&blocks[..8]) && same(&blocks[8..])
        } else {
            let left = [0usize, 1, 2, 3, 8, 9, 10, 11];
            let right = [4usize, 5, 6, 7, 12, 13, 14, 15];
            same(&left.map(|i| blocks[i])) && same(&right.map(|i| blocks[i]))
        }
    }
}

#[cfg(test)]
impl Colocated<'_> {
    fn blocks(&self, mb: usize) -> &[Motion] {
        self.source.blocks(mb)
    }

    fn refidx(&self, mb: usize, i8: usize, list: usize) -> i32 {
        let m = &self.blocks(mb)[8 * (i8 >> 1) + 4 * (i8 & 1)];
        if m.written && !m.intra && m.pred[list] {
            i32::from(m.refidx[list])
        } else if !m.written {
            0
        } else {
            -2
        }
    }

    fn mv(&self, mb: usize, i8: usize, list: usize) -> [i32; 2] {
        let m = &self.blocks(mb)[5 * i8];
        [i32::from(m.mv[list][0]), i32::from(m.mv[list][1])]
    }

    fn mv4(&self, mb: usize, i8: usize, i4: usize, list: usize) -> [i32; 2] {
        let m = &self.blocks(mb)[8 * (i8 >> 1) + 4 * (i8 & 1) + 2 * (i4 >> 1) + (i4 & 1)];
        [i32::from(m.mv[list][0]), i32::from(m.mv[list][1])]
    }

    fn halves(&self, mb: usize, rows: bool) -> bool {
        let same = |blocks: &[Motion]| {
            let f = &blocks[0];
            blocks.iter().all(|m| {
                m.intra == f.intra && m.pred == f.pred && m.refidx == f.refidx && m.mv == f.mv
            })
        };
        let blocks = self.blocks(mb);
        if rows {
            same(&blocks[..8]) && same(&blocks[8..])
        } else {
            let left = [0usize, 1, 2, 3, 8, 9, 10, 11];
            let right = [4usize, 5, 6, 7, 12, 13, 14, 15];
            same(&left.map(|i| blocks[i])) && same(&right.map(|i| blocks[i]))
        }
    }
}

/// The distScaleFactor of one current list 0 reference (equations 8-194
/// to 8-197): 256 is identity, used when the temporal distance is zero or
/// the reference is long-term.
fn dist_scale_factor_for(cur_poc: i32, list0: &[ResolvedRef<'_>], poc1: i32, i: usize) -> i32 {
    let r = &list0[i];
    let poc0 = r.poc;
    let td = (i64::from(poc1) - i64::from(poc0)).clamp(-128, 127) as i32;
    if td == 0 || r.long {
        return 256;
    }
    let tb = (i64::from(cur_poc) - i64::from(poc0)).clamp(-128, 127) as i32;
    let tx = (16384 + (td.abs() >> 1)) / td;
    ((tb * tx + 32) >> 6).clamp(-1024, 1023)
}

#[cfg(test)]
fn dist_scale_factor(ctx: &InterCtx, poc1: i32, i: usize) -> i32 {
    dist_scale_factor_for(ctx.poc, ctx.list0, poc1, i)
}

/// The implicit biprediction weight of list 0 for the reference pair
/// (clause 8.4.3, equations 8-277 to 8-283): 32 unless both pictures are
/// short-term and the temporal distances differ.
fn implicit_weight_pair(
    cur_poc: i32,
    list0: &[ResolvedRef<'_>],
    list1: &[ResolvedRef<'_>],
    ref0: usize,
    ref1: usize,
) -> i32 {
    let r0 = &list0[ref0];
    let r1 = &list1[ref1];
    let mut w = 32;
    if !r0.long && !r1.long {
        let td = (i64::from(r1.poc) - i64::from(r0.poc)).clamp(-128, 127) as i32;
        if td != 0 {
            let tb = (i64::from(cur_poc) - i64::from(r0.poc)).clamp(-128, 127) as i32;
            let tx = (16384 + (td.abs() >> 1)) / td;
            let dsf = (tb * tx + 32) >> 8;
            if (-64..=128).contains(&dsf) {
                w = 64 - dsf;
            }
        }
    }
    w
}

#[cfg(test)]
fn implicit_weight(ctx: &InterCtx, ref0: usize, ref1: usize) -> i32 {
    implicit_weight_pair(ctx.poc, ctx.list0, ctx.list1, ref0, ref1)
}

/// The weighting of the three components of one partition from the slice's resolved
/// [`WeightMode`]: [`weighting`] per component.
fn weightings(
    ctx: &InterCtx,
    mbaff_field: bool,
    bottom: usize,
    pred: [bool; 2],
    refidx: [usize; 2],
) -> [Weighting; 3] {
    match ctx.weight_mode {
        WeightMode::Default => [Weighting::Default; 3],
        WeightMode::Implicit => {
            let (imp, l1_len) = if mbaff_field {
                (&ctx.implicit_field[bottom], ctx.field_list1[bottom].len())
            } else {
                (&ctx.implicit, ctx.list1.len())
            };
            let w = if pred == [true, true] {
                imp.get(refidx[0] * l1_len + refidx[1])
                    .filter(|_| refidx[1] < l1_len)
                    .copied()
                    .unwrap_or(32)
            } else {
                32
            };
            if w == 32 {
                [Weighting::Default; 3]
            } else {
                [Weighting::Explicit(5, w, 64 - w, 0, 0); 3]
            }
        }
        WeightMode::Explicit { bipred } => {
            let table = ctx.weights;
            let (depth_luma, depth_chroma) = (ctx.sps.depth_luma, ctx.sps.depth_chroma);
            std::array::from_fn(|c| {
                let entry = |list: usize| -> (i32, i32) {
                    // Clause 8.4.3: MBAFF field MBs index explicit tables by refIdx >> 1.
                    let idx = if mbaff_field {
                        refidx[list] >> 1
                    } else {
                        refidx[list]
                    };
                    let ((weight, offset), depth) = if c == 0 {
                        (table.luma[list][idx], depth_luma)
                    } else {
                        (table.chroma[list][idx][c - 1], depth_chroma)
                    };
                    // Equations 8-286..8-292: coded offsets are in 8-bit units.
                    (weight, offset * (1 << (depth - 8)))
                };
                let log2 = i32::from(if c == 0 {
                    table.luma_log2
                } else {
                    table.chroma_log2
                });
                let (w0, o0) = entry(0);
                let (w1, o1) = if bipred { entry(1) } else { (1, 0) };
                Weighting::Explicit(log2, w0, w1, o0, o1)
            })
        }
    }
}

/// The weighting of one component of one partition (clauses 8.4.2.3 and
/// 8.4.3): implicit weights apply to bipredicted samples only, explicit
/// ones to every prediction of the slice when the table is non-default.
/// The per-partition definition, kept as the oracle of [`weightings`].
#[cfg(test)]
fn weighting(ctx: &InterCtx, comp: usize, pred: [bool; 2], refidx: [usize; 2]) -> Weighting {
    let table = ctx.weights;
    let entry = |list: usize, i: usize, c: usize| -> (i32, i32) {
        let ((weight, offset), depth) = if c == 0 {
            (table.luma[list][i], ctx.sps.depth_luma)
        } else {
            (table.chroma[list][i][c - 1], ctx.sps.depth_chroma)
        };
        // Equations 8-286..8-292: coded offsets are in 8-bit units.
        (weight, offset * (1 << (depth - 8)))
    };
    let log2 = |c: usize| -> i32 {
        if c == 0 {
            i32::from(table.luma_log2)
        } else {
            i32::from(table.chroma_log2)
        }
    };
    if ctx.slice.kind % 5 == 1 {
        match ctx.pps.weighted_bipred {
            1 => {
                if !ctx.use_weight {
                    return Weighting::Default;
                }
                let (w0, o0) = entry(0, refidx[0], comp);
                let (w1, o1) = entry(1, refidx[1], comp);
                Weighting::Explicit(log2(comp), w0, w1, o0, o1)
            }
            2 if pred == [true, true] => {
                let w = implicit_weight(ctx, refidx[0], refidx[1]);
                if w == 32 {
                    Weighting::Default
                } else {
                    Weighting::Explicit(5, w, 64 - w, 0, 0)
                }
            }
            _ => Weighting::Default,
        }
    } else if ctx.pps.weighted && ctx.use_weight {
        let (w0, o0) = entry(0, refidx[0], comp);
        Weighting::Explicit(log2(comp), w0, 1, o0, 0)
    } else {
        Weighting::Default
    }
}

/// One motion compensated partition of the macroblock.
#[derive(Clone, Copy)]
struct Partition {
    /// Luma origin relative to the macroblock, and size in samples.
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    pred: [bool; 2],
    refidx: [u8; 2],
    /// Identity (DPB slot) of the referenced pictures, for deblocking.
    refid: [u16; 2],
    mv: [[i32; 2]; 2],
}

impl Partition {
    fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            x,
            y,
            w,
            h,
            pred: [false; 2],
            refidx: [0; 2],
            refid: [u16::MAX; 2],
            mv: [[0; 2]; 2],
        }
    }

    /// Motion compensates the partition into the prediction buffers of
    /// the macroblock (clauses 8.4.2.2 and 8.4.2.3).
    fn compensate(
        &self,
        ctx: &InterCtx,
        mbaff_field: bool,
        bottom: usize,
        mb_x: i32,
        mb_y: i32,
        out: &mut InterMb,
    ) -> Result<()> {
        let full = [mb_x + self.x, mb_y + self.y];
        let idx = [self.refidx[0] as usize, self.refidx[1] as usize];
        let depth = ctx.sps.depth_luma as i32;
        let depth_c = ctx.sps.depth_chroma as i32;
        let max = [(1 << depth) - 1, (1 << depth_c) - 1, (1 << depth_c) - 1];
        let (w, h) = (self.w as usize, self.h as usize);
        // 4:4:4 predicts Cb and Cr with the luma interpolation and the
        // luma geometry (clause 8.4.2.2); 4:2:0/4:2:2 halve the width.
        let chroma444 = ctx.sps.chroma == 3;
        // Log2 of the chroma subsampling factors.
        let (sub_x, sub_y) = match ctx.sps.chroma {
            1 => (1u32, 1u32),
            2 => (1, 0),
            _ => (0, 0),
        };
        let chroma_row = 16 >> sub_x;
        let (cw, ch) = (w >> sub_x, h >> sub_y);
        let InterMb {
            pred_luma,
            pred_chroma,
            lists,
            ..
        } = out;
        let weightings = weightings(ctx, mbaff_field, bottom, self.pred, idx);
        // Luma is read right away; chroma loads while luma is filtered.
        self.prefetch_chroma(ctx, mbaff_field, bottom, mb_x, mb_y);
        for comp in 0..3 {
            let (pw, ph) = if comp == 0 { (w, h) } else { (cw, ch) };
            let weighting = weightings[comp];
            let (dst, row, at) = if comp == 0 {
                (
                    &mut pred_luma[..],
                    16,
                    self.y as usize * 16 + self.x as usize,
                )
            } else {
                (
                    &mut pred_chroma[comp - 1][..],
                    chroma_row,
                    (self.y as usize >> sub_y) * chroma_row + (self.x as usize >> sub_x),
                )
            };
            let dst = &mut dst[at..];
            // One unweighted list over whole rows is the prediction itself.
            let whole = pw == row
                && self.pred[0] != self.pred[1]
                && matches!(weighting, Weighting::Default);
            for (list, used) in self.pred.iter().enumerate() {
                if !*used {
                    continue;
                }
                let pic = Self::pic_of(ctx, mbaff_field, bottom, list, self.refidx[list])?;
                if comp == 0 || chroma444 {
                    pic.wait_luma(full[1], self.mv[list][1], ph)?;
                } else {
                    pic.wait_chroma(full[1], self.mv[list][1], ph)?;
                }
                let out = if whole {
                    &mut dst[..pw * ph]
                } else {
                    &mut lists[list][..pw * ph]
                };
                if comp == 0 || chroma444 {
                    luma_block(pic, comp, full[0], full[1], self.mv[list], pw, ph, out);
                } else {
                    chroma_block(pic, comp - 1, full[0], full[1], self.mv[list], pw, ph, out);
                }
            }
            if whole {
                continue;
            }
            let [l0, l1] = &*lists;
            let (l0, l1) = (&l0[..pw * ph], &l1[..pw * ph]);
            match pw {
                16 => weighting.blend::<16>(self.pred, l0, l1, max[comp], dst, row),
                8 => weighting.blend::<8>(self.pred, l0, l1, max[comp], dst, row),
                4 => weighting.blend::<4>(self.pred, l0, l1, max[comp], dst, row),
                _ => weighting.blend::<2>(self.pred, l0, l1, max[comp], dst, row),
            }
        }
        Ok(())
    }

    /// Starts loading the chroma reference samples the partition reads, so they arrive while its
    /// luma is filtered. Only published rows are touched; nothing waits.
    fn prefetch_chroma(
        &self,
        ctx: &InterCtx,
        mbaff_field: bool,
        bottom: usize,
        mb_x: i32,
        mb_y: i32,
    ) {
        let full = [mb_x + self.x, mb_y + self.y];
        let (w, h) = (self.w as usize, self.h as usize);
        for list in 0..2 {
            if !self.pred[list] {
                continue;
            }
            let Ok(pic) = Self::pic_of(ctx, mbaff_field, bottom, list, self.refidx[list]) else {
                continue;
            };
            let mv = self.mv[list];
            if ctx.sps.chroma == 3 {
                // The six-tap window: two samples before, three after.
                let (lx, ly) = (full[0] + (mv[0] >> 2) - 2, full[1] + (mv[1] >> 2) - 2);
                let dims = (pic.width, pic.height);
                for p in 1..3 {
                    pic.prefetch(p, dims, lx, ly, w + 5, h + 5);
                }
            } else {
                let (cx, cy, _) = pic.chroma_source(full[0], full[1], mv);
                let ch = if ctx.sps.chroma == 1 { h >> 1 } else { h };
                let dims = (pic.chroma_width, pic.chroma_height);
                for p in 1..3 {
                    pic.prefetch(p, dims, cx, cy, (w >> 1) + 1, ch + 1);
                }
            }
        }
    }

    fn pic_of<'a>(
        ctx: &'a InterCtx<'a>,
        mbaff_field: bool,
        bottom: usize,
        list: usize,
        refidx: u8,
    ) -> Result<&'a RefPic<'a>> {
        let entries = ctx.list_for(mbaff_field, bottom, list);
        let entry = entries
            .get(refidx as usize)
            .ok_or_else(|| invalid("reference index out of range"))?;
        Ok(entry.pic)
    }
}

/// Writes the motion data of one partition into the per 4x4 block store
/// of the picture, so later macroblocks, the deblocking filter and future
/// colocated reads see it.
fn store_motion(pic: &mut Picture, mb: usize, p: &Partition) {
    for by in 0..(p.h / 4) {
        for bx in 0..(p.w / 4) {
            let block = mb * 16
                + crate::intra::luma_block_idx((p.x + bx * 4) as usize, (p.y + by * 4) as usize);
            let m = &mut pic.motion[block];
            m.written = true;
            m.intra = false;
            for list in 0..2 {
                m.pred[list] = p.pred[list];
                m.refidx[list] = p.refidx[list];
                m.refid[list] = if p.pred[list] {
                    p.refid[list]
                } else {
                    u16::MAX
                };
                m.mv[list] = [p.mv[list][0] as i16, p.mv[list][1] as i16];
            }
        }
    }
}

/// Marks all 16 blocks of the macroblock as intra with zero motion.
pub fn store_intra_motion(pic: &mut Picture, mb: usize) {
    for m in &mut pic.motion[mb * 16..mb * 16 + 16] {
        m.written = true;
        m.intra = true;
        m.pred = [false; 2];
        m.refidx = [0; 2];
        m.refid = [u16::MAX; 2];
        m.mv = [[0; 2]; 2];
    }
}

/// Reads `ref_idx_lX` of one partition (clause 7.3.5.2) and spreads it
/// over the partition's blocks, so the CABAC context of the next
/// partition's read sees it (clause 9.3.3.1.2).
fn read_refidx(
    pic: &mut Picture,
    front: &mut Front,
    mb: usize,
    p: &Partition,
    list: usize,
    count: usize,
) -> Result<u8> {
    let refidx = front.ref_idx(pic, mb, p.x, p.y, list, count)?;
    store_refidx(pic, mb, p.x, p.y, p.w, p.h, list, refidx);
    Ok(refidx)
}

/// Reads `mvd_lX`, stores its magnitudes for the CABAC context of the
/// next read, adds it to the predictor and wraps the result like the
/// oracle's 16 bit motion vector store (clauses 7.3.5.2 and 8.4.1).
fn read_mvd(
    pic: &mut Picture,
    front: &mut Front,
    mb: usize,
    p: &Partition,
    list: usize,
) -> Result<[i32; 2]> {
    let pred = match (p.w, p.h) {
        (16, 8) => predict_16x8(pic, mb, usize::from(p.y != 0), p.refidx[list], list),
        (8, 16) => predict_8x16(pic, mb, usize::from(p.x != 0), p.refidx[list], list),
        _ => predict_mv(pic, mb, p.x, p.y, p.w, p.refidx[list], list),
    };
    let mvd = front.mvd(pic, mb, p.x, p.y, list)?;
    store_mvd(pic, mb, p.x, p.y, p.w, p.h, list, &mvd);
    Ok([
        pred[0].wrapping_add(mvd[0]) as i16 as i32,
        pred[1].wrapping_add(mvd[1]) as i16 as i32,
    ])
}

/// Packed `(slot << 2) | parity` identity of `list`'s entry `refidx`.
fn slot_of(ctx: &InterCtx, pic: &Picture, mb: usize, list: usize, refidx: u8) -> Result<u16> {
    let mbaff_field = pic.mbaff && pic.mb[mb].field_mb;
    let bottom = (mb / pic.width_mbs) & 1;
    let entries = ctx.list_for(mbaff_field, bottom, list);
    let entry = entries
        .get(refidx as usize)
        .ok_or_else(|| invalid("reference index out of range"))?;
    Ok(pack_refid(entry.slot, entry.parity))
}

/// The decoded prediction of one inter macroblock. Macroblocks coded in
/// intra mode inside a P or B slice carry no prediction here; the picture
/// driver decodes them with the intra path.
pub struct InterMb {
    /// The macroblock type of an intra macroblock coded inside the P or B
    /// slice, with the Table 7-13/7-14 offset already removed.
    pub intra_type: Option<u32>,
    pub pred_luma: [u16; 256],
    pub pred_chroma: [[u16; 256]; 2],
    /// Whether all partitions are at least 8x8 and any direct partitions
    /// allow direct_8x8_inference, permitting transform_size_8x8_flag.
    pub all8x8: bool,
    /// Scratch of one macroblock: its partitions, and the predictions of both lists of one.
    parts: Vec<Partition>,
    lists: [[u16; 256]; 2],
}

impl InterMb {
    /// A macroblock to predict into, reused along a slice.
    pub fn new() -> Self {
        Self {
            intra_type: None,
            pred_luma: [0; 256],
            pred_chroma: [[0; 256]; 2],
            all8x8: false,
            parts: Vec::new(),
            lists: [[0; 256]; 2],
        }
    }

    /// Predicts every partition; together they cover the macroblock.
    fn compensate(&mut self, ctx: &InterCtx, pic: &Picture, mb: usize) -> Result<()> {
        let mb_x = (mb % pic.width_mbs) as i32 * 16;
        let mb_row = mb / pic.width_mbs;
        let mbaff_field = pic.mbaff && pic.mb[mb].field_mb;
        let bottom = mb_row & 1;
        let mb_y = if mbaff_field {
            (mb_row / 2) as i32 * 16
        } else {
            mb_row as i32 * 16
        };
        for i in 0..self.parts.len() {
            let p = self.parts[i];
            p.compensate(ctx, mbaff_field, bottom, mb_x, mb_y, self)?;
        }
        Ok(())
    }
}

/// Parses the motion data of one coded inter macroblock (clauses 7.3.5.1
/// and 7.3.5.2) and motion compensates it into `out`. The bitstream is consumed up to
/// and including the motion vector differences; the coded block pattern
/// and residual follow in the picture driver.
pub fn parse_mb(
    ctx: &InterCtx,
    pic: &mut Picture,
    front: &mut Front,
    mb: usize,
    out: &mut InterMb,
) -> Result<()> {
    let kind = ctx.slice.kind % 5;
    let mb_type = front.mb_type(pic, mb)?;
    // Intra macroblocks of P and B slices (Table 7-13/7-14 offsets).
    let intra_from = if kind == 0 { 5 } else { 23 };
    out.intra_type = mb_type.checked_sub(intra_from).filter(|&t| t <= 25);
    out.all8x8 = false;
    if out.intra_type.is_some() {
        store_intra_motion(pic, mb);
        return Ok(());
    }
    out.parts.clear();
    let parts = &mut out.parts;
    if kind == 0 {
        parse_p(ctx, pic, front, mb, mb_type, parts)?;
    } else {
        parse_b(ctx, pic, front, mb, mb_type, parts)?;
    }
    // The 8x8 transform requires no partition smaller than 8x8;
    // 16x16, 16x8 and 8x16 also qualify (clause 7.3.5). Direct 8x8
    // sub-macroblocks count when direct_8x8_inference allows).
    let has_direct = pic.motion[mb * 16..(mb + 1) * 16].iter().any(|m| m.direct);
    // Syntax eligibility depends on direct_8x8_inference_flag, even if
    // identical colocated motion let us merge direct predictions.
    out.all8x8 = parts.iter().all(|p| p.w >= 8 && p.h >= 8) && (ctx.sps.direct_8x8 || !has_direct);
    out.compensate(ctx, pic, mb)
}

/// Parses the motion data of a P_Skip or B_Skip macroblock and predicts
/// it into `out` (clauses 8.4.1.1 and 8.4.1.2 with the skip semantics of 7.4.5).
pub fn parse_skip(ctx: &InterCtx, pic: &mut Picture, mb: usize, out: &mut InterMb) -> Result<()> {
    out.intra_type = None;
    out.all8x8 = false;
    out.parts.clear();
    if ctx.slice.kind % 5 == 1 {
        // B_Skip is B_Direct_16x16: the macroblock counts as direct for
        // the CABAC context of the next mb_type (clause 9.3.3.1.1) and
        // its blocks never contribute to ref_idx's context.
        direct_16x16(ctx, pic, mb, &mut out.parts)?;
    } else {
        let mut p = Partition::new(0, 0, 16, 16);
        p.mv[0] = predict_p_skip(pic, mb);
        p.pred[0] = true;
        p.refid[0] = slot_of(ctx, pic, mb, 0, 0)?;
        store_motion(pic, mb, &p);
        out.parts.push(p);
    }
    out.compensate(ctx, pic, mb)
}

/// The motion of a B_Direct_16x16 or B_Skip macroblock, as few partitions as it needs.
fn direct_16x16(
    ctx: &InterCtx,
    pic: &mut Picture,
    mb: usize,
    parts: &mut Vec<Partition>,
) -> Result<()> {
    pic.mb[mb].direct16 = true;
    let blocks = direct(ctx, pic, mb, false)?;
    for i8 in 0..4 {
        store_direct(pic, ctx, mb, i8, &blocks, parts)?;
    }
    let first = blocks.of(0)[0];
    if (0..4).all(|i8| blocks.of(i8).iter().all(|b| *b == first)) {
        parts.clear();
        let mut p = direct_partition(0, false, 0, &first);
        (p.w, p.h) = (16, 16);
        parts.push(p);
    }
    Ok(())
}

/// The motion data of one derived direct block over the 4x4 blocks of 8x8
/// `i8` (sub-block `i4` when split).
fn direct_partition(i8: usize, four: bool, i4: usize, b: &DirectBlock) -> Partition {
    let (x, y, w, h) = if four {
        (
            8 * (i8 & 1) as i32 + 4 * (i4 & 1) as i32,
            8 * (i8 >> 1) as i32 + 4 * (i4 >> 1) as i32,
            4,
            4,
        )
    } else {
        (8 * (i8 & 1) as i32, 8 * (i8 >> 1) as i32, 8, 8)
    };
    let mut p = Partition::new(x, y, w, h);
    p.pred = b.pred;
    for list in 0..2 {
        if b.pred[list] {
            p.refidx[list] = b.refidx[list];
            p.mv[list] = b.mv[list];
        }
    }
    p
}

/// Stores the derived direct motion of 8x8 `i8` and adds its partitions to `parts`.
fn store_direct(
    pic: &mut Picture,
    ctx: &InterCtx,
    mb: usize,
    i8: usize,
    blocks: &DirectBlocks,
    parts: &mut Vec<Partition>,
) -> Result<()> {
    for (i4, b) in blocks.of(i8).iter().enumerate() {
        let mut p = direct_partition(i8, blocks.four, i4, b);
        parts.push(p);
        #[allow(clippy::needless_range_loop)]
        for list in 0..2 {
            if p.pred[list] {
                p.refid[list] = slot_of(ctx, pic, mb, list, p.refidx[list])?;
            }
        }
        // Blocks derived by B_Direct never contribute to the CABAC context
        // of ref_idx (clause 9.3.3.1.2).
        for by in 0..(p.h / 4) {
            for bx in 0..(p.w / 4) {
                let block = mb * 16
                    + crate::intra::luma_block_idx(
                        (p.x + bx * 4) as usize,
                        (p.y + by * 4) as usize,
                    );
                pic.motion[block].direct = true;
            }
        }
        store_motion(pic, mb, &p);
    }
    Ok(())
}

/// Direct motion data: one entry per 8x8 block, or four when split into 4x4.
#[derive(Default)]
struct DirectBlocks {
    blocks: [[DirectBlock; 4]; 4],
    four: bool,
}

impl DirectBlocks {
    fn of(&self, i8: usize) -> &[DirectBlock] {
        &self.blocks[i8][..if self.four { 4 } else { 1 }]
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct DirectBlock {
    pred: [bool; 2],
    refidx: [u8; 2],
    mv: [[i32; 2]; 2],
}

/// B_Direct of one macroblock, spatial or temporal (clause 8.4.1.2).
fn direct(ctx: &InterCtx, pic: &Picture, mb: usize, is_b8x8: bool) -> Result<DirectBlocks> {
    if ctx.slice.direct_spatial {
        direct_spatial(ctx, pic, mb, is_b8x8)
    } else {
        direct_temporal(ctx, pic, mb, is_b8x8)
    }
}

/// The colocated structure of the direct derivation: whether the whole
/// block takes the representative of macroblock position (0,0) (16x16),
/// and whether the 8x8 blocks split into 4x4 (direct_8x8_inference_flag
/// of 0 without a colocated 16x8/8x16 structure).
fn direct_structure(
    ctx: &InterCtx,
    target: &ColTarget,
    col_mb: usize,
    is_b8x8: bool,
) -> (bool, bool) {
    let intra = target.intra(col_mb);
    let sixteen = intra || (!is_b8x8 && target.uniform(col_mb));
    let halves = || target.halves(col_mb, true) || target.halves(col_mb, false);
    let four = !ctx.sps.direct_8x8 && !intra && !sixteen && (is_b8x8 || !halves());
    (sixteen, four)
}

/// Spatial B_Direct (clause 8.4.1.2.2): the reference indices are the
/// minimum of the neighbours' on each list, the vectors the neighbour
/// prediction, and colocated zero vectors replace them when the colocated
/// block references index zero with a near zero vector.
fn direct_spatial(ctx: &InterCtx, pic: &Picture, mb: usize, is_b8x8: bool) -> Result<DirectBlocks> {
    let target = colocated(ctx, pic, mb)?;
    let mut refidx = [-1i32; 2];
    let mut mv = [[0i32; 2]; 2];
    for list in 0..2 {
        let a = nb(pic, mb, -1, 0, list);
        let b = nb(pic, mb, 0, -1, list);
        let c = nb_c(pic, mb, 0, 0, 16, list);
        let used = [a, b, c].into_iter().filter(Nb::used);
        if let Some(min) = used.map(|n| n.refidx()).min() {
            refidx[list] = min;
            mv[list] = predict_from(a, b, c, min as u8);
        }
    }
    if refidx[0] < 0 && refidx[1] < 0 {
        refidx = [0; 2];
    }
    let neighbours = DirectBlock {
        pred: [refidx[0] >= 0, refidx[1] >= 0],
        refidx: [refidx[0].max(0) as u8, refidx[1].max(0) as u8],
        mv,
    };
    // The colocated motion only ever zeroes a vector of reference index zero.
    if (0..2).all(|list| refidx[list] != 0 || mv[list] == [0; 2]) {
        return Ok(DirectBlocks {
            blocks: [[neighbours; 4]; 4],
            four: false,
        });
    }
    let cur_field_mb = pic.is_field_mb(mb);
    let mixed = cur_field_mb != target.col_mb_field;
    let (base_col_mb, _, _) = col_coords_for(ctx, pic, &target, mb, 0, None);
    let (sixteen, four) = if mixed {
        (false, !ctx.sps.direct_8x8)
    } else {
        direct_structure(ctx, &target, base_col_mb, is_b8x8)
    };
    let mut out = DirectBlocks {
        four,
        ..Default::default()
    };
    for (i8, out_row) in out.blocks.iter_mut().enumerate() {
        let count = if four { 4 } else { 1 };
        for (i4, out_blk) in out_row.iter_mut().take(count).enumerate() {
            let mut blk = neighbours;
            let near_zero = |v: [i32; 2]| v[0].abs() <= 1 && v[1].abs() <= 1;
            let (col_mb, col_i8, col_blk) = if mixed {
                col_coords_for(ctx, pic, &target, mb, i8, four.then_some(i4))
            } else {
                let ci8 = if sixteen { 0 } else { i8 };
                let cblk = if sixteen {
                    0
                } else if four {
                    8 * (i8 >> 1) + 4 * (i8 & 1) + 2 * (i4 >> 1) + (i4 & 1)
                } else {
                    5 * i8
                };
                (base_col_mb, ci8, cblk)
            };
            let intra = target.intra(col_mb);
            let col_ref = target.refidx(col_mb, col_i8, 0);
            let col_ref1 = target.refidx(col_mb, col_i8, 1);
            // colZeroFlag always tests the unscaled colocated MV (clause 8.4.1.2.2).
            let colzero = !intra
                && !target.long_term
                && if col_ref >= 0 {
                    col_ref == 0 && near_zero(target.mv_blk(col_mb, col_blk, 0))
                } else {
                    col_ref1 == 0 && near_zero(target.mv_blk(col_mb, col_blk, 1))
                };
            if colzero {
                #[allow(clippy::needless_range_loop)]
                for list in 0..2 {
                    if refidx[list] == 0 {
                        blk.mv[list] = [0; 2];
                    }
                }
            }
            *out_blk = blk;
        }
    }
    Ok(out)
}

/// Temporal B_Direct (clause 8.4.1.2.1): the colocated vector is scaled by
/// the ratio of the picture order count distances and the current list 0
/// reference is the picture the colocated block referenced.
fn direct_temporal(
    ctx: &InterCtx,
    pic: &Picture,
    mb: usize,
    is_b8x8: bool,
) -> Result<DirectBlocks> {
    let target = colocated(ctx, pic, mb)?;
    let col_poc = target.poc;
    let cur_field_mb = pic.is_field_mb(mb);
    let mbaff_cur_field = pic.mbaff && pic.mb[mb].field_mb;
    let cur_bottom = (mb / pic.width_mbs) & 1;
    let cur_poc = ctx.mb_poc(pic, mb);
    let list0 = ctx.list_for(mbaff_cur_field, cur_bottom, 0);
    let mixed = cur_field_mb != target.col_mb_field;
    let (base_col_mb, _, _) = col_coords_for(ctx, pic, &target, mb, 0, None);
    let (sixteen, four) = if mixed {
        (false, !ctx.sps.direct_8x8)
    } else {
        direct_structure(ctx, &target, base_col_mb, is_b8x8)
    };
    let mut out = DirectBlocks {
        four,
        ..Default::default()
    };
    for (i8, out_row) in out.blocks.iter_mut().enumerate() {
        let count = if four { 4 } else { 1 };
        for (i4, out_blk) in out_row.iter_mut().take(count).enumerate() {
            let (col_mb, col_i8, col_blk) = if mixed {
                col_coords_for(ctx, pic, &target, mb, i8, four.then_some(i4))
            } else {
                let ci8 = if sixteen { 0 } else { i8 };
                let cblk = if sixteen {
                    0
                } else if four {
                    8 * (i8 >> 1) + 4 * (i8 & 1) + 2 * (i4 >> 1) + (i4 & 1)
                } else {
                    5 * i8
                };
                (base_col_mb, ci8, cblk)
            };
            let intra = target.intra(col_mb);
            let blk = if intra {
                DirectBlock {
                    pred: [true; 2],
                    refidx: [0; 2],
                    mv: [[0; 2]; 2],
                }
            } else {
                let raw0 = target.refidx(col_mb, col_i8, 0);
                let (col_list, raw, mut mv_col) = if raw0 >= 0 {
                    (0, raw0, target.mv_blk(col_mb, col_blk, 0))
                } else {
                    (
                        1,
                        target.refidx(col_mb, col_i8, 1),
                        target.mv_blk(col_mb, col_blk, 1),
                    )
                };
                if cur_field_mb && !target.col_mb_field {
                    // Frm_To_Fld: truncate toward zero.
                    mv_col[1] /= 2;
                } else if !cur_field_mb && target.col_mb_field {
                    // Fld_To_Frm.
                    mv_col[1] *= 2;
                }
                let ref0 = target.map_to_list0(ctx, pic, mb, col_mb, col_list, raw) as u8;
                let scale = dist_scale_factor_for(cur_poc, list0, col_poc, ref0 as usize);
                let mv0 = [
                    (scale * mv_col[0] + 128) >> 8,
                    (scale * mv_col[1] + 128) >> 8,
                ];
                let mv0_wrap = [mv0[0] as i16 as i32, mv0[1] as i16 as i32];
                DirectBlock {
                    pred: [true; 2],
                    refidx: [ref0, 0],
                    mv: [mv0_wrap, [mv0[0] - mv_col[0], mv0[1] - mv_col[1]]],
                }
            };
            *out_blk = blk;
        }
    }
    Ok(out)
}

/// The two partitions of a 16x8 (`vertical`) or 8x16 macroblock.
fn halves(vertical: bool) -> [Partition; 2] {
    [0, 8].map(|at| {
        if vertical {
            Partition::new(0, at, 16, 8)
        } else {
            Partition::new(at, 0, 8, 16)
        }
    })
}

/// Parses the motion of a P slice macroblock (Table 7-13 and 7-15).
fn parse_p(
    ctx: &InterCtx,
    pic: &mut Picture,
    front: &mut Front,
    mb: usize,
    mb_type: u32,
    parts: &mut Vec<Partition>,
) -> Result<()> {
    let refs0 = ctx.active_refs(pic, mb, 0);
    match mb_type {
        0 => {
            let mut p = Partition::new(0, 0, 16, 16);
            p.refidx[0] = read_refidx(pic, front, mb, &p, 0, refs0)?;
            p.refid[0] = slot_of(ctx, pic, mb, 0, p.refidx[0])?;
            p.mv[0] = read_mvd(pic, front, mb, &p, 0)?;
            p.pred[0] = true;
            store_motion(pic, mb, &p);
            parts.push(p);
        }
        1 | 2 => {
            let vertical = mb_type == 1;
            let mut locals = halves(vertical);
            for p in &mut locals {
                p.refidx[0] = read_refidx(pic, front, mb, p, 0, refs0)?;
                p.refid[0] = slot_of(ctx, pic, mb, 0, p.refidx[0])?;
            }
            for p in &mut locals {
                p.mv[0] = read_mvd(pic, front, mb, p, 0)?;
                p.pred[0] = true;
                // Store immediately: the second partition's prediction
                // reads the first one's blocks (the oracle's vector cache).
                store_motion(pic, mb, p);
            }
            for p in &locals {
                parts.push(*p);
            }
        }
        3 | 4 => {
            let refs0 = if mb_type == 4 { 1 } else { refs0 };
            parse_8x8(ctx, pic, front, mb, false, refs0, parts)?;
        }
        _ => return Err(invalid("P mb_type out of range")),
    }
    Ok(())
}

/// Parses the four sub-macroblocks of an 8x8 macroblock (Table 7-15 for
/// P, 7-17 for B): sub types, references, then the vector differences of
/// every sub-partition, direct sub-blocks taking derived motion.
fn parse_8x8(
    ctx: &InterCtx,
    pic: &mut Picture,
    front: &mut Front,
    mb: usize,
    b_slice: bool,
    refs0: usize,
    parts: &mut Vec<Partition>,
) -> Result<()> {
    let b_refs1 = ctx.active_refs(pic, mb, 1);
    let mut subs = [0u32; 4];
    for sub in &mut subs {
        *sub = front.sub_mb_type()?;
    }
    // Direct sub-blocks take their motion from the derivation and are
    // stored right away; the rest parse references first.
    if b_slice && subs.contains(&0) {
        let direct_blocks = direct(ctx, pic, mb, true)?;
        for (i8, _) in subs.iter().enumerate().filter(|&(_, sub)| *sub == 0) {
            store_direct(pic, ctx, mb, i8, &direct_blocks, parts)?;
        }
    }
    type Cell = (i32, i32, i32, i32);
    let layout = |sub: u32| -> Result<(&'static [Cell], [bool; 2])> {
        Ok(if b_slice {
            // Table 7-17: the 8x8 shape runs through L0, L1 and
            // bipredicted, then 8x4, 4x8 and 4x4 each do the same. Task
            // 411 round 3 verified this order against the reference
            // table and the mv-oracle (the unused list of a sub is not
            // exported per sub, but per macroblock).
            match sub {
                1 => (&[(0, 0, 8, 8)], [true, false]),
                2 => (&[(0, 0, 8, 8)], [false, true]),
                3 => (&[(0, 0, 8, 8)], [true, true]),
                4 => (&[(0, 0, 8, 4), (0, 4, 8, 4)], [true, false]),
                5 => (&[(0, 0, 4, 8), (4, 0, 4, 8)], [true, false]),
                6 => (&[(0, 0, 8, 4), (0, 4, 8, 4)], [false, true]),
                7 => (&[(0, 0, 4, 8), (4, 0, 4, 8)], [false, true]),
                8 => (&[(0, 0, 8, 4), (0, 4, 8, 4)], [true, true]),
                9 => (&[(0, 0, 4, 8), (4, 0, 4, 8)], [true, true]),
                10 => (
                    &[(0, 0, 4, 4), (4, 0, 4, 4), (0, 4, 4, 4), (4, 4, 4, 4)],
                    [true, false],
                ),
                11 => (
                    &[(0, 0, 4, 4), (4, 0, 4, 4), (0, 4, 4, 4), (4, 4, 4, 4)],
                    [false, true],
                ),
                12 => (
                    &[(0, 0, 4, 4), (4, 0, 4, 4), (0, 4, 4, 4), (4, 4, 4, 4)],
                    [true, true],
                ),
                _ => return Err(invalid("B sub_mb_type out of range")),
            }
        } else {
            match sub {
                0 => (&[(0, 0, 8, 8)], [true, false]),
                1 => (&[(0, 0, 8, 4), (0, 4, 8, 4)], [true, false]),
                2 => (&[(0, 0, 4, 8), (4, 0, 4, 8)], [true, false]),
                3 => (
                    &[(0, 0, 4, 4), (4, 0, 4, 4), (0, 4, 4, 4), (4, 4, 4, 4)],
                    [true, false],
                ),
                _ => return Err(invalid("P sub_mb_type out of range")),
            }
        })
    };
    // Reference indices per sub-macroblock and list (clause 7.3.5.1):
    // list 0 covers every sub-macroblock before list 1 starts, like the
    // vector differences below.
    let mut sub_refidx = [[0u8; 2]; 4];
    for list in 0..2 {
        #[allow(clippy::needless_range_loop)]
        for i8 in 0..4 {
            if b_slice && subs[i8] == 0 {
                continue;
            }
            let (_, uses) = layout(subs[i8])?;
            if !uses[list] {
                continue;
            }
            let count = if list == 0 { refs0 } else { b_refs1 };
            let origin = (8 * (i8 & 1) as i32, 8 * (i8 >> 1) as i32);
            let probe = Partition::new(origin.0, origin.1, 8, 8);
            sub_refidx[i8][list] = read_refidx(pic, front, mb, &probe, list, count)?;
        }
    }
    // Vector differences per sub-partition: list 0 covers every
    // sub-macroblock before list 1 starts (clause 7.3.5.1 order). The
    // oracle writes one sub-macroblock's reference cache (and its zero
    // vectors) only at that sub-macroblock's own turn; before that its
    // blocks read as unavailable to the C neighbours of the left-hand
    // sub-macroblocks, which fall back to D. The top-left blocks of the
    // right-hand sub-macroblocks (luma (8,0) and (8,8)) are those C
    // positions: mark them per list, and lift a mark at the sub's turn.
    let mut ranges: [std::ops::Range<usize>; 4] = std::array::from_fn(|_| 0..0);
    for (i8, range) in ranges.iter_mut().enumerate() {
        if b_slice && subs[i8] == 0 {
            continue;
        }
        let (cells, uses) = layout(subs[i8])?;
        let origin = (8 * (i8 & 1) as i32, 8 * (i8 >> 1) as i32);
        let start = parts.len();
        for &(dx, dy, w, h) in cells {
            let mut p = Partition::new(origin.0 + dx, origin.1 + dy, w, h);
            for list in 0..2 {
                p.pred[list] = uses[list];
                if uses[list] {
                    p.refidx[list] = sub_refidx[i8][list];
                }
            }
            parts.push(p);
        }
        *range = start..parts.len();
    }
    for block in [4usize, 12] {
        pic.motion[mb * 16 + block].u_not_avail = [true; 2];
    }
    #[allow(clippy::needless_range_loop)]
    for list in 0..2 {
        for (i8, range) in ranges.iter().enumerate() {
            // The sub-macroblock's turn: its reference cache entry is
            // written now, so its top-left block stops reading as
            // unavailable for this list.
            if matches!(i8, 1 | 3) {
                pic.motion[mb * 16 + if i8 == 1 { 4 } else { 12 }].u_not_avail[list] = false;
            }
            for p in &mut parts[range.clone()] {
                if !p.pred[list] {
                    continue;
                }
                p.refid[list] = slot_of(ctx, pic, mb, list, p.refidx[list])?;
                p.mv[list] = read_mvd(pic, front, mb, p, list)?;
                store_motion(pic, mb, p);
            }
        }
    }
    Ok(())
}

/// Per-partition list usage of the B two-partition modes (Table 7-14):
/// the first and second entry are partition 0 and partition 1. The `B_Bi_*`
/// names bipredict the FIRST half (task 411 found both halves assigned one
/// list there), so B_Bi_L0 is `[[L0+L1], [L0]]` and B_Bi_L1 is
/// `[[L0+L1], [L1]]`.
fn b_two_partition_lists(t: u32) -> [[bool; 2]; 2] {
    match t {
        // B_L0_L0: both halves list 0 (only one list).
        4 | 5 => [[true, false], [true, false]],
        // B_L1_L1: both halves list 1.
        6 | 7 => [[false, true], [false, true]],
        // B_L0_L1: first half list 0, second list 1.
        8 | 9 => [[true, false], [false, true]],
        // B_L1_L0.
        10 | 11 => [[false, true], [true, false]],
        // B_L0_Bi: first half list 0, second bipredicted.
        12 | 13 => [[true, false], [true, true]],
        // B_L1_Bi.
        14 | 15 => [[false, true], [true, true]],
        // B_Bi_L0: first half bipredicted, second list 0.
        16 | 17 => [[true, true], [true, false]],
        // B_Bi_L1: first half bipredicted, second list 1.
        18 | 19 => [[true, true], [false, true]],
        // B_Bi_Bi.
        20 | 21 => [[true, true], [true, true]],
        _ => [[false, false]; 2],
    }
}

/// Parses the motion of a B slice macroblock (Table 7-14 and 7-17).
fn parse_b(
    ctx: &InterCtx,
    pic: &mut Picture,
    front: &mut Front,
    mb: usize,
    mb_type: u32,
    parts: &mut Vec<Partition>,
) -> Result<()> {
    let refs = [ctx.active_refs(pic, mb, 0), ctx.active_refs(pic, mb, 1)];
    let per_part = b_two_partition_lists;
    match mb_type {
        0 => {
            // B_Direct_16x16 counts as a direct macroblock for the CABAC
            // context of the next mb_type (clause 9.3.3.1.1).
            direct_16x16(ctx, pic, mb, parts)?;
        }
        1..=3 => {
            let uses = [mb_type == 1 || mb_type == 3, mb_type == 2 || mb_type == 3];
            let mut p = Partition::new(0, 0, 16, 16);
            for list in 0..2 {
                if uses[list] {
                    p.refidx[list] = read_refidx(pic, front, mb, &p, list, refs[list])?;
                    p.refid[list] = slot_of(ctx, pic, mb, list, p.refidx[list])?;
                }
            }
            #[allow(clippy::needless_range_loop)]
            for list in 0..2 {
                if uses[list] {
                    p.mv[list] = read_mvd(pic, front, mb, &p, list)?;
                    p.pred[list] = true;
                }
            }
            store_motion(pic, mb, &p);
            parts.push(p);
        }
        4..=21 => {
            let vertical = matches!(mb_type, 4 | 6 | 8 | 10 | 12 | 14 | 16 | 18 | 20);
            let uses = per_part(mb_type);
            let mut locals = halves(vertical);
            #[allow(clippy::needless_range_loop)]
            for list in 0..2 {
                for (i, p) in locals.iter_mut().enumerate() {
                    if !uses[i][list] {
                        continue;
                    }
                    p.refidx[list] = read_refidx(pic, front, mb, p, list, refs[list])?;
                    p.refid[list] = slot_of(ctx, pic, mb, list, p.refidx[list])?;
                }
            }
            for list in 0..2 {
                for p in &mut locals {
                    if !p.refid_set(list) {
                        continue;
                    }
                    p.mv[list] = read_mvd(pic, front, mb, p, list)?;
                    p.pred[list] = true;
                    // Store immediately: the second partition's
                    // prediction reads the first one's blocks (the
                    // oracle's vector cache).
                    store_motion(pic, mb, p);
                }
            }
            for p in &locals {
                parts.push(*p);
            }
        }
        22 => {
            parse_8x8(ctx, pic, front, mb, true, refs[0], parts)?;
        }
        _ => return Err(invalid("B mb_type out of range")),
    }
    Ok(())
}

impl Partition {
    /// Whether `list`'s reference index has been parsed for this
    /// partition (the per-partition list usage of Table 7-14).
    fn refid_set(&self, list: usize) -> bool {
        self.refid[list] != u16::MAX
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_blend_matches_its_samples() {
        fn check<const W: usize>(weighting: Weighting, pred: [bool; 2], max: i32) {
            const ROW: usize = 16;
            let l: [[u16; 256]; 2] = std::array::from_fn(|list| {
                std::array::from_fn(|k| ((k * (list * 2 + 3) * 37) as i32 % (max + 1)) as u16)
            });
            let mut got = [7u16; 16 * ROW];
            let n = W * 16;
            weighting.blend::<W>(pred, &l[0][..n], &l[1][..n], max, &mut got, ROW);
            for (k, &v) in got.iter().enumerate() {
                let (x, y) = (k % ROW, k / ROW);
                let want = if x < W {
                    let at = y * W + x;
                    weighting.sample(pred, i32::from(l[0][at]), i32::from(l[1][at]), max) as u16
                } else {
                    7
                };
                assert_eq!(v, want, "{W} {pred:?} {x},{y}");
            }
        }
        for depth in [8, 10] {
            let max = (1 << depth) - 1;
            for pred in [[false, false], [true, false], [false, true], [true, true]] {
                let mut all = vec![Weighting::Default];
                for log2 in [0, 1, 5, 7] {
                    for (w0, w1) in [(1 << log2, 1 << log2), (-128, 127), (128, -64), (3, 0)] {
                        for (o0, o1) in [(0, 0), (-512, 3), (127, -127)] {
                            all.push(Weighting::Explicit(log2, w0, w1, o0, o1));
                        }
                    }
                }
                for w in all {
                    check::<16>(w, pred, max);
                    check::<8>(w, pred, max);
                    check::<4>(w, pred, max);
                    check::<2>(w, pred, max);
                }
            }
        }
    }

    /// `blend` (AVX2 where the processor has it) against the per-sample oracle: every width
    /// and height of a partition, 8 and 10 bit, predictions all 0, all maximum and random,
    /// default averaging, implicit weights and explicit weights with every log2 denominator,
    /// negative weights and offsets, list 0, list 1 and both.
    #[test]
    fn vector_blend_matches_the_sample_oracle() {
        fn check<const W: usize>(
            rand: &mut impl FnMut() -> u64,
            weighting: Weighting,
            pred: [bool; 2],
            max: i32,
            kind: usize,
        ) -> usize {
            const ROW: usize = 16;
            let mut cases = 0;
            for h in [2, 4, 8, 16] {
                let n = W * h;
                let l: [Vec<u16>; 2] = std::array::from_fn(|_| {
                    (0..n)
                        .map(|_| match kind {
                            0 => 0,
                            1 => max as u16,
                            _ => (rand() % (max as u64 + 1)) as u16,
                        })
                        .collect()
                });
                let mut got = [0xaaaau16; 16 * ROW];
                weighting.blend::<W>(pred, &l[0], &l[1], max, &mut got, ROW);
                for (k, &v) in got.iter().enumerate() {
                    let (x, y) = (k % ROW, k / ROW);
                    let want = if x < W && y < h {
                        let at = y * W + x;
                        let (a, b) = (i32::from(l[0][at]), i32::from(l[1][at]));
                        weighting.sample(pred, a, b, max) as u16
                    } else {
                        0xaaaa
                    };
                    assert_eq!(
                        v, want,
                        "{weighting:?} {pred:?} {W}x{h} max {max} at {x},{y}"
                    );
                }
                cases += 1;
            }
            cases
        }
        eprintln!("avx2 kernels: {}", simd::avx2());
        let mut seed = 0x853c_49e6_748f_ea9bu64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut cases = 0;
        for depth in [8, 10] {
            let max = (1 << depth) - 1;
            let o_max = 127 << (depth - 8);
            let mut all = vec![Weighting::Default];
            for w in [-64, 0, 21, 32, 64, 128] {
                all.push(Weighting::Explicit(5, w, 64 - w, 0, 0));
            }
            for log2 in 0..=7 {
                let mut pairs = vec![(1 << log2, 1 << log2), (-128, 127), (127, -128), (0, 0)];
                for _ in 0..4 {
                    let mut w = || (rand() % 256) as i32 - 128;
                    pairs.push((w(), w()));
                }
                for (w0, w1) in pairs {
                    for (o0, o1) in [(0, 0), (-o_max - 1, o_max), (o_max, -o_max - 1), (-3, 5)] {
                        all.push(Weighting::Explicit(log2, w0, w1, o0, o1));
                    }
                }
            }
            for w in all {
                for pred in [[true, false], [false, true], [true, true]] {
                    for kind in 0..3 {
                        cases += check::<16>(&mut rand, w, pred, max, kind);
                        cases += check::<8>(&mut rand, w, pred, max, kind);
                        cases += check::<4>(&mut rand, w, pred, max, kind);
                        cases += check::<2>(&mut rand, w, pred, max, kind);
                    }
                }
            }
        }
        eprintln!("blend cases: {cases}");
    }

    #[test]
    fn distant_legal_pocs_clip_before_temporal_scaling() {
        let sps = crate::tests::test_sps();
        let pps = crate::tests::test_pps();
        let pic = crate::tests::test_picture();
        let dummy = RefPic {
            planes: crate::mc::Planes::Flat {
                luma: &[],
                cb: &[],
                cr: &[],
            },
            view: crate::mc::FieldView::Frame,
            stride: 0,
            chroma_stride: 0,
            width: 0,
            height: 0,
            chroma_width: 0,
            chroma_height: 0,
            chroma_mv_y_offset: 0,
            depth: 8,
        };
        let list0 = [ResolvedRef {
            poc: -1_500_000_000,
            long: false,
            slot: 0,
            parity: Parity::Frame,
            pic: &dummy,
        }];
        let list1 = [ResolvedRef {
            poc: 1_500_000_000,
            long: false,
            slot: 1,
            parity: Parity::Frame,
            pic: &dummy,
        }];
        let weights = PredWeights {
            luma_log2: 0,
            chroma_log2: 0,
            luma: [[(1, 0); 32]; 2],
            chroma: [[[(1, 0); 2]; 32]; 2],
        };
        let ctx = InterCtx {
            sps: &sps,
            pps: &pps,
            slice: &pic.slices[0],
            list0: &list0,
            list1: &list1,
            field_list0: [&[], &[]],
            field_list1: [&[], &[]],
            col: None,
            poc: -1_499_999_900,
            field_poc: [-1_499_999_900; 2],
            curr_parity: Parity::Frame,
            use_weight: false,
            weights: &weights,
            weight_mode: WeightMode::Default,
            implicit: Vec::new(),
            implicit_field: [Vec::new(), Vec::new()],
        };
        // td=127, tb=100, tx=129: DSF=202; implicit L0 weight=14.
        assert_eq!(dist_scale_factor(&ctx, 1_500_000_000, 0), 202);
        assert_eq!(implicit_weight(&ctx, 0, 0), 14);
    }

    /// The weighting resolved once per slice equals the per-partition definition for every slice
    /// kind, table mode, list pair and component.
    #[test]
    fn slice_resolved_weights_match_the_per_partition_weighting() {
        let mut sps = crate::tests::test_sps();
        sps.depth_luma = 10;
        sps.depth_chroma = 10;
        let mut pic = crate::tests::test_picture();
        let dummy = RefPic {
            planes: crate::mc::Planes::Flat {
                luma: &[],
                cb: &[],
                cr: &[],
            },
            view: crate::mc::FieldView::Frame,
            stride: 0,
            chroma_stride: 0,
            width: 0,
            height: 0,
            chroma_width: 0,
            chroma_height: 0,
            chroma_mv_y_offset: 0,
            depth: 10,
        };
        let pocs = [-8, 4, 12, -2, 20, 6];
        let mk = |i: usize| ResolvedRef {
            poc: pocs[i],
            long: i == 4,
            slot: i as u8,
            parity: Parity::Frame,
            pic: &dummy,
        };
        let list0 = [mk(0), mk(3), mk(1), mk(4)];
        let list1 = [mk(2), mk(5), mk(4)];
        let mut weights = PredWeights {
            luma_log2: 5,
            chroma_log2: 3,
            luma: [[(1, 0); 32]; 2],
            chroma: [[[(1, 0); 2]; 32]; 2],
        };
        for list in 0..2 {
            for i in 0..32 {
                let v = (list * 32 + i) as i32;
                weights.luma[list][i] = (v * 7 % 255 - 128, v * 5 % 255 - 128);
                weights.chroma[list][i] = [(v * 3 % 255 - 128, -v), (v * 11 % 255 - 128, v)];
            }
        }
        let mut cases = 0;
        for kind in [0, 1, 5, 6] {
            for weighted in [false, true] {
                for bipred_idc in 0..3 {
                    for use_weight in [false, true] {
                        pic.slices[0].kind = kind;
                        let mut pps = crate::tests::test_pps();
                        pps.weighted = weighted;
                        pps.weighted_bipred = bipred_idc;
                        let mut ctx = InterCtx {
                            sps: &sps,
                            pps: &pps,
                            slice: &pic.slices[0],
                            list0: &list0,
                            list1: &list1,
                            field_list0: [&[], &[]],
                            field_list1: [&[], &[]],
                            col: None,
                            poc: 3,
                            field_poc: [3; 2],
                            curr_parity: Parity::Frame,
                            use_weight,
                            weights: &weights,
                            weight_mode: WeightMode::Default,
                            implicit: Vec::new(),
                            implicit_field: [Vec::new(), Vec::new()],
                        };
                        ctx.resolve_weights();
                        for pred in [[true, false], [false, true], [true, true]] {
                            for r0 in 0..list0.len() {
                                for r1 in 0..list1.len() {
                                    let got = weightings(&ctx, false, 0, pred, [r0, r1]);
                                    for (c, got) in got.iter().enumerate() {
                                        assert_eq!(
                                            *got,
                                            weighting(&ctx, c, pred, [r0, r1]),
                                            "kind={kind} weighted={weighted} idc={bipred_idc} \
                                             use={use_weight} pred={pred:?} refs={r0}/{r1} comp={c}"
                                        );
                                        cases += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 4 * 2 * 3 * 2 * 3 * 12 * 3);
    }

    /// Motion data of one 4x4 block for the colocated read tests: each
    /// block carries its Figure 6-10 index as its vector.
    fn indexed_motion() -> Vec<Motion> {
        (0..16)
            .map(|b| Motion {
                written: true,
                intra: false,
                pred: [true, false],
                refidx: [b as u8; 2],
                refid: [b as u16; 2],
                mv: [[b as i16, b as i16]; 2],
                u_not_avail: [false; 2],
                direct: false,
            })
            .collect()
    }

    /// The colocated reads must follow the Figure 6-10 block scan: the
    /// representative block of 8x8 `i8` is `5 * i8` (the spec's
    /// `luma4x4BlkIdx = 5 * mbPartIdx`), the 8x8's top-left is `4 * i8`,
    /// and the 4x4 `i4` of 8x8 `i8` sits at
    /// `8 * (i8 >> 1) + 4 * (i8 & 1) + 2 * (i4 >> 1) + (i4 & 1)`.
    /// Task 411 found these reading the raster positions instead of the
    /// scan positions.
    #[test]
    fn colocated_reads_follow_the_figure_6_10_scan() {
        let motion = indexed_motion();
        let slices = vec![[u16::MAX; 32]; 1];
        let mb_slice = vec![0u16; 1];
        let col = Colocated {
            source: ColSource::Flat {
                motion: &motion,
                mb_slice: &mb_slice,
            },
            field_source: None,
            lists: [&slices, &slices],
            field_lists: None,
            field_pic: false,
            mbaff: false,
            long_term: false,
            field_long: [false; 2],
            poc: 0,
            field_poc: [0; 2],
        };
        for i8 in 0..4usize {
            assert_eq!(
                col.mv(0, i8, 0),
                [5 * i8 as i32; 2],
                "representative of i8={i8}"
            );
            assert_eq!(col.refidx(0, i8, 0), 4 * i8 as i32, "top-left of i8={i8}");
            for i4 in 0..4usize {
                let want = 8 * (i8 >> 1) + 4 * (i8 & 1) + 2 * (i4 >> 1) + (i4 & 1);
                assert_eq!(col.mv4(0, i8, i4, 0), [want as i32; 2], "i8={i8} i4={i4}");
            }
        }
    }

    /// `halves` splits the picture column sets of Figure 6-10 (scan blocks
    /// 0-3 and 8-11 are the left half) and the row sets (0-7 the top).
    #[test]
    fn colocated_halves_split_the_columns() {
        let lists = vec![[u16::MAX; 32]; 1];
        let mb_slice = vec![0u16; 1];
        let uniform: Vec<Motion> = indexed_motion()
            .iter()
            .map(|m| Motion {
                refidx: [0; 2],
                mv: [[1, 2]; 2],
                ..*m
            })
            .collect();
        let col = Colocated {
            source: ColSource::Flat {
                motion: &uniform,
                mb_slice: &mb_slice,
            },
            field_source: None,
            lists: [&lists, &lists],
            field_lists: None,
            field_pic: false,
            mbaff: false,
            long_term: false,
            field_long: [false; 2],
            poc: 0,
            field_poc: [0; 2],
        };
        assert!(col.halves(0, false), "left/right halves");
        assert!(col.halves(0, true), "top/bottom halves");
        // Left half x < 8 (blocks 0-3, 8-11) against right half x >= 8:
        // the column split holds, the row split does not.
        let split: Vec<Motion> = indexed_motion()
            .iter()
            .enumerate()
            .map(|(b, m)| {
                let left = b < 4 || (8..12).contains(&b);
                Motion {
                    refidx: [u8::from(left); 2],
                    mv: [[i16::from(left), 0]; 2],
                    ..*m
                }
            })
            .collect();
        let col = Colocated {
            source: ColSource::Flat {
                motion: &split,
                mb_slice: &mb_slice,
            },
            field_source: None,
            lists: [&lists, &lists],
            field_lists: None,
            field_pic: false,
            mbaff: false,
            long_term: false,
            field_long: [false; 2],
            poc: 0,
            field_poc: [0; 2],
        };
        assert!(col.halves(0, false), "left/right halves of a column split");
        assert!(!col.halves(0, true), "top/bottom halves of a column split");
    }

    /// The explicit weighted prediction of list 0 must apply the list 0
    /// offset: task 411 found the sample() destructure discarding `o0` and
    /// using `o1` for the list 0 monopredicted case.
    #[test]
    fn explicit_luma_weighting_applies_the_l0_offset() {
        let w = Weighting::Explicit(4, 5, 1, -6, 0);
        assert_eq!(w.sample([true, false], 129, 0, 255), 34);
        let w = Weighting::Explicit(4, 1, 5, -6, 7);
        assert_eq!(w.sample([false, true], 0, 129, 255), 47);
        // Biprediction keeps folding both offsets like the oracle:
        // ((100*64 + 100*64 + ((-109)|1) << 6) >> 7) = 5824 >> 7 = 45.
        let w = Weighting::Explicit(6, 64, 64, -55, -55);
        assert_eq!(w.sample([true, true], 100, 100, 255), 45);
        // Default weights with zero offsets stay the plain average.
        let w = Weighting::Explicit(6, 64, 64, 0, 0);
        assert_eq!(w.sample([true, true], 100, 102, 255), 101);
    }

    /// The B_Bi_L0 and B_Bi_L1 rows of Table 7-14: the first half is
    /// bipredicted and the second half uses a single list (task 411 found
    /// both halves assigned one list).
    #[test]
    fn b_bi_l0_partitions_bipredict_the_first_half() {
        assert_eq!(b_two_partition_lists(16), [[true, true], [true, false]]);
        assert_eq!(b_two_partition_lists(17), [[true, true], [true, false]]);
        assert_eq!(b_two_partition_lists(18), [[true, true], [false, true]]);
        assert_eq!(b_two_partition_lists(19), [[true, true], [false, true]]);
        // The unipartition-list rows keep their single list per half.
        assert_eq!(b_two_partition_lists(4), [[true, false], [true, false]]);
        assert_eq!(b_two_partition_lists(9), [[true, false], [false, true]]);
        assert_eq!(b_two_partition_lists(12), [[true, false], [true, true]]);
        assert_eq!(b_two_partition_lists(20), [[true, true], [true, true]]);
    }

    #[test]
    fn col_coords_table_8_8_field_current_frame_colocated() {
        let mut sps = crate::tests::test_sps();
        sps.width_mbs = 4;
        let pps = crate::tests::test_pps();
        let pic = crate::tests::test_picture();
        let weights = PredWeights {
            luma_log2: 0,
            chroma_log2: 0,
            luma: [[(1, 0); 32]; 2],
            chroma: [[[(1, 0); 2]; 32]; 2],
        };
        let lists = vec![[u16::MAX; 32]; 1];
        let col = Colocated {
            source: ColSource::Flat {
                motion: &[],
                mb_slice: &[],
            },
            field_source: None,
            lists: [&lists, &lists],
            field_lists: None,
            field_pic: false,
            mbaff: false,
            long_term: false,
            field_long: [false; 2],
            poc: 0,
            field_poc: [0; 2],
        };
        let ctx = InterCtx {
            sps: &sps,
            pps: &pps,
            slice: &pic.slices[0],
            list0: &[],
            list1: &[],
            field_list0: [&[], &[]],
            field_list1: [&[], &[]],
            col: Some(&col),
            poc: 0,
            field_poc: [0; 2],
            curr_parity: Parity::Top,
            use_weight: false,
            weights: &weights,
            weight_mode: WeightMode::Default,
            implicit: Vec::new(),
            implicit_field: [Vec::new(), Vec::new()],
        };
        let width_mbs = sps.width_mbs as usize;
        let (mb_x, mb_y) = (1, 2);
        let mb = mb_y * width_mbs + mb_x;
        let top_row = (2 * mb_y) * width_mbs + mb_x;
        let bot_row = (2 * mb_y + 1) * width_mbs + mb_x;
        assert_eq!(col_coords(&ctx, &col, mb, 0, None), (top_row, 0, 0));
        assert_eq!(col_coords(&ctx, &col, mb, 1, None), (top_row, 1, 5));
        assert_eq!(col_coords(&ctx, &col, mb, 2, None), (bot_row, 2, 8));
        assert_eq!(col_coords(&ctx, &col, mb, 3, None), (bot_row, 3, 13));
    }

    #[test]
    fn mbaff_colocated_tie_and_parity_rules() {
        let mut sps = crate::tests::test_sps();
        sps.width_mbs = 2;
        sps.height_map_units = 2;
        sps.frame_only = false;
        sps.mbaff = true;
        let pps = crate::tests::test_pps();
        let mut pic = Picture::new(&sps);
        pic.mbaff = true;
        let mut slice = crate::tests::test_picture().slices.remove(0);
        slice.kind = 1;
        let weights = PredWeights {
            luma_log2: 0,
            chroma_log2: 0,
            luma: [[(1, 0); 32]; 2],
            chroma: [[[(1, 0); 2]; 32]; 2],
        };
        let lists = [[u16::MAX; 32]];
        let motion = vec![Motion::default(); 8 * 16];
        let mb_slice = vec![0u16; 8];

        // (a) MBAFF field MB against frame-coded col uses field_poc[cur_bottom] / field_long[cur_bottom].
        let col_frame = Colocated {
            source: ColSource::Flat {
                motion: &motion,
                mb_slice: &mb_slice,
            },
            field_source: None,
            lists: [&lists, &lists],
            field_lists: None,
            field_pic: false,
            mbaff: false,
            long_term: false,
            field_long: [false, true],
            poc: 100,
            field_poc: [10, 20],
        };
        let ctx_frame = InterCtx {
            sps: &sps,
            pps: &pps,
            slice: &slice,
            list0: &[],
            list1: &[],
            field_list0: [&[], &[]],
            field_list1: [&[], &[]],
            col: Some(&col_frame),
            poc: 0,
            field_poc: [0, 1],
            curr_parity: Parity::Frame,
            use_weight: false,
            weights: &weights,
            weight_mode: WeightMode::Default,
            implicit: Vec::new(),
            implicit_field: [Vec::new(), Vec::new()],
        };
        pic.mb[0].field_mb = true; // top field MB (mb_y = 0)
        pic.mb[2].field_mb = true; // bottom field MB (mb_y = 1)
        let t_top = colocated(&ctx_frame, &pic, 0).unwrap();
        assert_eq!(
            (t_top.poc, t_top.long_term, t_top.col_mb_bot),
            (10, false, false)
        );
        let t_bot = colocated(&ctx_frame, &pic, 2).unwrap();
        assert_eq!(
            (t_bot.poc, t_bot.long_term, t_bot.col_mb_bot),
            (20, true, true)
        );

        // (b) Table 8-8 mbAddrCol6: equal POC distance picks bottom field (>=).
        let col_dec = crate::Decoded::new(
            &sps,
            crate::metadata_of(&sps, Default::default()),
            false,
            false,
            [Vec::new(), Vec::new()],
        );
        col_dec.publish_whole(crate::Whole {
            planes: crate::WholePlanes::U8([
                vec![0; col_dec.stride * 16 * col_dec.height_mbs],
                vec![0; col_dec.chroma_stride * col_dec.chroma_mb_height * col_dec.height_mbs],
                vec![0; col_dec.chroma_stride * col_dec.chroma_mb_height * col_dec.height_mbs],
            ]),
            motion: vec![Motion::default(); 8 * 16],
            mb_slice: vec![0; 8],
            mb_field: vec![true; 8],
        });
        let mut col_tie = Colocated {
            source: ColSource::Banded(&col_dec),
            field_source: None,
            lists: [&lists, &lists],
            field_lists: None,
            field_pic: false,
            mbaff: true,
            long_term: false,
            field_long: [false, false],
            poc: 0,
            field_poc: [8, 12],
        };
        let ctx_tie = InterCtx {
            sps: &sps,
            pps: &pps,
            slice: &slice,
            list0: &[],
            list1: &[],
            field_list0: [&[], &[]],
            field_list1: [&[], &[]],
            col: Some(&col_tie),
            poc: 10, // |10 - 8| == |10 - 12| == 2
            field_poc: [10, 10],
            curr_parity: Parity::Frame,
            use_weight: false,
            weights: &weights,
            weight_mode: WeightMode::Default,
            implicit: Vec::new(),
            implicit_field: [Vec::new(), Vec::new()],
        };
        pic.mb[0].field_mb = false;
        let t_tie = colocated(&ctx_tie, &pic, 0).unwrap();
        assert_eq!(t_tie.poc, 0);
        assert!(t_tie.col_mbaff_field);
        assert!(t_tie.col_mb_bot);

        // (c) PAFF field MB against MBAFF col uses cur_bottom (mbAddrCol5).
        col_tie.field_poc = [100, 200];
        let mut paff_pic = Picture::new(&sps);
        paff_pic.mbaff = false;
        paff_pic.field_pic = true;
        let ctx_paff = InterCtx {
            sps: &sps,
            pps: &pps,
            slice: &slice,
            list0: &[],
            list1: &[],
            field_list0: [&[], &[]],
            field_list1: [&[], &[]],
            col: Some(&col_tie),
            poc: 10,
            field_poc: [10, 10],
            curr_parity: Parity::Bottom,
            use_weight: false,
            weights: &weights,
            weight_mode: WeightMode::Default,
            implicit: Vec::new(),
            implicit_field: [Vec::new(), Vec::new()],
        };
        let t_paff = colocated(&ctx_paff, &paff_pic, 0).unwrap();
        assert!(t_paff.col_mb_bot);
    }

    #[test]
    fn direct_spatial_col_zero_requires_ref_zero() {
        let mut sps = crate::tests::test_sps();
        sps.width_mbs = 2;
        sps.height_map_units = 1;
        sps.frame_only = true;
        sps.mbaff = false;
        sps.direct_8x8 = true;
        let pps = crate::tests::test_pps();
        let mut pic = Picture::new(&sps);
        let mut slice = crate::tests::test_picture().slices.remove(0);
        slice.kind = 1;
        slice.direct_spatial = true;
        pic.mb[0].slice = 0;
        pic.mb[1].slice = 0;
        // Left neighbour provides refidx=0 and non-zero MV [4, 4] on list 0.
        for blk in &mut pic.motion[0..16] {
            blk.written = true;
            blk.pred = [true, false];
            blk.refidx = [0, 0];
            blk.mv = [[4, 4], [0, 0]];
        }
        let weights = PredWeights {
            luma_log2: 0,
            chroma_log2: 0,
            luma: [[(1, 0); 32]; 2],
            chroma: [[[(1, 0); 2]; 32]; 2],
        };
        let lists = [[u16::MAX; 32]];
        let mb_slice = vec![0u16; 2];

        for (col_ref, expect_zero) in [(0u8, true), (1u8, false)] {
            let mut col_motion = vec![Motion::default(); 2 * 16];
            for blk in &mut col_motion[16..32] {
                blk.written = true;
                blk.pred = [true, false];
                blk.refidx = [col_ref, 0];
                blk.mv = [[1, -1], [0, 0]]; // near zero
            }
            let col = Colocated {
                source: ColSource::Flat {
                    motion: &col_motion,
                    mb_slice: &mb_slice,
                },
                field_source: None,
                lists: [&lists, &lists],
                field_lists: None,
                field_pic: false,
                mbaff: false,
                long_term: false,
                field_long: [false; 2],
                poc: 2,
                field_poc: [2, 2],
            };
            let ctx = InterCtx {
                sps: &sps,
                pps: &pps,
                slice: &slice,
                list0: &[],
                list1: &[],
                field_list0: [&[], &[]],
                field_list1: [&[], &[]],
                col: Some(&col),
                poc: 0,
                field_poc: [0, 0],
                curr_parity: Parity::Frame,
                use_weight: false,
                weights: &weights,
                weight_mode: WeightMode::Default,
                implicit: Vec::new(),
                implicit_field: [Vec::new(), Vec::new()],
            };
            let res = direct_spatial(&ctx, &pic, 1, false).unwrap();
            let got = res.blocks[0][0].mv[0];
            if expect_zero {
                assert_eq!(got, [0, 0], "col_ref=0 near-zero must zero MV");
            } else {
                assert_eq!(got, [4, 4], "col_ref=1 must not zero MV");
            }
        }
    }
}
