//! Picture buffers and the macroblock layer driver for I slices
//! (spec clauses 7.3.5, 8.3, 8.5).

use crate::cavlc;
use crate::cavlc::Levels64;
use crate::entropy::{BlockNb, Entropy, Front, IntraModes, ResKind, Step};
use crate::inter;
use crate::intra::{self, LUMA_BLOCK_POS, luma_block_idx};
use crate::transform::{self, LevelScale, LevelScale8, Res};
use rpv_core::Error;
use rpv_core::Result;
use rpv_h264::Picture as ParserPicture;
use rpv_h264::syntax::{Pps, Slice, Sps};
use std::sync::{Arc, OnceLock};

fn invalid(s: &str) -> Error {
    Error::Invalid(format!("H.264 decode: {s}"))
}

/// Per-slice parameters kept for the deblocking filter.
pub struct SliceParams {
    pub disable: u8,
    pub alpha: i8,
    pub beta: i8,
    /// Whether the slice is a B slice (both lists in the deblocking
    /// motion comparison).
    pub b_slice: bool,
}

/// Per-macroblock state used by prediction, the CAVLC coefficient
/// context, the CABAC context derivations and deblocking.
#[derive(Clone, Copy)]
pub struct MbState {
    pub qp: u8,
    pub slice: u32,
    pub intra: bool,
    pub intra4x4: bool,
    pub pred4x4: [u8; 16],
    /// TotalCoeff per block: 16 luma blocks, then 16 slots per chroma
    /// component (the 4 or 8 AC blocks of 4:2:0/4:2:2, the 16 luma-like
    /// blocks of 4:4:4). I_PCM macroblocks store 16 in every slot, like
    /// the reference decoder.
    pub nnz: [u8; 48],
    /// mb_skip_flag: skipped macroblocks for the CABAC context of the
    /// next macroblock's flag.
    pub skip: bool,
    /// CodedBlockPatternLuma (bits 0..3) and Chroma (bits 4..5), for
    /// the CABAC context of coded_block_pattern.
    pub cbp: u8,
    /// Whether the luma DC (bit 0), Cb DC (bit 1) and Cr DC (bit 2)
    /// blocks were coded, for the CABAC context of coded_block_flag.
    pub cbf_dc: u8,
    /// intra_chroma_pred_mode, 0 for inter, skip and I_PCM macroblocks
    /// (the CABAC context of intra_chroma_pred_mode).
    pub chroma_mode: u8,
    /// Whether the macroblock predicts B_Direct_16x16 (including
    /// B_Skip), for the CABAC context of mb_type in B slices.
    pub direct16: bool,
    /// transform_size_8x8_flag of the macroblock.
    pub transform8: bool,
    /// mb_type is I_PCM (the coded_block_flag context of 4:4:4 8x8 blocks).
    pub pcm: bool,
    /// The luma coded pattern the deblocking shortcut reads: for 8x8
    /// transforms with CAVLC the per-8x8 "any coefficient" bits the
    /// oracle recomputes, with CABAC the parsed bits.
    pub cbp8: u8,
}

impl MbState {
    const INITIAL: Self = Self {
        qp: 0,
        slice: u32::MAX,
        intra: false,
        intra4x4: false,
        pred4x4: [2; 16],
        nnz: [0; 48],
        skip: false,
        cbp: 0,
        cbf_dc: 0,
        chroma_mode: 0,
        direct16: false,
        transform8: false,
        pcm: false,
        cbp8: 0,
    };
}

/// Motion data of one 4x4 luma block (clauses 8.4.1 and 8.7.2.1): the
/// reference index and vector per list, the identity of the referenced
/// picture for the deblocking comparison, and whether the block is
/// decoded, belongs to an intra macroblock or predicts from a list.
#[derive(Clone, Copy, PartialEq)]
pub struct Motion {
    pub written: bool,
    pub intra: bool,
    pub pred: [bool; 2],
    pub refidx: [u8; 2],
    /// DPB slot of the referenced picture, `u16::MAX` when unused.
    pub refid: [u16; 2],
    pub mv: [[i16; 2]; 2],
    /// The block reads as unavailable for `list` while the macroblock is
    /// being parsed: the oracle's reference cache marks the top-left block
    /// of the right-hand 8x8 sub-macroblocks (luma blocks (8,0) and (8,8))
    /// `PART_NOT_AVAILABLE` until the sub-macroblock's own turn, so the C
    /// neighbour of the bottom-right partition of a left-hand sub falls
    /// back to D instead of seeing a zero vector.
    pub u_not_avail: [bool; 2],
    /// Whether the block's motion was derived by B_Direct (spatial or
    /// temporal, including B_Skip): direct blocks never contribute to
    /// the CABAC context of ref_idx (clause 9.3.3.1.2).
    pub direct: bool,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            written: false,
            intra: false,
            pred: [false; 2],
            refidx: [0; 2],
            refid: [u16::MAX; 2],
            mv: [[0; 2]; 2],
            u_not_avail: [false; 2],
            direct: false,
        }
    }
}

/// A constructed picture prior to the deblocking filter.
pub struct Picture {
    pub width_mbs: usize,
    pub height_mbs: usize,
    pub chroma_mb_height: usize,
    /// MbWidthC: 8, or 16 for 4:4:4.
    pub chroma_mb_width: usize,
    /// ChromaArrayType is 3: Cb and Cr are coded like luma (clause 7.3.5.3).
    pub chroma444: bool,
    pub stride: usize,
    pub chroma_stride: usize,
    /// Bit depth of luma samples (8..=14).
    pub depth: u32,
    /// Bit depth of chroma samples (8..=14).
    pub depth_chroma: u32,
    pub luma: Vec<u16>,
    pub cb: Vec<u16>,
    pub cr: Vec<u16>,
    pub mb: Vec<MbState>,
    pub slices: Vec<SliceParams>,
    /// Motion data per 4x4 luma block, 16 entries per macroblock.
    pub motion: Vec<Motion>,
    /// Motion vector difference magnitudes per 4x4 luma block, per list
    /// and component, clipped to 70: the CABAC context of mvd_lX.
    pub mvd: Vec<[[u8; 2]; 2]>,
    /// constrained_intra_pred_flag of the active PPS.
    pub constrained: bool,
    /// qpprime_y_zero_transform_bypass_flag: macroblocks with QP'Y equal
    /// to 0 bypass scaling and transform (clause 8.5.12,
    /// TransformBypassModeFlag).
    pub bypass: bool,
    /// The stream names an x264 build older than 151 in its SEI: the
    /// encoder predicted lossless Intra_8x8 vertical/horizontal blocks
    /// from unfiltered references and derived the 4:4:4 CABAC 8x8
    /// coded_block_flag context from non-8x8 neighbours as unavailable.
    /// FFmpeg decodes such streams as the encoder wrote them.
    pub x264_old: bool,
}

impl Picture {
    /// `BitDepthY` of the samples: `qp_bd_offset` of clause 5.2.
    pub fn qp_bd_offset(&self) -> i32 {
        6 * (self.depth as i32 - 8)
    }

    /// The largest representable sample value, `2^depth - 1`.
    pub fn sample_max(&self) -> i32 {
        (1i32 << self.depth) - 1
    }

    /// Sample plane `p` (0 luma, 1 Cb, 2 Cr). With 4:4:4 the chroma
    /// planes share the luma geometry and stride.
    pub fn plane(&self, p: usize) -> &[u16] {
        match p {
            0 => &self.luma,
            1 => &self.cb,
            _ => &self.cr,
        }
    }

    pub fn plane_mut(&mut self, p: usize) -> &mut [u16] {
        match p {
            0 => &mut self.luma,
            1 => &mut self.cb,
            _ => &mut self.cr,
        }
    }
}

/// Macroblock availability per clause 6.4.8 for prediction contexts.
#[derive(Clone, Copy)]
pub struct MbAvailability {
    pub left: bool,
    pub top: bool,
    pub topleft: bool,
    pub top_right: bool,
}

/// The luma, Cb and Cr sample planes of one picture.
pub type Planes = [Vec<u16>; 3];

/// Sample planes of finished pictures, kept for the next picture so that
/// it neither allocates nor zeroes them: reconstruction writes every
/// sample of every macroblock before anything reads it (a picture with a
/// macroblock outside every slice fails), so old samples never leak.
#[derive(Default)]
pub struct PlanePool {
    free: std::sync::Mutex<Vec<Planes>>,
    free_u8: std::sync::Mutex<Vec<[Vec<u8>; 3]>>,
    free_motion: std::sync::Mutex<Vec<Vec<Motion>>>,
    free_mb: std::sync::Mutex<Vec<Vec<MbState>>>,
    free_mvd: std::sync::Mutex<Vec<Vec<[[u8; 2]; 2]>>>,
    free_batches: std::sync::Mutex<Vec<Batch>>,
    parse_pool: OnceLock<Option<rpv_core::pool::WorkerPool>>,
}

impl PlanePool {
    /// At most this many idle buffer sets are kept per pool.
    const KEEP: usize = 8;
    const KEEP_BATCHES: usize = 16;

    /// An idle plane set, if any.
    pub fn take(&self) -> Option<Planes> {
        self.free.lock().unwrap_or_else(|e| e.into_inner()).pop()
    }

    /// Returns a plane set for reuse; dropped when the pool is full.
    pub fn put(&self, planes: Planes) {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if free.len() < Self::KEEP {
            free.push(planes);
        }
    }

    pub(crate) fn take_u8(&self) -> Option<[Vec<u8>; 3]> {
        self.free_u8.lock().unwrap_or_else(|e| e.into_inner()).pop()
    }

    pub(crate) fn put_u8(&self, planes: [Vec<u8>; 3]) {
        let mut free = self.free_u8.lock().unwrap_or_else(|e| e.into_inner());
        if free.len() < Self::KEEP {
            free.push(planes);
        }
    }

    pub(crate) fn take_motion(&self) -> Option<Vec<Motion>> {
        self.free_motion
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
    }

    pub(crate) fn put_motion(&self, motion: Vec<Motion>) {
        if motion.capacity() == 0 {
            return;
        }
        let mut free = self.free_motion.lock().unwrap_or_else(|e| e.into_inner());
        if free.len() < Self::KEEP {
            free.push(motion);
        }
    }

    pub(crate) fn take_mb(&self) -> Option<Vec<MbState>> {
        self.free_mb.lock().unwrap_or_else(|e| e.into_inner()).pop()
    }

    pub(crate) fn put_mb(&self, mb: Vec<MbState>) {
        if mb.capacity() == 0 {
            return;
        }
        let mut free = self.free_mb.lock().unwrap_or_else(|e| e.into_inner());
        if free.len() < Self::KEEP {
            free.push(mb);
        }
    }

    pub(crate) fn take_mvd(&self) -> Option<Vec<[[u8; 2]; 2]>> {
        self.free_mvd
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
    }

    pub(crate) fn put_mvd(&self, mvd: Vec<[[u8; 2]; 2]>) {
        if mvd.capacity() == 0 {
            return;
        }
        let mut free = self.free_mvd.lock().unwrap_or_else(|e| e.into_inner());
        if free.len() < Self::KEEP {
            free.push(mvd);
        }
    }

    pub(crate) fn take_batch(&self) -> Batch {
        self.free_batches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .unwrap_or_default()
    }

    pub(crate) fn put_batch(&self, mut batch: Batch) {
        if batch.mbs.capacity() == 0 {
            return;
        }
        batch.len = 0;
        let mut free = self.free_batches.lock().unwrap_or_else(|e| e.into_inner());
        if free.len() < Self::KEEP_BATCHES {
            free.push(batch);
        }
    }

    #[cfg(test)]
    pub(crate) fn corrupt_recycled_for_test(&self, u16_fill: u16, u8_fill: u8) -> (usize, usize) {
        let dirty_mb = MbState {
            qp: 99,
            slice: u32::from(u16_fill),
            intra: true,
            intra4x4: true,
            pred4x4: [9; 16],
            nnz: [31; 48],
            skip: true,
            cbp: 0x3F,
            cbf_dc: 7,
            chroma_mode: 3,
            direct16: true,
            transform8: true,
            pcm: true,
            cbp8: 0x0F,
        };
        let dirty_motion = Motion {
            written: true,
            intra: true,
            pred: [true, true],
            refidx: [12, 13],
            refid: [u16_fill, u16_fill],
            mv: [[0x5A5A, -0x5A5A]; 2],
            u_not_avail: [true; 2],
            direct: true,
        };
        let u16_sets = {
            let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
            for set in free.iter_mut() {
                for p in set.iter_mut() {
                    p.fill(u16_fill);
                }
            }
            free.len()
        };
        let u8_sets = {
            let mut free = self.free_u8.lock().unwrap_or_else(|e| e.into_inner());
            for set in free.iter_mut() {
                for p in set.iter_mut() {
                    p.fill(u8_fill);
                }
            }
            free.len()
        };
        for m in self
            .free_motion
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
        {
            m.fill(dirty_motion);
        }
        for mb in self
            .free_mb
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
        {
            mb.fill(dirty_mb);
        }
        for mvd in self
            .free_mvd
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
        {
            mvd.fill([[77, 88], [99, 66]]);
        }
        for b in self
            .free_batches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
        {
            b.len = b.mbs.len();
            for slot in &mut b.mbs {
                slot.addr = usize::MAX;
                slot.state = dirty_mb;
                if let Some(p) = &mut slot.pcm {
                    p.fill(u16_fill);
                }
                slot.residual.chroma_dc[0].total = 99;
            }
        }
        (u16_sets, u8_sets)
    }

    fn parse_pool(&self) -> Option<&rpv_core::pool::WorkerPool> {
        self.parse_pool
            .get_or_init(|| rpv_core::pool::WorkerPool::new("h264sw-parse", 2).ok())
            .as_ref()
    }
}

impl Picture {
    #[cfg(test)]
    pub fn new(sps: &Sps) -> Self {
        Self::with_planes(sps, None)
    }

    /// A picture whose sample planes reuse `recycled` when their sizes
    /// match; their old samples are not cleared (see [`PlanePool`]).
    #[cfg(test)]
    pub fn with_planes(sps: &Sps, recycled: Option<Planes>) -> Self {
        Self::shaped(sps, Some(recycled))
    }

    pub(crate) fn shaped_with_pool(
        sps: &Sps,
        samples: Option<Option<Planes>>,
        pool: Option<&PlanePool>,
    ) -> Self {
        Self::shaped_inner(sps, samples, pool)
    }

    pub(crate) fn syntax_only_with_pool(sps: &Sps, pool: Option<&PlanePool>) -> Self {
        Self::shaped_inner(sps, None, pool)
    }

    /// With `samples`, a full picture as `with_planes` builds it; without,
    /// empty sample, motion and mvd arrays.
    #[cfg(test)]
    fn shaped(sps: &Sps, samples: Option<Option<Planes>>) -> Self {
        Self::shaped_inner(sps, samples, None)
    }

    fn shaped_inner(sps: &Sps, samples: Option<Option<Planes>>, pool: Option<&PlanePool>) -> Self {
        let (width_mbs, height_mbs) = (sps.width_mbs as usize, sps.height_map_units as usize);
        let stride = width_mbs * 16;
        let chroma444 = sps.chroma == 3;
        let chroma_mb_width = if chroma444 { 16 } else { 8 };
        let chroma_stride = width_mbs * chroma_mb_width;
        let chroma_mb_height = if sps.chroma == 1 { 8 } else { 16 };
        let mb_count = width_mbs * height_mbs;
        let mb = match pool.and_then(PlanePool::take_mb) {
            Some(mut recycled) => {
                if recycled.len() == mb_count {
                    recycled.fill(MbState::INITIAL);
                } else {
                    recycled.clear();
                    recycled.resize(mb_count, MbState::INITIAL);
                }
                recycled
            }
            None => vec![MbState::INITIAL; mb_count],
        };
        let sizes = [
            stride * height_mbs * 16,
            chroma_stride * height_mbs * chroma_mb_height,
            chroma_stride * height_mbs * chroma_mb_height,
        ];
        let full = samples.is_some();
        let [luma, cb, cr] = match samples {
            None => Default::default(),
            Some(Some(planes)) if planes.iter().zip(sizes).all(|(p, n)| p.len() == n) => planes,
            Some(_) => sizes.map(|n| vec![0u16; n]),
        };
        let blocks = if full { mb_count * 16 } else { 0 };
        let motion = if full {
            match pool.and_then(PlanePool::take_motion) {
                Some(mut recycled) => {
                    if recycled.len() == blocks {
                        recycled.fill(Motion::default());
                    } else {
                        recycled.clear();
                        recycled.resize(blocks, Motion::default());
                    }
                    recycled
                }
                None => vec![Motion::default(); blocks],
            }
        } else {
            Vec::new()
        };
        let mvd = if full {
            match pool.and_then(PlanePool::take_mvd) {
                Some(mut recycled) => {
                    if recycled.len() == blocks {
                        recycled.fill([[0; 2]; 2]);
                    } else {
                        recycled.clear();
                        recycled.resize(blocks, [[0; 2]; 2]);
                    }
                    recycled
                }
                None => vec![[[0; 2]; 2]; blocks],
            }
        } else {
            Vec::new()
        };
        Self {
            width_mbs,
            height_mbs,
            chroma_mb_height,
            chroma_mb_width,
            chroma444,
            stride,
            chroma_stride,
            depth: sps.depth_luma as u32,
            depth_chroma: sps.depth_chroma as u32,
            luma,
            cb,
            cr,
            mb,
            slices: Vec::new(),
            motion,
            mvd,
            constrained: false,
            bypass: sps.qp_bypass,
            x264_old: false,
        }
    }

    /// TransformBypassModeFlag of a macroblock with QP'Y `qp`.
    pub fn transform_bypass(&self, qp: u8) -> bool {
        self.bypass && qp == 0
    }

    pub fn availability(&self, mb_x: usize, mb_y: usize) -> MbAvailability {
        let mb = mb_x + mb_y * self.width_mbs;
        let cur = self.mb[mb].slice;
        // Clause 8.3.1: neighbours are unavailable for intra prediction
        // when they are inter macroblocks of another slice or, with
        // constrained_intra_pred_flag, inter macroblocks at all.
        let same = |addr: Option<usize>| {
            addr.is_some_and(|a| {
                a < self.mb.len()
                    && self.mb[a].slice == cur
                    && (self.mb[a].intra || !self.constrained())
            })
        };
        MbAvailability {
            left: mb_x > 0 && same(Some(mb - 1)),
            top: mb_y > 0 && same(Some(mb - self.width_mbs)),
            topleft: mb_x > 0 && mb_y > 0 && same(Some(mb - self.width_mbs - 1)),
            top_right: mb_x + 1 < self.width_mbs && mb_y > 0 && same(Some(mb - self.width_mbs + 1)),
        }
    }

    /// Parsed constrained_intra_pred_flag of the active PPS: pictures of
    /// I slices never carry inter macroblocks, so the flag is irrelevant
    /// there and 0 is the safe default.
    fn constrained(&self) -> bool {
        self.constrained
    }

    /// Whether macroblock `addr` is decoded in the same slice as `cur`
    /// (clause 6.4.8 availability for the CAVLC coefficient context).
    fn coeff_available(&self, addr: usize, cur: usize) -> bool {
        addr < self.mb.len() && self.mb[addr].slice == self.mb[cur].slice
    }

    fn transform8_context(&self, mb: usize, slice_idx: u32) -> usize {
        let coded = |n: usize| self.mb[n].slice == slice_idx && self.mb[n].transform8;
        usize::from(!mb.is_multiple_of(self.width_mbs) && coded(mb - 1))
            + usize::from(mb >= self.width_mbs && coded(mb - self.width_mbs))
    }

    /// TotalCoeff of the luma blocks to the left and above block `blk` of the
    /// macroblock at `mb` (clause 9.2.1 step 4 with clause 6.4.11.4).
    /// In-macroblock neighbours come from `own`, the blocks decoded so far of
    /// the macroblock being parsed; cross-macroblock neighbours from the
    /// stored picture state. `plane` selects the Cb/Cr blocks of 4:4:4,
    /// which follow the luma neighbourhood (clauses 6.4.11.6 and 9.2.1).
    fn luma_nnz(
        &self,
        mb: usize,
        blk: usize,
        own: &[u8; 48],
        plane: usize,
    ) -> (Option<u8>, Option<u8>) {
        let mb_x = mb % self.width_mbs;
        let (x, y) = LUMA_BLOCK_POS[blk];
        let base = 16 * plane;
        let left = if x > 0 {
            Some(own[base + luma_block_idx(x - 4, y)])
        } else if mb_x > 0 && self.coeff_available(mb - 1, mb) {
            Some(self.mb[mb - 1].nnz[base + luma_block_idx(12, y)])
        } else {
            None
        };
        let above = if y > 0 {
            Some(own[base + luma_block_idx(x, y - 4)])
        } else if mb >= self.width_mbs && self.coeff_available(mb - self.width_mbs, mb) {
            Some(self.mb[mb - self.width_mbs].nnz[base + luma_block_idx(x, 12)])
        } else {
            None
        };
        (left, above)
    }

    /// The coded_block_flag context of a 4:4:4 CABAC 8x8 block (clause
    /// 9.3.3.1.1.9, ctxBlockCat 5, 9 and 13): inside the macroblock the
    /// 8x8 blocks decoded before; across macroblocks only an 8x8-transform
    /// neighbour supplies its block's flag, an I_PCM neighbour counts as
    /// coded and any other available neighbour as not coded.
    fn block8_cbf_nb(
        &self,
        mb: usize,
        i8: usize,
        own: &[u8; 48],
        plane: usize,
    ) -> (Option<u8>, Option<u8>) {
        let base = 16 * plane;
        let cur_intra = self.mb[mb].intra;
        let across = |n: usize, blk: usize| -> u8 {
            let state = &self.mb[n];
            if self.x264_old && !state.transform8 {
                // Old x264 wrote these flags as if the neighbour were
                // unavailable: coded for an intra macroblock, I_PCM or not.
                u8::from(cur_intra)
            } else if state.pcm {
                1
            } else if state.transform8 {
                state.nnz[base + blk]
            } else {
                0
            }
        };
        let left = if i8 & 1 == 1 {
            Some(own[base + 4 * (i8 - 1)])
        } else if !mb.is_multiple_of(self.width_mbs) && self.coeff_available(mb - 1, mb) {
            Some(across(mb - 1, 4 * (i8 + 1)))
        } else {
            None
        };
        let above = if i8 >= 2 {
            Some(own[base + 4 * (i8 - 2)])
        } else if mb >= self.width_mbs && self.coeff_available(mb - self.width_mbs, mb) {
            Some(across(mb - self.width_mbs, 4 * (i8 + 2)))
        } else {
            None
        };
        (left, above)
    }

    /// TotalCoeff of the chroma AC blocks to the left and above block `blk`
    /// of component `comp` (clause 6.4.11.5), with the same `own` rule as
    /// `luma_nnz`.
    fn chroma_nnz(
        &self,
        mb: usize,
        comp: usize,
        blk: usize,
        own: &[u8; 48],
    ) -> (Option<u8>, Option<u8>) {
        let mb_x = mb % self.width_mbs;
        let (x, y) = ((blk % 2) * 4, (blk / 2) * 4);
        let base = 16 + comp * 16;
        let left = if x > 0 {
            Some(own[base + blk - 1])
        } else if mb_x > 0 && self.coeff_available(mb - 1, mb) {
            Some(self.mb[mb - 1].nnz[base + 2 * (y / 4) + 1])
        } else {
            None
        };
        let above = if y > 0 {
            Some(own[base + blk - 2])
        } else if mb >= self.width_mbs && self.coeff_available(mb - self.width_mbs, mb) {
            Some(self.mb[mb - self.width_mbs].nnz[base + self.chroma_mb_height / 2 - 2 + x / 4])
        } else {
            None
        };
        (left, above)
    }

    /// Whether the luma DC block (the Cb/Cr DC block of 4:4:4 for
    /// `plane` 1/2) of an Intra_16x16 macroblock to the left and above
    /// was coded (its coded_block_flag was 1), `None` when the macroblock
    /// is unavailable (clause 9.3.3.1.2).
    fn luma_dc_nb(&self, mb: usize, plane: usize) -> (Option<u8>, Option<u8>) {
        let left = (!mb.is_multiple_of(self.width_mbs) && self.coeff_available(mb - 1, mb))
            .then(|| (self.mb[mb - 1].cbf_dc >> plane) & 1);
        let top = (mb >= self.width_mbs && self.coeff_available(mb - self.width_mbs, mb))
            .then(|| (self.mb[mb - self.width_mbs].cbf_dc >> plane) & 1);
        (left, top)
    }

    /// Whether the chroma DC block of component `comp` of the
    /// macroblocks to the left and above was coded, `None` when
    /// unavailable.
    fn chroma_dc_nb(&self, mb: usize, comp: usize) -> (Option<u8>, Option<u8>) {
        let bit = 1 + comp as u8;
        let left = (!mb.is_multiple_of(self.width_mbs) && self.coeff_available(mb - 1, mb))
            .then(|| (self.mb[mb - 1].cbf_dc >> bit) & 1);
        let top = (mb >= self.width_mbs && self.coeff_available(mb - self.width_mbs, mb))
            .then(|| (self.mb[mb - self.width_mbs].cbf_dc >> bit) & 1);
        (left, top)
    }

    fn write_16x16(&mut self, plane: usize, x0: usize, y0: usize, block: &[[u16; 16]; 16]) {
        let stride = self.stride;
        let samples = self.plane_mut(plane);
        for (dy, row) in block.iter().enumerate() {
            let at = (y0 + dy) * stride + x0;
            samples[at..at + 16].copy_from_slice(&row[..]);
        }
    }
}

/// Stores the reference index of one parsed partition over its 4x4
/// blocks before the motion vectors are read: the CABAC context of the
/// next partition's `ref_idx_lX` reads the blocks to the left and above
/// (clause 9.3.3.1.2), which can sit inside this macroblock.
#[allow(clippy::too_many_arguments)]
pub fn store_refidx(
    pic: &mut Picture,
    mb: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    list: usize,
    refidx: u8,
) {
    for by in 0..(h / 4) {
        for bx in 0..(w / 4) {
            let block = mb * 16 + luma_block_idx((x + bx * 4) as usize, (y + by * 4) as usize);
            let m = &mut pic.motion[block];
            m.written = true;
            m.pred[list] = true;
            m.refidx[list] = refidx;
        }
    }
}

/// Stores the motion vector difference magnitudes of one parsed
/// partition over its 4x4 blocks, clipped to 70: the CABAC context of
/// the next `mvd_lX` sums the blocks to the left and above (clause
/// 9.3.3.1.2).
#[allow(clippy::too_many_arguments)]
pub fn store_mvd(
    pic: &mut Picture,
    mb: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    list: usize,
    mvd: &[i32; 2],
) {
    for by in 0..(h / 4) {
        for bx in 0..(w / 4) {
            let block = mb * 16 + luma_block_idx((x + bx * 4) as usize, (y + by * 4) as usize);
            pic.mvd[block][list] = [
                mvd[0].unsigned_abs().min(70) as u8,
                mvd[1].unsigned_abs().min(70) as u8,
            ];
        }
    }
}

/// Dequantisation tables per component (clause 8.5.9): the scaling list
/// selection follows the macroblock's intra/inter kind and the luma
/// transform size; the parser already resolved the SPS/PPS fallbacks.
pub struct Scaling {
    /// 4x4 luma lists 0 (intra) and 3 (inter).
    pub luma: [LevelScale; 2],
    /// 4x4 Cb lists 1 (intra) and 4 (inter).
    pub cb: [LevelScale; 2],
    /// 4x4 Cr lists 2 (intra) and 5 (inter).
    pub cr: [LevelScale; 2],
    /// 8x8 luma lists 0 (intra) and 1 (inter) of the PPS.
    pub luma8: [LevelScale8; 2],
    /// 8x8 Cb lists 2/3 and Cr lists 4/5, which exist only with 4:4:4
    /// chroma (clause 8.5.9, ScalingList8x8[2 * iYCbCr + mbIsInterFlag]).
    pub chroma8: Option<Box<[[LevelScale8; 2]; 2]>>,
}

impl Scaling {
    pub fn new(pps: &Pps, chroma444: bool) -> Self {
        let lists = &pps.scaling.ScalingList8x8;
        Self {
            chroma8: chroma444.then(|| {
                Box::new([
                    [LevelScale8::new(&lists[2]), LevelScale8::new(&lists[3])],
                    [LevelScale8::new(&lists[4]), LevelScale8::new(&lists[5])],
                ])
            }),
            luma: [
                LevelScale::new(&pps.scaling.ScalingList4x4[0]),
                LevelScale::new(&pps.scaling.ScalingList4x4[3]),
            ],
            cb: [
                LevelScale::new(&pps.scaling.ScalingList4x4[1]),
                LevelScale::new(&pps.scaling.ScalingList4x4[4]),
            ],
            cr: [
                LevelScale::new(&pps.scaling.ScalingList4x4[2]),
                LevelScale::new(&pps.scaling.ScalingList4x4[5]),
            ],
            luma8: [
                LevelScale8::new(&pps.scaling.ScalingList8x8[0]),
                LevelScale8::new(&pps.scaling.ScalingList8x8[1]),
            ],
        }
    }

    /// The 4x4 list of plane `plane` (0 Y, 1 Cb, 2 Cr), intra or inter.
    fn list4(&self, plane: usize, inter: bool) -> &LevelScale {
        let lists = match plane {
            0 => &self.luma,
            1 => &self.cb,
            _ => &self.cr,
        };
        &lists[usize::from(inter)]
    }

    /// The 8x8 list of plane `plane`; Cb/Cr lists exist only for 4:4:4.
    fn list8(&self, plane: usize, inter: bool) -> Result<&LevelScale8> {
        if plane == 0 {
            return Ok(&self.luma8[usize::from(inter)]);
        }
        self.chroma8
            .as_ref()
            .map(|lists| &lists[plane - 1][usize::from(inter)])
            .ok_or_else(|| invalid("chroma 8x8 transform outside 4:4:4"))
    }
}

/// QP'Y for plane 0, QP'C of the component for the Cb/Cr planes of
/// 4:4:4, which dequantise like luma blocks (clauses 8.5.8 and 8.5.12).
fn plane_qp(pic: &Picture, pps: &Pps, qp: u8, plane: usize) -> u32 {
    if plane == 0 {
        return u32::from(qp);
    }
    let offset = if plane == 1 {
        pps.chroma_qp as i32
    } else {
        pps.second_chroma_qp as i32
    };
    transform::chroma_qp(
        i32::from(qp) - pic.qp_bd_offset() + offset,
        pic.qp_bd_offset(),
    ) as u32
}

/// The planes coded with the luma residual syntax: luma alone, or all
/// three components with 4:4:4 (clause 7.3.5.3).
fn luma_planes(pic: &Picture) -> usize {
    if pic.chroma444 { 3 } else { 1 }
}

#[cfg(test)]
thread_local! { static SLICE_BOUND_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn slice_bounds(slices: &[Slice], pic_size: usize) -> Result<Vec<usize>> {
    if slices.len() > crate::MAX_SLICES {
        return Err(rpv_core::Error::Unsupported(
            "H.264 CPU slice budget exceeded".into(),
        ));
    }
    let mut bounds = Vec::with_capacity(slices.len());
    for (index, slice) in slices.iter().enumerate() {
        #[cfg(test)]
        SLICE_BOUND_VISITS.with(|n| n.set(n.get() + 1));
        let start = slice.first_mb as usize;
        let end = slices
            .get(index + 1)
            .map_or(pic_size, |s| s.first_mb as usize);
        if (index == 0 && start != 0) || start >= end || end > pic_size {
            return Err(rpv_core::Error::Unsupported(
                "H.264 ASO/redundant slice order is not supported".into(),
            ));
        }
        bounds.push(end);
    }
    Ok(bounds)
}

/// Reports macroblock rows as they become fully constructed: slices
/// arrive in address order, so the decoded macroblocks form a growing
/// prefix of the picture until a slice leaves a gap.
pub struct RowProgress<'a> {
    prefix: usize,
    sink: &'a mut dyn FnMut(&mut Picture, usize) -> Result<()>,
}

impl<'a> RowProgress<'a> {
    /// `sink(pic, row)` runs once row `row` and every row above it are
    /// constructed, before any later macroblock is.
    pub fn new(sink: &'a mut dyn FnMut(&mut Picture, usize) -> Result<()>) -> Self {
        Self { prefix: 0, sink }
    }

    fn mb_done(&mut self, pic: &mut Picture, addr: usize) -> Result<()> {
        if addr == self.prefix {
            self.prefix += 1;
            if self.prefix.is_multiple_of(pic.width_mbs) {
                (self.sink)(pic, self.prefix / pic.width_mbs - 1)?;
            }
        }
        Ok(())
    }
}

/// The NAL unit of slice `index` of a picture's bitstream.
fn slice_nal<'b>(bitstream: &'b [u8], offsets: &[u32], index: usize) -> Result<&'b [u8]> {
    let start = *offsets
        .get(index)
        .ok_or_else(|| invalid("slice without bitstream offset"))? as usize
        + 3;
    let end = offsets
        .get(index + 1)
        .map(|next| *next as usize)
        .unwrap_or(bitstream.len());
    bitstream
        .get(start..end)
        .ok_or_else(|| invalid("slice NAL out of bitstream"))
}

fn slice_params(slice: &Slice) -> SliceParams {
    SliceParams {
        disable: slice.disable_deblock,
        alpha: slice.alpha_offset,
        beta: slice.beta_offset,
        b_slice: slice.kind % 5 == 1,
    }
}

/// Fails when a macroblock lies outside every slice.
fn check_covered(pic: &Picture, slices: &[Slice]) -> Result<()> {
    if let Some(first_missing) = pic.mb.iter().position(|m| m.slice == u32::MAX) {
        return Err(invalid(&format!(
            "picture has macroblocks outside every slice: first={first_missing}, slices={:?}",
            slices
                .iter()
                .map(|s| (s.first_mb, s.kind, s.qp_delta, s.header_bits))
                .collect::<Vec<_>>()
        )));
    }
    Ok(())
}

/// Decode ordered slices, returning the reconstructed picture before
/// deblocking of rows `progress` has not handled. `inter` supplies
/// reference lists per slice; intra-only slices use None. With `split`,
/// a picture of I slices only is parsed on a second thread a row ahead
/// of its reconstruction (see [`decode_split`]); the result, the errors
/// and the calls to `progress` are those of one thread.
#[allow(clippy::too_many_arguments)]
pub fn decode_picture(
    sps: &Arc<Sps>,
    pps: &Arc<Pps>,
    parsed: &Arc<ParserPicture>,
    inter: &[Option<&crate::inter::InterCtx<'_>>],
    progress: &mut RowProgress,
    x264_build: Option<u32>,
    pool: &Arc<PlanePool>,
    split: bool,
) -> Result<Picture> {
    let bounds = slice_bounds(
        &parsed.slices,
        sps.width_mbs as usize * sps.height_map_units as usize,
    )?;
    let mut pic = Picture::shaped_with_pool(sps, Some(pool.take()), Some(pool));
    pic.constrained = pps.constrained_intra;
    pic.x264_old = x264_build.is_some_and(|build| build < 151);
    if split && pic.height_mbs > 1 && parsed.slices.iter().all(|s| s.kind % 5 == 2) {
        return decode_split(pic, sps, pps, parsed, &bounds, progress, x264_build, pool);
    }
    let mut sink = Sink::Inline(Inline {
        progress,
        residual: Box::new(Residual::zero()),
        pcm: None,
    });
    for (index, slice) in parsed.slices.iter().enumerate() {
        let nal = slice_nal(&parsed.bitstream, &parsed.offsets, index)?;
        pic.slices.push(slice_params(slice));
        // The oracle's `next_slice_idx`: a slice decodes up to the first
        // macroblock of the next slice starting at or after this one, or
        // to the picture end when it is the last one.
        let bound = bounds[index];
        decode_slice(
            &mut pic,
            pps,
            slice,
            nal,
            index as u32,
            bound,
            inter.get(index).copied().flatten(),
            &mut sink,
        )?;
    }
    check_covered(&pic, &parsed.slices)?;
    Ok(pic)
}

/// Where the macroblocks of an I slice go once parsed.
enum Sink<'p, 'a> {
    /// Reconstructed right away on this thread.
    Inline(Inline<'p, 'a>),
    /// Handed to the reconstruction thread of `decode_split`.
    Ahead(&'p mut Ahead),
}

struct Inline<'p, 'a> {
    progress: &'p mut RowProgress<'a>,
    /// Residual levels, reused by every macroblock of the picture.
    residual: Box<Residual>,
    /// Allocated lazily on the first I_PCM macroblock of the picture.
    pcm: Option<Box<[u16; PCM_SAMPLES]>>,
}

impl Sink<'_, '_> {
    /// The residual buffer and lazy I_PCM slot the next macroblock parses into.
    fn buffers(&mut self) -> (&mut Residual, &mut Option<Box<[u16; PCM_SAMPLES]>>) {
        match self {
            Sink::Inline(inline) => (&mut inline.residual, &mut inline.pcm),
            Sink::Ahead(ahead) => {
                let slot = ahead.slot();
                (&mut slot.residual, &mut slot.pcm)
            }
        }
    }

    /// Takes the macroblock just parsed into `buffers` and `pic.mb[addr]`.
    fn parsed(
        &mut self,
        pic: &mut Picture,
        pps: &Pps,
        scaling: &Scaling,
        addr: usize,
        kind: IntraKind,
    ) -> Result<()> {
        match self {
            Sink::Inline(inline) => {
                let pcm = inline.pcm.as_deref().unwrap_or(&[0; PCM_SAMPLES]);
                recon_intra(pic, pps, scaling, addr, kind, &inline.residual, pcm)?;
                inline.progress.mb_done(pic, addr)
            }
            Sink::Ahead(ahead) => ahead.parsed(pic, addr, kind),
        }
    }
}

/// One macroblock parsed ahead of its reconstruction.
pub(crate) struct ParsedMb {
    addr: usize,
    state: MbState,
    kind: IntraKind,
    residual: Box<Residual>,
    /// Allocated the first time the slot holds an I_PCM macroblock.
    pcm: Option<Box<[u16; PCM_SAMPLES]>>,
}

/// Parsed macroblocks handed over together: `mbs[..len]` are valid, the
/// rest are spare slots kept with their buffers for reuse.
#[derive(Default)]
pub(crate) struct Batch {
    mbs: Vec<ParsedMb>,
    len: usize,
}

/// From the parsing thread to the reconstruction thread, in bitstream
/// order. The channel closing without `Fail` ends the picture.
enum Msg {
    Slice(SliceParams),
    Mbs(Batch),
    Fail(Error),
}

/// Pictures `decode_split` decoded in two threads, for the tests.
#[cfg(test)]
pub(crate) static SPLIT_PICTURES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Batches in flight between the two threads, besides the one being
/// filled and the one being reconstructed.
const SPLIT_DEPTH: usize = 2;

/// Macroblock rows per hand-off: fewer wake-ups between the two threads.
const SPLIT_ROWS: usize = 4;

/// The parsing thread's side of `decode_split`.
struct Ahead {
    batch_mbs: usize,
    batch: Batch,
    tx: std::sync::mpsc::SyncSender<Msg>,
    /// Batches the reconstruction thread is done with.
    spare: std::sync::mpsc::Receiver<Batch>,
    pool: Arc<PlanePool>,
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.pool.put_batch(std::mem::take(&mut self.batch));
        while let Ok(batch) = self.spare.try_recv() {
            self.pool.put_batch(batch);
        }
    }
}

impl Ahead {
    /// The slot of the next macroblock.
    fn slot(&mut self) -> &mut ParsedMb {
        let batch = &mut self.batch;
        if batch.len == batch.mbs.len() {
            batch.mbs.push(ParsedMb {
                addr: 0,
                state: MbState::INITIAL,
                kind: IntraKind::I4x4,
                residual: Box::new(Residual::zero()),
                pcm: None,
            });
        }
        &mut batch.mbs[batch.len]
    }

    fn parsed(&mut self, pic: &Picture, addr: usize, kind: IntraKind) -> Result<()> {
        let state = pic.mb[addr];
        let slot = self.slot();
        slot.addr = addr;
        slot.state = state;
        slot.kind = kind;
        self.batch.len += 1;
        if (addr + 1).is_multiple_of(self.batch_mbs) {
            self.flush()?;
        }
        Ok(())
    }

    /// Hands the macroblocks parsed so far over.
    fn flush(&mut self) -> Result<()> {
        if self.batch.len == 0 {
            return Ok(());
        }
        let mut next = self
            .spare
            .try_recv()
            .unwrap_or_else(|_| self.pool.take_batch());
        next.len = 0;
        let full = std::mem::replace(&mut self.batch, next);
        self.send(Msg::Mbs(full))
    }

    fn send(&self, msg: Msg) -> Result<()> {
        // The reconstruction thread only leaves early with an error of
        // its own, which is the one the picture reports.
        self.tx
            .send(msg)
            .map_err(|_| invalid("picture reconstruction stopped"))
    }
}

struct SyntaxPoolGuard {
    pic: Picture,
    pool: Arc<PlanePool>,
}

impl Drop for SyntaxPoolGuard {
    fn drop(&mut self) {
        self.pool.put_mb(std::mem::take(&mut self.pic.mb));
    }
}

/// Decodes a picture of I slices in two threads: a worker on the persistent
/// parse pool parses the slices a macroblock row ahead while this thread
/// reconstructs, in macroblock order, and calls `progress` as one thread would.
#[allow(clippy::too_many_arguments)]
fn decode_split(
    mut pic: Picture,
    sps: &Arc<Sps>,
    pps: &Arc<Pps>,
    parsed_pic: &Arc<ParserPicture>,
    bounds: &[usize],
    progress: &mut RowProgress,
    x264_build: Option<u32>,
    pool: &Arc<PlanePool>,
) -> Result<Picture> {
    let Some(parse_pool) = pool.parse_pool() else {
        pool.put([pic.luma, pic.cb, pic.cr]);
        pool.put_mb(pic.mb);
        pool.put_motion(pic.motion);
        pool.put_mvd(pic.mvd);
        return decode_picture(sps, pps, parsed_pic, &[], progress, x264_build, pool, false);
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(SPLIT_DEPTH);
    let (spare_tx, spare_rx) = std::sync::mpsc::channel();
    let (constrained, x264_old) = (pic.constrained, pic.x264_old);
    let scaling = Scaling::new(pps, pic.chroma444);
    let sps_w = Arc::clone(sps);
    let pps_w = Arc::clone(pps);
    let parsed_w = Arc::clone(parsed_pic);
    let pool_w = Arc::clone(pool);
    let bounds_w: Vec<usize> = bounds.to_vec();
    let handle = parse_pool.submit(move || {
        let mut syntax = SyntaxPoolGuard {
            pic: Picture::syntax_only_with_pool(&sps_w, Some(&pool_w)),
            pool: Arc::clone(&pool_w),
        };
        syntax.pic.constrained = constrained;
        syntax.pic.x264_old = x264_old;
        let mut ahead = Ahead {
            batch_mbs: syntax.pic.width_mbs * SPLIT_ROWS,
            batch: pool_w.take_batch(),
            tx,
            spare: spare_rx,
            pool: pool_w,
        };
        ahead.batch.len = 0;
        let parsed = (|| -> Result<()> {
            for (index, slice) in parsed_w.slices.iter().enumerate() {
                let nal = slice_nal(&parsed_w.bitstream, &parsed_w.offsets, index)?;
                ahead.send(Msg::Slice(slice_params(slice)))?;
                decode_slice(
                    &mut syntax.pic,
                    &pps_w,
                    slice,
                    nal,
                    index as u32,
                    bounds_w[index],
                    None,
                    &mut Sink::Ahead(&mut ahead),
                )?;
            }
            ahead.flush()
        })();
        if let Err(error) = parsed
            && ahead.flush().is_ok()
        {
            let _ = ahead.send(Msg::Fail(error));
        }
    });
    #[cfg(test)]
    SPLIT_PICTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let result = reconstruct_behind(&mut pic, pps, &scaling, rx, spare_tx, progress, pool);
    let join_res = handle.join();
    result?;
    if join_res.is_err() {
        return Err(invalid("split parse worker failed"));
    }
    check_covered(&pic, &parsed_pic.slices)?;
    Ok(pic)
}

/// The reconstruction side of `decode_split`; returns when the parsing
/// thread is done, with the first error of either side.
fn reconstruct_behind(
    pic: &mut Picture,
    pps: &Pps,
    scaling: &Scaling,
    rx: std::sync::mpsc::Receiver<Msg>,
    spare: std::sync::mpsc::Sender<Batch>,
    progress: &mut RowProgress,
    pool: &PlanePool,
) -> Result<()> {
    // A closed channel without `Fail`: everything was parsed.
    while let Ok(msg) = rx.recv() {
        match msg {
            Msg::Slice(params) => pic.slices.push(params),
            Msg::Mbs(batch) => {
                for mb in &batch.mbs[..batch.len] {
                    pic.mb[mb.addr] = mb.state;
                    let pcm = match (mb.kind, &mb.pcm) {
                        (IntraKind::Pcm, Some(pcm)) => &**pcm,
                        (IntraKind::Pcm, None) => return Err(invalid("I_PCM without samples")),
                        _ => &[0; PCM_SAMPLES],
                    };
                    recon_intra(pic, pps, scaling, mb.addr, mb.kind, &mb.residual, pcm)?;
                    progress.mb_done(pic, mb.addr)?;
                }
                if let Err(std::sync::mpsc::SendError(batch)) = spare.send(batch) {
                    pool.put_batch(batch);
                }
            }
            Msg::Fail(error) => return Err(error),
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_slice(
    pic: &mut Picture,
    pps: &Pps,
    slice: &Slice,
    nal: &[u8],
    slice_idx: u32,
    bound: usize,
    inter: Option<&crate::inter::InterCtx<'_>>,
    sink: &mut Sink,
) -> Result<()> {
    let scaling = Scaling::new(pps, pic.chroma444);
    let bd = pic.qp_bd_offset();
    let rbsp = rpv_core::bits::unescape(&nal[1..]);
    // Equations 7-32 and 7-40: the bitstream carries QPY in
    // [-QpBdOffsetY, 51]; inverse transforms use QP'Y=QPY+QpBdOffsetY.
    let slice_qp = 26 + pps.init_qp as i32 + slice.qp_delta;
    if !(-bd..=51).contains(&slice_qp) {
        return Err(invalid("SliceQPY out of range"));
    }
    let kind = slice.kind % 5;
    let mut front = if pps.entropy {
        Front::Cabac(crate::cabac::Cabac::new(
            &rbsp,
            slice.header_bits,
            kind,
            slice.init_idc,
            slice_qp,
            slice_idx,
        ))
    } else {
        Front::Cavlc(crate::entropy::CavlcFront::new(
            &rbsp,
            slice.header_bits,
            kind,
        )?)
    };
    let cabac = front.is_cabac();
    let pic_size = pic.width_mbs * pic.height_mbs;
    let mut mb_addr = slice.first_mb as usize;
    if mb_addr >= pic_size {
        return Err(invalid("first_mb_in_slice beyond the picture"));
    }
    let mut qp = (slice_qp + bd) as u8;
    if kind == 2 {
        // I slices: every macroblock is coded in the bitstream, one
        // per step, until the slice data runs out.
        loop {
            if let Step::End = front.next_mb(&*pic, mb_addr, bound)? {
                break;
            }
            if mb_addr >= bound {
                break;
            }
            let mb_type = front.mb_type(&*pic, mb_addr)?;
            let (residual, pcm) = sink.buffers();
            let kind = parse_intra(
                pic, &mut front, pps, mb_addr, slice_idx, cabac, &mut qp, mb_type, residual, pcm,
            )?;
            sink.parsed(pic, pps, &scaling, mb_addr, kind)?;
            mb_addr += 1;
            if !front.end_mb()? {
                break;
            }
        }
        return Ok(());
    }
    let Some(ctx) = inter else {
        return Err(invalid("inter slice without reference lists"));
    };
    let Sink::Inline(Inline {
        progress,
        residual,
        pcm,
    }) = sink
    else {
        // `decode_split` takes pictures of I slices only.
        return Err(invalid("inter slice parsed ahead"));
    };
    let mut mb = inter::InterMb::new();
    // slice_data() of clause 7.3.5, unified over the two codings: the
    // skip syntax at the macroblock position, then the macroblock
    // itself, then CABAC's end_of_slice_flag. CAVLC stops a skip run
    // that reaches the next slice and stops the slice at its bound;
    // CABAC refuses to decode past it.
    loop {
        match front.next_mb(&*pic, mb_addr, bound)? {
            Step::End => break,
            Step::Skip => {
                if mb_addr >= bound {
                    return Ok(());
                }
                // Mark the macroblock's slice before predicting it: the
                // neighbour availability of clauses 6.4.8 and 6.4.11
                // compares against the current macroblock, and the
                // oracle assigns the slice number at the start of the
                // macroblock.
                pic.mb[mb_addr].slice = slice_idx;
                pic.mb[mb_addr].skip = true;
                front.note_qp_absent();
                inter::parse_skip(ctx, pic, mb_addr, &mut mb)?;
                write_inter(
                    pic, pps, mb_addr, &mb, 0, 0, None, qp, slice_idx, &scaling, false,
                )?;
            }
            Step::Coded => {
                if mb_addr >= bound {
                    break;
                }
                pic.mb[mb_addr].slice = slice_idx;
                pic.mb[mb_addr].skip = false;
                inter::parse_mb(ctx, pic, &mut front, mb_addr, &mut mb)?;
                if let Some(intra_type) = mb.intra_type {
                    // Intra macroblocks of P and B slices: the type
                    // offset of Table 7-13/7-14 was consumed by the
                    // inter parser.
                    decode_intra_mb(
                        pic, &mut front, pps, mb_addr, slice_idx, cabac, &scaling, &mut qp,
                        intra_type, residual, pcm,
                    )?;
                } else {
                    let (cbp_luma, cbp_chroma) =
                        front.coded_block_pattern(&*pic, mb_addr, false)?;
                    let cbp_luma = cbp_luma as u16;
                    pic.mb[mb_addr].cbp = (cbp_luma as u8) | (cbp_chroma << 4);
                    // transform_size_8x8_flag of an inter macroblock
                    // comes after the coded block pattern, offered when
                    // the pattern codes luma and every partition is 8x8
                    // (clause 7.3.5.3, the oracle's sub-type check).
                    let transform8 = pps.transform8
                        && cbp_luma > 0
                        && mb.all8x8
                        && front.transform8_flag(pic.transform8_context(mb_addr, slice_idx))?;
                    pic.mb[mb_addr].transform8 = transform8;
                    if transform8 {
                        pic.mb[mb_addr].cbp8 = if cabac {
                            cbp_luma as u8 & 0xf
                        } else {
                            // CAVLC recomputes the bits from the
                            // segment totals after the residual.
                            0
                        };
                    }
                    if cbp_luma > 0 || cbp_chroma > 0 {
                        qp = next_qp(qp, &mut front, bd)?;
                    } else {
                        front.note_qp_absent();
                    }
                    let (nnz, dc) = parse_residual(
                        &*pic,
                        &mut front,
                        cabac,
                        mb_addr,
                        cbp_luma,
                        cbp_chroma,
                        false,
                        Some(transform8),
                        residual,
                    )?;
                    if !cabac && transform8 {
                        // The per-8x8 "any coefficient" bits the
                        // oracle's CAVLC driver recomputes.
                        let mut bits = 0u8;
                        for i8 in 0..4 {
                            bits |= u8::from(nnz[4 * i8] > 0) << i8;
                        }
                        pic.mb[mb_addr].cbp8 = bits;
                    }
                    if cabac && transform8 && pic.chroma444 {
                        // 4:4:4 codes the luma 8x8 coded_block_flag, so a
                        // coded quadrant may hold only Cb/Cr levels; the
                        // deblocking test reads the luma block itself.
                        let mut bits = 0u8;
                        // Only the coded quadrants were parsed this
                        // macroblock; the others count as empty.
                        for i8 in 0..4 {
                            let coded = cbp_luma & (1 << i8) != 0;
                            bits |= u8::from(coded && residual.y.luma8[i8].total > 0) << i8;
                        }
                        pic.mb[mb_addr].cbp8 = bits;
                    }
                    if cabac {
                        pic.mb[mb_addr].cbf_dc |= dc;
                    }
                    pic.mb[mb_addr].qp = qp;
                    pic.mb[mb_addr].nnz = nnz;
                    write_inter(
                        pic,
                        pps,
                        mb_addr,
                        &mb,
                        cbp_luma,
                        cbp_chroma,
                        Some(&**residual),
                        qp,
                        slice_idx,
                        &scaling,
                        transform8,
                    )?;
                }
            }
        }
        progress.mb_done(pic, mb_addr)?;
        mb_addr += 1;
        if !front.end_mb()? {
            break;
        }
    }
    Ok(())
}

/// Decodes one intra macroblock inside a P or B slice (the type offsets
/// of Tables 7-13 and 7-14 were consumed by the inter parser).
#[allow(clippy::too_many_arguments)]
fn decode_intra_mb(
    pic: &mut Picture,
    front: &mut Front,
    pps: &Pps,
    mb_addr: usize,
    slice_idx: u32,
    cabac: bool,
    scaling: &Scaling,
    qp: &mut u8,
    mb_type: u32,
    residual: &mut Residual,
    pcm: &mut Option<Box<[u16; PCM_SAMPLES]>>,
) -> Result<()> {
    let kind = parse_intra(
        pic, front, pps, mb_addr, slice_idx, cabac, qp, mb_type, residual, pcm,
    )?;
    let pcm_ref = pcm.as_deref().unwrap_or(&[0; PCM_SAMPLES]);
    recon_intra(pic, pps, scaling, mb_addr, kind, residual, pcm_ref)
}

/// The macroblock type of a parsed intra macroblock, as reconstruction
/// needs it; the rest of its syntax is in its `MbState`.
#[derive(Clone, Copy)]
enum IntraKind {
    Pcm,
    I4x4,
    I8x8,
    /// Intra_16x16 with its luma prediction mode.
    I16x16(u8),
}

/// Parses one intra macroblock after its mb_type: the transform size
/// flag, then the macroblock syntax into the picture state, `residual`
/// and, for I_PCM, `pcm`.
#[allow(clippy::too_many_arguments)]
fn parse_intra(
    pic: &mut Picture,
    front: &mut Front,
    pps: &Pps,
    mb_addr: usize,
    slice_idx: u32,
    cabac: bool,
    qp: &mut u8,
    mb_type: u32,
    residual: &mut Residual,
    pcm: &mut Option<Box<[u16; PCM_SAMPLES]>>,
) -> Result<IntraKind> {
    // transform_size_8x8_flag of an I_NxN macroblock comes right after
    // mb_type, before the intra prediction modes (clause 7.3.5.3); CABAC
    // derives its context from the left and top macroblocks' transform
    // sizes.
    let transform8 = if mb_type == 0 && pps.transform8 {
        front.transform8_flag(pic.transform8_context(mb_addr, slice_idx))?
    } else {
        false
    };
    Ok(match mb_type {
        25 => {
            let pcm_buf = pcm.get_or_insert_with(|| Box::new([0; PCM_SAMPLES]));
            parse_pcm(pic, front, mb_addr, slice_idx, pcm_buf)?;
            IntraKind::Pcm
        }
        0 if transform8 => {
            parse_intra8x8(pic, front, mb_addr, slice_idx, cabac, qp, residual)?;
            IntraKind::I8x8
        }
        0 => {
            parse_intra4x4(pic, front, mb_addr, slice_idx, cabac, qp, residual)?;
            IntraKind::I4x4
        }
        _ => IntraKind::I16x16(parse_intra16x16(
            pic, front, mb_addr, slice_idx, cabac, qp, mb_type, residual,
        )?),
    })
}

/// Reconstructs one intra macroblock from its parsed state in
/// `pic.mb[mb_addr]`, `residual` and, for I_PCM, `pcm`.
fn recon_intra(
    pic: &mut Picture,
    pps: &Pps,
    scaling: &Scaling,
    mb_addr: usize,
    kind: IntraKind,
    residual: &Residual,
    pcm: &[u16; PCM_SAMPLES],
) -> Result<()> {
    inter::store_intra_motion(pic, mb_addr);
    match kind {
        IntraKind::Pcm => {
            recon_pcm(pic, mb_addr, pcm);
            Ok(())
        }
        IntraKind::I4x4 => recon_intra4x4(pic, pps, mb_addr, scaling, residual),
        IntraKind::I8x8 => recon_intra8x8(pic, pps, mb_addr, scaling, residual),
        IntraKind::I16x16(mode) => recon_intra16x16(pic, pps, mb_addr, scaling, mode, residual),
    }
}

/// Reconstructs one inter macroblock from its prediction and residual and
/// writes it to the picture (clauses 8.4.2 and 8.5).
#[allow(clippy::too_many_arguments)]
fn write_inter(
    pic: &mut Picture,
    pps: &Pps,
    mb_addr: usize,
    mb: &crate::inter::InterMb,
    cbp_luma: u16,
    cbp_chroma: u8,
    residual: Option<&Residual>,
    qp: u8,
    slice_idx: u32,
    scaling: &Scaling,
    transform8: bool,
) -> Result<()> {
    let state = &mut pic.mb[mb_addr];
    state.slice = slice_idx;
    state.intra = false;
    state.intra4x4 = false;
    state.qp = qp;
    state.transform8 = transform8;
    if residual.is_none() {
        state.nnz = [0; 48];
    }
    let bypass = pic.transform_bypass(qp);
    for plane in 0..luma_planes(pic) {
        let pred = if plane == 0 {
            &mb.pred_luma
        } else {
            &mb.pred_chroma[plane - 1]
        };
        let levels = residual.map(|r| r.plane(plane));
        let qp_p = plane_qp(pic, pps, qp, plane);
        write_inter_plane(
            pic, plane, mb_addr, pred, cbp_luma, levels, qp_p, scaling, transform8, bypass,
        )?;
    }
    if pic.chroma444 {
        return Ok(());
    }
    write_inter_chroma(pic, pps, mb_addr, mb, cbp_chroma, residual, qp, scaling)
}

/// One plane coded with the luma residual syntax (luma, or Cb/Cr of
/// 4:4:4): the 16x16 prediction plus the residual of each coded 4x4 or
/// 8x8 transform block.
#[allow(clippy::too_many_arguments)]
fn write_inter_plane(
    pic: &mut Picture,
    plane: usize,
    mb_addr: usize,
    pred: &[u16; 256],
    cbp_luma: u16,
    residual: Option<&LumaResidual>,
    qp: u32,
    scaling: &Scaling,
    transform8: bool,
    bypass: bool,
) -> Result<()> {
    let (mb_x, mb_y) = (mb_addr % pic.width_mbs, mb_addr / pic.width_mbs);
    let max = pic.sample_max();
    let depth = if plane == 0 {
        pic.depth
    } else {
        pic.depth_chroma
    };
    let stride = pic.stride;
    let base = mb_y * 16 * stride + mb_x * 16;
    let samples = &mut pic.plane_mut(plane)[base..];
    for (y, row) in pred.as_chunks::<16>().0.iter().enumerate() {
        samples[y * stride..][..16].copy_from_slice(row);
    }
    if cbp_luma == 0 {
        return Ok(());
    }
    let Some(residual) = residual else {
        return Err(invalid("coded pattern without residual"));
    };
    if transform8 {
        for blk in 0..4usize {
            let levels = &residual.luma8[blk];
            if cbp_luma & (1 << blk) == 0 || levels.total == 0 {
                continue;
            }
            let (bx, by) = (8 * (blk & 1), 8 * (blk >> 1));
            let scale = scaling.list8(plane, true)?;
            let r = residual8(&levels.coeff, qp, scale, depth, bypass)?;
            add_res(&mut samples[by * stride + bx..], stride, &r, max);
        }
        return Ok(());
    }
    for (blk, &(bx, by)) in LUMA_BLOCK_POS.iter().enumerate() {
        let levels = &residual.luma[blk];
        if cbp_luma & (1 << (blk / 4)) == 0 || levels.total == 0 {
            continue;
        }
        let scale = scaling.list4(plane, true);
        let r = residual4(&levels.coeff, qp, scale, false, depth, bypass)?;
        add_res(&mut samples[by * stride + bx..], stride, &r, max);
    }
    Ok(())
}

/// Adds the residual `r` to the prediction at the start of `samples` (clause 8.5.14).
fn add_residual<const W: usize>(samples: &mut [u16], stride: usize, r: &[[i32; W]], max: i32) {
    for (y, r) in r.iter().enumerate() {
        let row: &mut [u16; W] = (&mut samples[y * stride..][..W]).try_into().unwrap();
        for (v, &r) in row.iter_mut().zip(r) {
            *v = clip_sample(max, *v, r);
        }
    }
}

/// Adds the block residual `r` to the samples at the start of `samples`
/// (clause 8.5.14); a flat residual adds one value to every sample.
fn add_res<const W: usize>(samples: &mut [u16], stride: usize, r: &Res<W>, max: i32) {
    match r {
        Res::Flat(0) => {}
        &Res::Flat(v) => {
            for y in 0..W {
                let row: &mut [u16; W] = (&mut samples[y * stride..][..W]).try_into().unwrap();
                for s in row.iter_mut() {
                    *s = clip_sample(max, *s, v);
                }
            }
        }
        Res::Coef(d) => crate::simd::put_idct(d, None, samples, stride, max),
        Res::Full(m) => add_residual(samples, stride, m, max),
    }
}

/// Writes the prediction `pred` plus the residual `r` (`None`: the
/// prediction alone) to the samples at the start of `samples` in one
/// pass, the reconstruction of clause 8.5.14.
fn put_block<const W: usize>(
    samples: &mut [u16],
    stride: usize,
    pred: &[[u16; W]; W],
    r: Option<&Res<W>>,
    max: i32,
) {
    if let Some(Res::Coef(d)) = r {
        return crate::simd::put_idct(d, Some(pred), samples, stride, max);
    }
    for (y, p) in pred.iter().enumerate() {
        let row: &mut [u16; W] = (&mut samples[y * stride..][..W]).try_into().unwrap();
        match r {
            None | Some(Res::Flat(0)) => *row = *p,
            Some(Res::Coef(_)) => unreachable!("transformed above"),
            Some(&Res::Flat(v)) => {
                for (s, &p) in row.iter_mut().zip(p) {
                    *s = clip_sample(max, p, v);
                }
            }
            Some(Res::Full(m)) => {
                for ((s, &p), &r) in row.iter_mut().zip(p).zip(&m[y]) {
                    *s = clip_sample(max, p, r);
                }
            }
        }
    }
}

/// The chroma half of `write_inter`: prediction plus DC and AC
/// residuals of both components.
#[allow(clippy::too_many_arguments)]
fn write_inter_chroma(
    pic: &mut Picture,
    pps: &Pps,
    mb_addr: usize,
    mb: &crate::inter::InterMb,
    cbp_chroma: u8,
    residual: Option<&Residual>,
    qp: u8,
    scaling: &Scaling,
) -> Result<()> {
    let (mb_x, mb_y) = (mb_addr % pic.width_mbs, mb_addr / pic.width_mbs);
    let max = pic.sample_max();
    let bypass = pic.transform_bypass(qp);
    // Chroma: prediction plus DC and AC residuals.
    let stride = pic.chroma_stride;
    let (x0, y0) = (mb_x * 8, mb_y * pic.chroma_mb_height);
    for comp in 0..2usize {
        let scale = if comp == 0 {
            &scaling.cb[1]
        } else {
            &scaling.cr[1]
        };
        let offset = if comp == 0 {
            pps.chroma_qp as i32
        } else {
            pps.second_chroma_qp as i32
        };
        let qp_c = transform::chroma_qp(
            i32::from(qp) - pic.qp_bd_offset() + offset,
            pic.qp_bd_offset(),
        ) as u32;
        let height = pic.chroma_mb_height;
        let residual = match (cbp_chroma, residual) {
            (0, _) => None,
            (_, Some(residual)) => Some(residual),
            (_, None) => return Err(invalid("coded pattern without residual")),
        };
        let format = (height, pic.depth_chroma);
        let plane = if comp == 0 { &mut pic.cb } else { &mut pic.cr };
        let samples = &mut plane[y0 * stride + x0..];
        let rows = mb.pred_chroma[comp].as_chunks::<8>().0;
        for (y, row) in rows.iter().take(height).enumerate() {
            samples[y * stride..][..8].copy_from_slice(row);
        }
        if let Some(residual) = residual {
            // Inter chroma has no residual DPCM: each coded 4x4 block
            // adds to the prediction on its own, the rest stay as predicted.
            chroma_blocks(
                format,
                residual,
                comp,
                cbp_chroma,
                qp_c,
                scale,
                bypass,
                |bx, by, r| {
                    add_res(&mut samples[by * stride + bx..], stride, r, max);
                },
            )?;
        }
    }
    Ok(())
}

/// The residual of one 4x4 block (clause 8.5.12): scaled and inverse
/// transformed, or with TransformBypassModeFlag the levels themselves.
fn residual4(
    coeff: &[i32; 16],
    qp: u32,
    scale: &LevelScale,
    dc_pre_dequant: bool,
    depth: u32,
    bypass: bool,
) -> Result<Res<4>> {
    if bypass {
        transform::bypass_4x4(coeff, depth).map(Res::Full)
    } else {
        transform::residual_4x4(coeff, qp, scale, dc_pre_dequant, depth)
    }
}

/// The residual of one 8x8 block (clause 8.5.13), bypass included.
fn residual8(
    coeff: &[i32; 64],
    qp: u32,
    scale: &LevelScale8,
    depth: u32,
    bypass: bool,
) -> Result<Res<8>> {
    if bypass {
        transform::bypass_8x8(coeff, depth).map(Res::Full)
    } else {
        transform::residual_8x8(coeff, qp, scale, depth)
    }
}

/// The (MbWidthC)x(MbHeightC) residual `rMb` of one chroma component of
/// 4:2:0/4:2:2 (clause 8.5.4 steps 1 and 2): the DC values, then each 4x4
/// block with its AC levels, without scaling or transform under
/// TransformBypassModeFlag.
#[allow(clippy::too_many_arguments)]
fn chroma_residual(
    pic: &Picture,
    residual: &Residual,
    comp: usize,
    cbp_chroma: u8,
    qp_c: u32,
    scale: &LevelScale,
    bypass: bool,
) -> Result<[[i32; 8]; 16]> {
    let mut out = [[0i32; 8]; 16];
    let format = (pic.chroma_mb_height, pic.depth_chroma);
    chroma_blocks(
        format,
        residual,
        comp,
        cbp_chroma,
        qp_c,
        scale,
        bypass,
        |bx, by, r| {
            for (y, row) in r.matrix().iter().enumerate() {
                out[by + y][bx..bx + 4].copy_from_slice(row);
            }
        },
    )?;
    Ok(out)
}

/// The chroma residual of `chroma_residual` one 4x4 block at a time:
/// `each(bx, by, r)` receives every block with a non-zero DC or coded AC
/// levels at its component-relative position; the other blocks are zero.
#[allow(clippy::too_many_arguments)]
fn chroma_blocks(
    (height, depth): (usize, u32),
    residual: &Residual,
    comp: usize,
    cbp_chroma: u8,
    qp_c: u32,
    scale: &LevelScale,
    bypass: bool,
    mut each: impl FnMut(usize, usize, &Res<4>),
) -> Result<()> {
    let dc = if bypass {
        transform::bypass_chroma_dc(&residual.chroma_dc[comp].coeff, height == 16, depth)?
    } else {
        chroma_dc(
            (height, depth),
            &residual.chroma_dc[comp].coeff,
            qp_c,
            scale,
        )?
    };
    for (blk, &dc_blk) in dc.iter().take(height / 2).enumerate() {
        let ac = cbp_chroma == 2 && residual.chroma[comp][blk].total > 0;
        if dc_blk == 0 && !ac {
            continue;
        }
        let (bx, by) = ((blk % 2) * 4, (blk / 2) * 4);
        let mut coeff = [0i32; 16];
        coeff[0] = dc_blk;
        if ac {
            coeff[1..].copy_from_slice(&residual.chroma[comp][blk].coeff[..15]);
        }
        let r = residual4(&coeff, qp_c, scale, true, depth, bypass)?;
        each(bx, by, &r);
    }
    Ok(())
}

fn next_qp(qp: u8, front: &mut Front, bd: i32) -> Result<u8> {
    let delta = front.mb_qp_delta()?;
    if !(-(26 + bd / 2)..=(25 + bd / 2)).contains(&delta) {
        return Err(invalid("mb_qp_delta out of bit-depth range"));
    }
    Ok((i32::from(qp) + delta).rem_euclid(52 + bd) as u8)
}

/// Clip1Y/Clip1C of clause 8.5.7 over `max`, the representable range.
fn clip_sample(max: i32, pred: u16, residual: i32) -> u16 {
    (i32::from(pred) + residual).clamp(0, max) as u16
}

/// Samples of one I_PCM macroblock: 256 luma plus at most 2 x 256 chroma.
pub(crate) const PCM_SAMPLES: usize = 768;

/// Parses one I_PCM macroblock (clause 7.3.5) into `out` and the picture
/// state.
fn parse_pcm(
    pic: &mut Picture,
    front: &mut Front,
    mb_addr: usize,
    slice_idx: u32,
    out: &mut [u16; PCM_SAMPLES],
) -> Result<()> {
    // Clause 7.3.5.3: PCM samples use exactly BitDepthY/C bits,
    // packed consecutively after byte alignment, not padded to u16.
    // The scope requires equal component depths.
    let depth = pic.depth as usize;
    let (cw, ch) = (pic.chroma_mb_width, pic.chroma_mb_height);
    let count = 256 + 2 * cw * ch;
    let mut samples = [0u8; 1024];
    front.pcm(&mut samples[..count * depth / 8])?;
    front.note_qp_absent();
    for (i, value) in out[..count].iter_mut().enumerate() {
        let mut v = 0;
        for bit in i * depth..(i + 1) * depth {
            v = (v << 1) | u16::from((samples[bit / 8] >> (7 - bit % 8)) & 1);
        }
        *value = v;
    }
    let state = &mut pic.mb[mb_addr];
    state.slice = slice_idx;
    // qPz of an I_PCM macroblock is 0 in the deblocking filter (clause 8.7.2).
    state.qp = (6 * (pic.depth - 8)) as u8;
    state.intra = true;
    state.intra4x4 = false;
    state.nnz = [16; 48];
    state.pcm = true;
    // The reference decoder marks every luma quadrant and both chroma
    // patterns of an I_PCM macroblock coded, and both chroma DC blocks.
    state.cbp = 0x0f | (2 << 4);
    state.cbf_dc = 0b111;
    state.chroma_mode = 0;
    Ok(())
}

/// Writes the samples `parse_pcm` read.
fn recon_pcm(pic: &mut Picture, mb_addr: usize, samples: &[u16; PCM_SAMPLES]) {
    let (cw, ch) = (pic.chroma_mb_width, pic.chroma_mb_height);
    let mb_x = mb_addr % pic.width_mbs;
    let mb_y = mb_addr / pic.width_mbs;
    let (x0, y0) = (mb_x * 16, mb_y * 16);
    for y in 0..16 {
        let at = (y0 + y) * pic.stride + x0;
        pic.luma[at..at + 16].copy_from_slice(&samples[y * 16..y * 16 + 16]);
    }
    let (cx, cy) = (mb_x * cw, mb_y * ch);
    let stride = pic.chroma_stride;
    for comp in 0..2 {
        let plane = if comp == 0 { &mut pic.cb } else { &mut pic.cr };
        let base = 256 + comp * cw * ch;
        for y in 0..ch {
            let at = (cy + y) * stride + cx;
            plane[at..at + cw].copy_from_slice(&samples[base + y * cw..base + y * cw + cw]);
        }
    }
}

fn chroma_dc(
    (height, depth): (usize, u32),
    coeff: &[i32; 16],
    qp: u32,
    scale: &transform::LevelScale,
) -> Result<[i32; 8]> {
    if height == 16 {
        transform::chroma_dc_2x4(coeff[..8].try_into().unwrap(), qp, scale, depth)
    } else {
        let mut out = [0; 8];
        out[..4].copy_from_slice(&transform::chroma_dc_2x2(
            coeff[..4].try_into().unwrap(),
            qp,
            scale,
            depth,
        )?);
        Ok(out)
    }
}

/// Residual levels of one plane coded with the luma syntax (clause
/// 7.3.5.3.1 residual_luma): luma, and Cb/Cr of 4:4:4.
#[derive(Clone, Copy)]
struct LumaResidual {
    luma: [cavlc::Levels; 16],
    /// Intra_16x16 DC block (clause 7.3.5.3.1); zero otherwise.
    luma_dc: cavlc::Levels,
    /// The four 8x8 blocks of a transform_size_8x8 macroblock.
    luma8: [Levels64; 4],
}

impl LumaResidual {
    fn zero() -> Self {
        Self {
            luma: [cavlc::Levels::zero(); 16],
            luma_dc: cavlc::Levels::zero(),
            luma8: [Levels64 {
                coeff: [0; 64],
                total: 0,
                seg_totals: [0; 4],
            }; 4],
        }
    }
}

/// Residual levels of one macroblock: luma blocks plus chroma.
///
/// One instance per slice is reused for every macroblock: `parse_residual`
/// writes only the blocks the macroblock codes, and every reader gates on
/// the same coded pattern, so blocks of earlier macroblocks are never read.
struct Residual {
    y: LumaResidual,
    /// Cb and Cr of 4:4:4, coded like luma.
    cbcr: [LumaResidual; 2],
    chroma: [[cavlc::Levels; 8]; 2],
    chroma_dc: [cavlc::Levels; 2],
}

impl Residual {
    fn zero() -> Self {
        Self {
            y: LumaResidual::zero(),
            cbcr: [LumaResidual::zero(); 2],
            chroma: [[cavlc::Levels::zero(); 8]; 2],
            chroma_dc: [cavlc::Levels::zero(); 2],
        }
    }

    fn plane(&self, plane: usize) -> &LumaResidual {
        if plane == 0 {
            &self.y
        } else {
            &self.cbcr[plane - 1]
        }
    }
}

/// Parses the residual_luma() blocks of one plane (clause 7.3.5.3.1):
/// the Intra_16x16 DC and AC blocks, the 4x4 blocks or the 8x8 blocks,
/// with the neighbourhood contexts of the plane (4:4:4 Cb/Cr blocks use
/// their own component's neighbours and CABAC categories).
#[allow(clippy::too_many_arguments)]
fn parse_luma_like(
    pic: &Picture,
    front: &mut Front,
    cabac: bool,
    mb_addr: usize,
    plane: usize,
    cbp_luma: u16,
    intra16x16: bool,
    transform8: bool,
    own: &mut [u8; 48],
    dc: &mut u8,
    out: &mut LumaResidual,
) -> Result<()> {
    let cur_intra = pic.mb[mb_addr].intra;
    let base = 16 * plane;
    let block = |front: &mut Front,
                 kind: ResKind,
                 left: Option<u8>,
                 above: Option<u8>|
     -> Result<cavlc::Levels> {
        front.residual_block(kind, plane, BlockNb { left, above }, cur_intra)
    };
    if transform8 {
        // One 8x8 block per coded 8x8 (clause 7.3.5.3.1): CAVLC reads
        // four 16-coefficient segments with the TotalCoeff context of
        // the corresponding 4x4 blocks, CABAC one 64-position block;
        // its coded_block_flag is inferred unless the stream is 4:4:4.
        for i8 in 0..4usize {
            if cbp_luma & (1 << i8) == 0 {
                continue;
            }
            let block_nb = if cabac && pic.chroma444 {
                let (left, above) = pic.block8_cbf_nb(mb_addr, i8, own, plane);
                BlockNb { left, above }
            } else if cabac {
                let first = luma_block_idx(8 * (i8 & 1), 8 * (i8 >> 1));
                let (left, above) = pic.luma_nnz(mb_addr, first, own, plane);
                BlockNb { left, above }
            } else {
                BlockNb {
                    left: None,
                    above: None,
                }
            };
            // The CAVLC segment context is read live: the segments
            // decoded before this one update `own` per segment, so the
            // next segment's neighbourhood context sees them.
            let mut seg_ctx = |i4: usize, totals: [u8; 4]| -> BlockNb {
                own[base + 4 * i8..base + 4 * i8 + i4].copy_from_slice(&totals[..i4]);
                let (left, above) = pic.luma_nnz(mb_addr, 4 * i8 + i4, own, plane);
                BlockNb { left, above }
            };
            out.luma8[i8] =
                front.residual_8x8(plane, pic.chroma444, block_nb, &mut seg_ctx, cur_intra)?;
            // The nnz slots the oracle writes back: the CAVLC segment
            // totals with the block sum in the top-left slot, the CABAC
            // total in all four slots.
            let totals = if cabac {
                [out.luma8[i8].total; 4]
            } else {
                out.luma8[i8].seg_totals
            };
            own[base + 4 * i8..base + 4 * i8 + 4].copy_from_slice(&totals);
            if !cabac {
                // The oracle replaces the top-left slot with the sum.
                own[base + 4 * i8] = out.luma8[i8].total;
            }
        }
    } else if intra16x16 {
        // The Intra_16x16 DC comes first (clause 7.3.5.3.1): CAVLC reads
        // it with the TotalCoeff context of block 0 (clause 9.2.1 steps
        // 1 and 4), CABAC with the coded state of the neighbouring DC
        // blocks of the same component (clause 9.3.3.1.1.9).
        let (left, above) = if cabac {
            pic.luma_dc_nb(mb_addr, plane)
        } else {
            pic.luma_nnz(mb_addr, 0, own, plane)
        };
        out.luma_dc = block(front, ResKind::LumaDc, left, above)?;
        *dc |= u8::from(out.luma_dc.total > 0) << plane;
        if cbp_luma != 0 {
            for blk in 0..16 {
                let (left, above) = pic.luma_nnz(mb_addr, blk, own, plane);
                out.luma[blk] = block(front, ResKind::LumaAc, left, above)?;
                own[base + blk] = out.luma[blk].total;
            }
        }
    } else {
        for blk in 0..16 {
            if cbp_luma & (1 << (blk / 4)) == 0 {
                continue;
            }
            let (left, above) = pic.luma_nnz(mb_addr, blk, own, plane);
            out.luma[blk] = block(front, ResKind::Luma4x4, left, above)?;
            own[base + blk] = out.luma[blk].total;
        }
    }
    Ok(())
}

/// Parses the residual blocks of one macroblock in the clause 7.3.5.3
/// order: luma, then chroma DC and AC, or with 4:4:4 the Cb and Cr
/// planes with the luma syntax. Fills `out` with the levels and returns the TotalCoeff per
/// block for the neighbourhood contexts, and which DC blocks were coded
/// (the CABAC context of later coded_block_flag reads).
#[allow(clippy::too_many_arguments)]
fn parse_residual(
    pic: &Picture,
    front: &mut Front,
    cabac: bool,
    mb_addr: usize,
    cbp_luma: u16,
    cbp_chroma: u8,
    intra16x16: bool,
    transform8: Option<bool>,
    out: &mut Residual,
) -> Result<([u8; 48], u8)> {
    // TotalCoeff of the blocks decoded so far of this macroblock (clauses
    // 9.2.1 step 6 and 9.3.3.1.2): the neighbourhood context of a block
    // also covers in-macroblock neighbours, which are not in the picture
    // state yet.
    let mut own = [0u8; 48];
    let mut dc = 0u8;
    let transform8 = transform8 == Some(true);
    parse_luma_like(
        pic, front, cabac, mb_addr, 0, cbp_luma, intra16x16, transform8, &mut own, &mut dc,
        &mut out.y,
    )?;
    if pic.chroma444 {
        for (index, levels) in out.cbcr.iter_mut().enumerate() {
            parse_luma_like(
                pic,
                front,
                cabac,
                mb_addr,
                index + 1,
                cbp_luma,
                intra16x16,
                transform8,
                &mut own,
                &mut dc,
                levels,
            )?;
        }
        return Ok((own, dc));
    }
    let cur_intra = pic.mb[mb_addr].intra;
    let block = |front: &mut Front,
                 kind: ResKind,
                 left: Option<u8>,
                 above: Option<u8>|
     -> Result<cavlc::Levels> {
        front.residual_block(kind, 0, BlockNb { left, above }, cur_intra)
    };
    if cbp_chroma > 0 {
        for comp in 0..2 {
            let (left, above) = pic.chroma_dc_nb(mb_addr, comp);
            out.chroma_dc[comp] = block(
                front,
                if pic.chroma_mb_height == 16 {
                    ResKind::ChromaDc422
                } else {
                    ResKind::ChromaDc
                },
                left,
                above,
            )?;
            dc |= u8::from(out.chroma_dc[comp].total > 0) << (1 + comp);
        }
    }
    if cbp_chroma == 2 {
        for comp in 0..2 {
            for blk in 0..pic.chroma_mb_height / 2 {
                let (left, above) = pic.chroma_nnz(mb_addr, comp, blk, &own);
                out.chroma[comp][blk] = block(front, ResKind::ChromaAc, left, above)?;
                own[16 + comp * 16 + blk] = out.chroma[comp][blk].total;
            }
        }
    }
    Ok((own, dc))
}

/// The caller's state of the intra 4x4 mode derivation: the modes
/// decoded so far of this macroblock plus the picture's neighbours
/// (clause 8.3.1.1).
struct Intra4x4Modes<'a> {
    pic: &'a Picture,
    mb_x: usize,
    mb_y: usize,
    mb: usize,
    modes: [u8; 16],
}

impl IntraModes for Intra4x4Modes<'_> {
    fn pred(&self, blk: usize) -> u8 {
        let (x, y) = LUMA_BLOCK_POS[blk];
        let avail = self.pic.availability(self.mb_x, self.mb_y);
        let (mut mode_a, a_ok) = if x > 0 {
            (self.modes[luma_block_idx(x - 4, y)], true)
        } else if avail.left {
            let state = &self.pic.mb[self.mb - 1];
            (
                if state.intra4x4 {
                    state.pred4x4[luma_block_idx(12, y)]
                } else {
                    2
                },
                true,
            )
        } else {
            (2, false)
        };
        let (mut mode_b, b_ok) = if y > 0 {
            (self.modes[luma_block_idx(x, y - 4)], true)
        } else if avail.top {
            let state = &self.pic.mb[self.mb - self.pic.width_mbs];
            (
                if state.intra4x4 {
                    state.pred4x4[luma_block_idx(x, 12)]
                } else {
                    2
                },
                true,
            )
        } else {
            (2, false)
        };
        if !a_ok || !b_ok {
            mode_a = 2;
            mode_b = 2;
        }
        mode_a.min(mode_b)
    }

    fn set(&mut self, blk: usize, mode: u8) {
        if self.pic.mb[self.mb].transform8 {
            // Clause 8.3.2: one 8x8 mode covers all four constituent
            // 4x4 locations, including neighbours used by the next block.
            self.modes[blk..blk + 4].fill(mode);
        } else {
            self.modes[blk] = mode;
        }
    }
}

/// Parses one Intra_4x4 macroblock (clause 7.3.5) into the picture state
/// and `residual`.
#[allow(clippy::too_many_arguments)]
fn parse_intra4x4(
    pic: &mut Picture,
    front: &mut Front,
    mb_addr: usize,
    slice_idx: u32,
    cabac: bool,
    qp: &mut u8,
    residual: &mut Residual,
) -> Result<()> {
    let mb_x = mb_addr % pic.width_mbs;
    let mb_y = mb_addr / pic.width_mbs;
    let bd = pic.qp_bd_offset();
    {
        let state = &mut pic.mb[mb_addr];
        state.slice = slice_idx;
        state.intra = true;
        state.intra4x4 = true;
    }
    // The predicted mode of each block follows the luma4x4BlkIdx order
    // of Figure 6-10 (clause 8.3.1.1): blocks already derived this
    // macroblock come from `modes`, the neighbours from the picture.
    let mut modes = Intra4x4Modes {
        pic,
        mb_x,
        mb_y,
        mb: mb_addr,
        modes: [2u8; 16],
    };
    front.intra4x4_modes(&mut modes)?;
    let modes = modes.modes;
    pic.mb[mb_addr].pred4x4 = modes;
    // intra_chroma_pred_mode is absent with 4:4:4 (clause 7.3.5.1).
    let chroma_mode = if pic.chroma444 {
        0
    } else {
        front.chroma_mode(&*pic, mb_addr)?
    };
    pic.mb[mb_addr].chroma_mode = chroma_mode;
    let (cbp_luma, cbp_chroma) = front.coded_block_pattern(&*pic, mb_addr, true)?;
    pic.mb[mb_addr].cbp = cbp_luma | (cbp_chroma << 4);
    if cbp_luma > 0 || cbp_chroma > 0 {
        *qp = next_qp(*qp, front, bd)?;
    } else {
        front.note_qp_absent();
    }
    pic.mb[mb_addr].qp = *qp;
    let (nnz, dc) = parse_residual(
        pic,
        front,
        cabac,
        mb_addr,
        cbp_luma as u16,
        cbp_chroma,
        false,
        None,
        residual,
    )?;
    if cabac {
        pic.mb[mb_addr].cbf_dc |= dc;
    }
    pic.mb[mb_addr].nnz = nnz;
    Ok(())
}

/// Reconstructs the Intra_4x4 macroblock `parse_intra4x4` parsed.
fn recon_intra4x4(
    pic: &mut Picture,
    pps: &Pps,
    mb_addr: usize,
    scaling: &Scaling,
    residual: &Residual,
) -> Result<()> {
    let mb_x = mb_addr % pic.width_mbs;
    let mb_y = mb_addr / pic.width_mbs;
    let avail = pic.availability(mb_x, mb_y);
    let max = pic.sample_max();
    let state = &pic.mb[mb_addr];
    let (modes, qp, chroma_mode) = (state.pred4x4, state.qp, state.chroma_mode);
    let (cbp_luma, cbp_chroma) = (state.cbp & 15, state.cbp >> 4);
    // Luma reconstruction (clause 8.3.1): predict each block, add residual.
    // 4:4:4 predicts Cb and Cr with the same modes (clause 8.3.4.5).
    let bypass = pic.transform_bypass(qp);
    for plane in 0..luma_planes(pic) {
        let levels = residual.plane(plane);
        let qp_p = plane_qp(pic, pps, qp, plane);
        for blk in 0..16 {
            let (bx, by) = LUMA_BLOCK_POS[blk];
            let pred =
                intra::predict_4x4_with_avail(pic, plane, mb_x, mb_y, blk, modes[blk], avail);
            // A block without levels has a zero residual (DPCM included).
            let r = if cbp_luma & (1 << (blk / 4)) != 0 && levels.luma[blk].total > 0 {
                let r = residual4(
                    &levels.luma[blk].coeff,
                    qp_p,
                    scaling.list4(plane, false),
                    false,
                    pic.depth,
                    bypass,
                )?;
                Some(if bypass && modes[blk] <= 1 {
                    // Clause 8.5.1 step 3: vertical/horizontal residual DPCM.
                    let mut m = r.matrix();
                    transform::bypass_dpcm(&mut m, modes[blk] == 1);
                    Res::Full(m)
                } else {
                    r
                })
            } else {
                None
            };
            let stride = pic.stride;
            let at = (mb_y * 16 + by) * stride + mb_x * 16 + bx;
            put_block(
                &mut pic.plane_mut(plane)[at..],
                stride,
                &pred,
                r.as_ref(),
                max,
            );
        }
    }
    if pic.chroma444 {
        return Ok(());
    }
    reconstruct_chroma_with_avail(
        pic,
        pps,
        mb_x,
        mb_y,
        chroma_mode,
        cbp_chroma,
        residual,
        scaling,
        qp,
        avail,
    )?;
    Ok(())
}

/// Decodes one Intra_8x8 macroblock: four 8x8 blocks predicted from the
/// filtered references of clause 8.3.2, with the 8x8 transform residual.
#[allow(clippy::too_many_arguments)]
fn parse_intra8x8(
    pic: &mut Picture,
    front: &mut Front,
    mb_addr: usize,
    slice_idx: u32,
    cabac: bool,
    qp: &mut u8,
    residual: &mut Residual,
) -> Result<()> {
    let mb_x = mb_addr % pic.width_mbs;
    let mb_y = mb_addr / pic.width_mbs;
    let bd = pic.qp_bd_offset();
    {
        let state = &mut pic.mb[mb_addr];
        state.slice = slice_idx;
        state.intra = true;
        state.intra4x4 = true;
        state.transform8 = true;
    }
    // The four prev_intra8x8_pred_mode pairs resolve against the
    // predicted mode of each 8x8 block (the 4x4 derivation at its
    // top-left block); the mode spreads over the block's 4x4 slots.
    let mut modes = Intra4x4Modes {
        pic,
        mb_x,
        mb_y,
        mb: mb_addr,
        modes: [2u8; 16],
    };
    front.intra8x8_modes(&mut modes)?;
    let modes = modes.modes;
    for blk in 0..4usize {
        for i4 in 0..4 {
            pic.mb[mb_addr].pred4x4[4 * blk + i4] = modes[4 * blk];
        }
    }
    // intra_chroma_pred_mode is absent with 4:4:4 (clause 7.3.5.1).
    let chroma_mode = if pic.chroma444 {
        0
    } else {
        front.chroma_mode(&*pic, mb_addr)?
    };
    pic.mb[mb_addr].chroma_mode = chroma_mode;
    let (cbp_luma, cbp_chroma) = front.coded_block_pattern(&*pic, mb_addr, true)?;
    pic.mb[mb_addr].cbp = cbp_luma | (cbp_chroma << 4);
    pic.mb[mb_addr].cbp8 = cbp_luma;
    if cbp_luma > 0 || cbp_chroma > 0 {
        *qp = next_qp(*qp, front, bd)?;
    } else {
        front.note_qp_absent();
    }
    pic.mb[mb_addr].qp = *qp;
    let (nnz, dc) = parse_residual(
        pic,
        front,
        cabac,
        mb_addr,
        cbp_luma as u16,
        cbp_chroma,
        false,
        Some(true),
        residual,
    )?;
    if cabac {
        pic.mb[mb_addr].cbf_dc |= dc;
    }
    pic.mb[mb_addr].nnz = nnz;
    Ok(())
}

/// Reconstructs the Intra_8x8 macroblock `parse_intra8x8` parsed.
fn recon_intra8x8(
    pic: &mut Picture,
    pps: &Pps,
    mb_addr: usize,
    scaling: &Scaling,
    residual: &Residual,
) -> Result<()> {
    let mb_x = mb_addr % pic.width_mbs;
    let mb_y = mb_addr / pic.width_mbs;
    let avail = pic.availability(mb_x, mb_y);
    let state = &pic.mb[mb_addr];
    // The 8x8 mode of block `blk` sits in all four of its 4x4 slots.
    let (modes, qp, chroma_mode) = (state.pred4x4, state.qp, state.chroma_mode);
    let (cbp_luma, cbp_chroma) = (state.cbp & 15, state.cbp >> 4);
    // Luma reconstruction: predict each 8x8 block, add the residual;
    // 4:4:4 repeats it for Cb and Cr with the same modes.
    let max = pic.sample_max();
    let bypass = pic.transform_bypass(qp);
    for plane in 0..luma_planes(pic) {
        let levels = residual.plane(plane);
        let qp_p = plane_qp(pic, pps, qp, plane);
        for blk in 0..4usize {
            let (bx, by) = (8 * (blk & 1), 8 * (blk >> 1));
            let mode = modes[4 * blk];
            let pred = if bypass && mode <= 1 && pic.x264_old {
                unfiltered_8x8(pic, plane, mb_x, mb_y, blk, mode, avail)
            } else {
                intra::predict_8x8_with_avail(pic, plane, mb_x, mb_y, blk, mode, avail)
            };
            // The list is checked for every coded block, as before the
            // zero-level shortcut.
            let r = if cbp_luma & (1 << blk) != 0 {
                let scale = scaling.list8(plane, false)?;
                if levels.luma8[blk].total > 0 {
                    let r = residual8(&levels.luma8[blk].coeff, qp_p, scale, pic.depth, bypass)?;
                    Some(if bypass && mode <= 1 {
                        // Clause 8.5.3 step 3.
                        let mut m = r.matrix();
                        transform::bypass_dpcm(&mut m, mode == 1);
                        Res::Full(m)
                    } else {
                        r
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let stride = pic.stride;
            let at = (mb_y * 16 + by) * stride + mb_x * 16 + bx;
            put_block(
                &mut pic.plane_mut(plane)[at..],
                stride,
                &pred,
                r.as_ref(),
                max,
            );
        }
    }
    if pic.chroma444 {
        return Ok(());
    }
    reconstruct_chroma_with_avail(
        pic,
        pps,
        mb_x,
        mb_y,
        chroma_mode,
        cbp_chroma,
        residual,
        scaling,
        qp,
        avail,
    )?;
    Ok(())
}

/// Parses one Intra_16x16 macroblock (clause 7.3.5) into the picture
/// state and `residual`; returns its luma prediction mode.
#[allow(clippy::too_many_arguments)]
fn parse_intra16x16(
    pic: &mut Picture,
    front: &mut Front,
    mb_addr: usize,
    slice_idx: u32,
    cabac: bool,
    qp: &mut u8,
    mb_type: u32,
    residual: &mut Residual,
) -> Result<u8> {
    let bd = pic.qp_bd_offset();
    let mode = ((mb_type - 1) % 4) as u8;
    // Clause 7.4.5: 4:4:4 derives no chroma pattern. The oracle decodes
    // an mb_type that carries one anyway, ignoring that part, so a
    // tolerant decode does not lose the picture.
    let cbp_chroma = if pic.chroma444 {
        0
    } else {
        ((mb_type - 1) / 4 % 3) as u8
    };
    let cbp_luma = mb_type >= 13;
    {
        let state = &mut pic.mb[mb_addr];
        state.slice = slice_idx;
        state.intra = true;
        state.intra4x4 = false;
        // Table 7-11: CodedBlockPatternLuma is 15 when set, the chroma
        // pattern is (mb_type - 1) / 4 % 3.
        state.cbp = (u8::from(cbp_luma) * 15) | (cbp_chroma << 4);
    }
    // intra_chroma_pred_mode is absent with 4:4:4 (clause 7.3.5.1).
    let chroma_mode = if pic.chroma444 {
        0
    } else {
        front.chroma_mode(&*pic, mb_addr)?
    };
    pic.mb[mb_addr].chroma_mode = chroma_mode;
    *qp = next_qp(*qp, front, bd)?;
    pic.mb[mb_addr].qp = *qp;
    let (nnz, dc) = parse_residual(
        pic,
        front,
        cabac,
        mb_addr,
        if cbp_luma { 1 } else { 0 },
        cbp_chroma,
        true,
        None,
        residual,
    )?;
    if cabac {
        pic.mb[mb_addr].cbf_dc |= dc;
    }
    pic.mb[mb_addr].nnz = nnz;
    Ok(mode)
}

/// Reconstructs the Intra_16x16 macroblock `parse_intra16x16` parsed.
fn recon_intra16x16(
    pic: &mut Picture,
    pps: &Pps,
    mb_addr: usize,
    scaling: &Scaling,
    mode: u8,
    residual: &Residual,
) -> Result<()> {
    let mb_x = mb_addr % pic.width_mbs;
    let mb_y = mb_addr / pic.width_mbs;
    let avail = pic.availability(mb_x, mb_y);
    let max = pic.sample_max();
    let state = &pic.mb[mb_addr];
    let (qp, chroma_mode) = (state.qp, state.chroma_mode);
    let (cbp_luma, cbp_chroma) = (state.cbp & 15 != 0, state.cbp >> 4);
    let bypass = pic.transform_bypass(qp);
    for plane in 0..luma_planes(pic) {
        let levels = residual.plane(plane);
        let qp_p = plane_qp(pic, pps, qp, plane);
        let scale = scaling.list4(plane, false);
        let mut out = intra::predict_16x16_with_avail(pic, plane, mb_x, mb_y, mode, avail);
        let dc = if bypass {
            transform::bypass_luma_dc(&levels.luma_dc.coeff, pic.depth)?
        } else {
            transform::luma_dc_16x16(&levels.luma_dc.coeff, qp_p, scale, pic.depth)?
        };
        // The Intra_16x16 DC block is always coded (clause 7.3.5.3.1) and
        // its dequantised value is always lumaList[0] of every 4x4 block
        // (clause 8.5.2 step 2); CodedBlockPatternLuma only gates the AC
        // levels. 4:4:4 Cb/Cr follow the same process (clause 8.5.12).
        // Clause 8.5.2 step 3: a lossless vertical/horizontal macroblock
        // runs the DPCM over the whole 16x16 residual; otherwise each 4x4
        // block adds to the prediction on its own.
        let depth = pic.depth;
        let block = |blk: usize| -> Result<Res<4>> {
            let (bx, by) = LUMA_BLOCK_POS[blk];
            let mut coeff = [0i32; 16];
            coeff[0] = dc[(by / 4) * 4 + bx / 4];
            if cbp_luma {
                coeff[1..].copy_from_slice(&levels.luma[blk].coeff[..15]);
            }
            residual4(&coeff, qp_p, scale, true, depth, bypass)
        };
        if bypass && mode <= 1 {
            let mut r_mb = [[0i32; 16]; 16];
            for (blk, &(bx, by)) in LUMA_BLOCK_POS.iter().enumerate() {
                for (y, row) in block(blk)?.matrix().iter().enumerate() {
                    r_mb[by + y][bx..bx + 4].copy_from_slice(row);
                }
            }
            transform::bypass_dpcm(&mut r_mb, mode == 1);
            add_residual(out.as_flattened_mut(), 16, &r_mb, max);
        } else {
            for (blk, &(bx, by)) in LUMA_BLOCK_POS.iter().enumerate() {
                // Zero DC and no AC levels: a zero residual.
                if dc[(by / 4) * 4 + bx / 4] == 0 && (!cbp_luma || levels.luma[blk].total == 0) {
                    continue;
                }
                add_res(
                    &mut out.as_flattened_mut()[by * 16 + bx..],
                    16,
                    &block(blk)?,
                    max,
                );
            }
        }
        pic.write_16x16(plane, mb_x * 16, mb_y * 16, &out);
    }
    if pic.chroma444 {
        return Ok(());
    }
    reconstruct_chroma_with_avail(
        pic,
        pps,
        mb_x,
        mb_y,
        chroma_mode,
        cbp_chroma,
        residual,
        scaling,
        qp,
        avail,
    )?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn reconstruct_chroma(
    pic: &mut Picture,
    pps: &Pps,
    mb_x: usize,
    mb_y: usize,
    chroma_mode: u8,
    cbp_chroma: u8,
    residual: &Residual,
    scaling: &Scaling,
    qp: u8,
) -> Result<()> {
    let avail = pic.availability(mb_x, mb_y);
    reconstruct_chroma_with_avail(
        pic,
        pps,
        mb_x,
        mb_y,
        chroma_mode,
        cbp_chroma,
        residual,
        scaling,
        qp,
        avail,
    )
}

#[allow(clippy::too_many_arguments)]
fn reconstruct_chroma_with_avail(
    pic: &mut Picture,
    pps: &Pps,
    mb_x: usize,
    mb_y: usize,
    chroma_mode: u8,
    cbp_chroma: u8,
    residual: &Residual,
    scaling: &Scaling,
    qp: u8,
    avail: MbAvailability,
) -> Result<()> {
    let max = pic.sample_max();
    let stride = pic.chroma_stride;
    let (x0, y0) = (mb_x * 8, mb_y * pic.chroma_mb_height);
    let bypass = pic.transform_bypass(qp);
    let height = pic.chroma_mb_height;
    for comp in 0..2usize {
        let scale = if comp == 0 {
            &scaling.cb[0]
        } else {
            &scaling.cr[0]
        };
        let offset = if comp == 0 {
            pps.chroma_qp as i32
        } else {
            pps.second_chroma_qp as i32
        };
        let qp_c = transform::chroma_qp(
            i32::from(qp) - pic.qp_bd_offset() + offset,
            pic.qp_bd_offset(),
        ) as u32;
        let mut block = intra::predict_chroma_with_avail(pic, mb_x, mb_y, comp, chroma_mode, avail);
        if cbp_chroma > 0 && bypass && matches!(chroma_mode, 1 | 2) {
            let mut r = chroma_residual(pic, residual, comp, cbp_chroma, qp_c, scale, bypass)?;
            // Clause 8.5.4 step 3: horPredFlag is 2 - intra_chroma_pred_mode.
            transform::bypass_dpcm(&mut r[..height], chroma_mode == 1);
            add_residual(block.as_flattened_mut(), 8, &r[..height], max);
        } else if cbp_chroma > 0 {
            // Without the DPCM each coded 4x4 block adds on its own.
            let format = (height, pic.depth_chroma);
            chroma_blocks(
                format,
                residual,
                comp,
                cbp_chroma,
                qp_c,
                scale,
                bypass,
                |bx, by, r| {
                    add_res(&mut block.as_flattened_mut()[by * 8 + bx..], 8, r, max);
                },
            )?;
        }
        let plane = if comp == 0 { &mut pic.cb } else { &mut pic.cr };
        for (y, row) in block.iter().take(height).enumerate() {
            let at = (y0 + y) * stride + x0;
            plane[at..at + 8].copy_from_slice(&row[..]);
        }
    }
    Ok(())
}

/// The Intra_8x8 vertical/horizontal prediction of a lossless block as
/// x264 builds before 151 encoded it: the unfiltered neighbouring row or
/// column, where clause 8.3.2.2 filters them. Blocks whose references
/// are unavailable keep the normative prediction.
fn unfiltered_8x8(
    pic: &Picture,
    plane: usize,
    mb_x: usize,
    mb_y: usize,
    blk: usize,
    mode: u8,
    avail: MbAvailability,
) -> [[u16; 8]; 8] {
    let (bx, by) = (8 * (blk & 1), 8 * (blk >> 1));
    let (x0, y0) = (mb_x * 16 + bx, mb_y * 16 + by);
    let samples = pic.plane(plane);
    let mut out = [[0u16; 8]; 8];
    if mode == 0 && (by > 0 || avail.top) {
        let at = (y0 - 1) * pic.stride + x0;
        for row in out.iter_mut() {
            row.copy_from_slice(&samples[at..at + 8]);
        }
        return out;
    }
    if mode == 1 && (bx > 0 || avail.left) {
        for (y, row) in out.iter_mut().enumerate() {
            row.fill(samples[(y0 + y) * pic.stride + x0 - 1]);
        }
        return out;
    }
    intra::predict_8x8_with_avail(pic, plane, mb_x, mb_y, blk, mode, avail)
}

#[cfg(test)]
mod high_depth_tests {
    use super::*;

    #[test]
    fn qp_delta_range_extends_with_high10_depth() {
        // se(v)=-32 is ue(v)=64: 0000001000001, then trailing bits.
        let data = [0x02, 0x0c];
        let mut high = Front::Cavlc(crate::entropy::CavlcFront::new(&data, 0, 2).unwrap());
        assert_eq!(next_qp(2, &mut high, 12).unwrap(), 34);
        let mut eight = Front::Cavlc(crate::entropy::CavlcFront::new(&data, 0, 2).unwrap());
        assert!(matches!(
            next_qp(2, &mut eight, 0),
            Err(rpv_core::Error::Invalid(_))
        ));
    }

    #[test]
    fn thousands_of_slices_have_linear_boundary_work() {
        let mut seed = crate::tests::test_picture().slices.remove(0);
        let slices: Vec<_> = (0..4096)
            .map(|first| {
                seed.first_mb = first;
                seed.clone()
            })
            .collect();
        SLICE_BOUND_VISITS.with(|n| n.set(0));
        let bounds = slice_bounds(&slices, 4096).unwrap();
        assert_eq!(bounds, (1..=4096).collect::<Vec<_>>());
        assert!(SLICE_BOUND_VISITS.with(|n| n.get()) <= 8192);
    }

    #[test]
    fn chroma_transform_errors_propagate_for_intra_and_inter() {
        let sps = crate::tests::test_sps();
        let pps = crate::tests::test_pps();
        let scaling = Scaling::new(&pps, false);
        let mut residual = Residual::zero();
        residual.chroma_dc[0].coeff[0] = 32767;
        let mut mb = crate::inter::InterMb::new();
        mb.pred_chroma = [[128; 256]; 2];
        let mut pic = Picture::new(&sps);
        assert!(matches!(
            write_inter_chroma(&mut pic, &pps, 0, &mb, 1, Some(&residual), 0, &scaling),
            Err(rpv_core::Error::Invalid(_))
        ));
        assert!(matches!(
            reconstruct_chroma(&mut pic, &pps, 0, 0, 0, 1, &residual, &scaling, 0),
            Err(rpv_core::Error::Invalid(_))
        ));
    }

    #[test]
    fn transform8_context_excludes_neighbours_in_other_slices() {
        let nals =
            rpv_core::bits::nal_units(include_bytes!("../tests/data/hi10-cabac-4x4.h264"), 0)
                .unwrap();
        let nal = nals.iter().find(|n| n[0] & 31 == 7).unwrap();
        let mut sps = rpv_h264::syntax::parse_sps(nal).unwrap();
        sps.width_mbs = 2;
        sps.height_map_units = 2;
        let mut pic = Picture::new(&sps);
        pic.mb[0].slice = 0;
        pic.mb[0].transform8 = true;
        assert_eq!(pic.transform8_context(2, 1), 0);
        assert_eq!(pic.transform8_context(2, 0), 1);
        pic.mb[1].slice = 1;
        pic.mb[1].transform8 = true;
        pic.mb[2].slice = 0;
        pic.mb[2].transform8 = true;
        assert_eq!(pic.transform8_context(3, 1), 1);
    }

    #[test]
    fn intra16x16_chroma_pattern_is_ignored_in_444() {
        // mb_type 7 is Intra_16x16 DC with a chroma pattern of 1; 4:4:4
        // has no chroma pattern (clause 7.4.5) and the oracle decodes the
        // macroblock ignoring that part, as the other planes are coded
        // like luma. CAVLC: mb_qp_delta 0, then a zero coeff_token for
        // the DC block of each plane; no AC without the luma pattern.
        let nals =
            rpv_core::bits::nal_units(include_bytes!("../tests/data/hi10-cabac-4x4.h264"), 0)
                .unwrap();
        let mut sps =
            rpv_h264::syntax::parse_sps(nals.iter().find(|n| n[0] & 31 == 7).unwrap()).unwrap();
        sps.width_mbs = 1;
        sps.height_map_units = 1;
        sps.chroma = 3;
        let pps = crate::tests::test_pps();
        let mut pic = Picture::new(&sps);
        let data = [0b1111_1000u8, 0];
        let mut front = Front::Cavlc(crate::entropy::CavlcFront::new(&data, 0, 2).unwrap());
        let mut qp = 38;
        let mut residual = Residual::zero();
        let mode =
            parse_intra16x16(&mut pic, &mut front, 0, 0, false, &mut qp, 7, &mut residual).unwrap();
        recon_intra16x16(
            &mut pic,
            &pps,
            0,
            &Scaling::new(&pps, true),
            mode,
            &residual,
        )
        .unwrap();
        for plane in [&pic.luma, &pic.cb, &pic.cr] {
            assert!(plane.iter().all(|&v| v == 512));
        }
        assert_eq!(pic.mb[0].cbp >> 4, 0);
    }

    #[test]
    fn pcm10_reads_ten_packed_bits_per_sample_in_both_entropy_modes() {
        let nals =
            rpv_core::bits::nal_units(include_bytes!("../tests/data/hi10-cabac-4x4.h264"), 0)
                .unwrap();
        let nal = nals.iter().find(|n| n[0] & 31 == 7).unwrap();
        let mut sps = rpv_h264::syntax::parse_sps(nal).unwrap();
        sps.width_mbs = 1;
        sps.height_map_units = 1;
        let values: Vec<u16> = (0..384).map(|i| (i * 13 % 1024) as u16).collect();
        let mut packed = vec![0; 480];
        for (i, value) in values.iter().enumerate() {
            for bit in 0..10 {
                packed[(10 * i + bit) / 8] |=
                    (((value >> (9 - bit)) & 1) as u8) << (7 - (10 * i + bit) % 8);
            }
        }
        for cabac in [false, true] {
            let mut pic = Picture::new(&sps);
            let mut data = if cabac { vec![0, 0] } else { vec![] };
            data.extend_from_slice(&packed);
            data.extend_from_slice(&[0x80, 0]);
            let mut front = if cabac {
                Front::Cabac(crate::cabac::Cabac::new(&data, 0, 2, 0, 26, 0))
            } else {
                Front::Cavlc(crate::entropy::CavlcFront::new(&data, 0, 2).unwrap())
            };
            let mut samples = [0; PCM_SAMPLES];
            parse_pcm(&mut pic, &mut front, 0, 0, &mut samples).unwrap();
            recon_pcm(&mut pic, 0, &samples);
            assert_eq!(pic.luma, values[..256], "CABAC={cabac}");
            assert_eq!(pic.cb, values[256..320]);
            assert_eq!(pic.cr, values[320..]);
            assert_eq!(pic.mb[0].qp, 12); // QPY=0, QP'Y=12 for PCM.
        }
    }
}
