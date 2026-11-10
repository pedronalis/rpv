//! The entropy coding layer shared by the slice driver: one trait over
//! CAVLC (clause 9.1/9.2) and CABAC (clause 9.3) so the macroblock layer
//! parses both codings with the same syntax element order, and the
//! frontend enum the slice driver dispatches through.

use crate::cabac::Cabac;
use crate::cavlc::{self, Levels64};
use crate::picture::Picture;
use rpv_core::Result;

/// What the slice driver does at one macroblock position.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// One skipped macroblock (a P_Skip/B_Skip run member).
    Skip,
    /// One macroblock coded in the bitstream.
    Coded,
    /// The slice data ended.
    End,
}

/// Which residual block a `residual_block` call decodes.
#[derive(Clone, Copy)]
pub enum ResKind {
    /// Luma DC block of Intra_16x16.
    LumaDc,
    /// One luma AC block of Intra_16x16.
    LumaAc,
    /// One luma 4x4 block of Intra_4x4 and inter macroblocks.
    Luma4x4,
    /// One chroma DC block.
    ChromaDc,
    /// Eight-coefficient chroma DC of 4:2:2.
    ChromaDc422,
    /// One chroma AC block.
    ChromaAc,
}

/// The coded state of the blocks to the left and above the block being
/// decoded, `None` when the neighbouring macroblock is unavailable:
/// CAVLC reads it as TotalCoeff and CABAC as the coded_block_flag
/// context. `residual_block` interprets the values per coding.
pub struct BlockNb {
    pub left: Option<u8>,
    pub above: Option<u8>,
}

/// The caller's state of the intra 4x4 prediction modes: the entropy
/// layer asks for the predicted mode of block `blk` (which reads the
/// blocks derived before it) and records each derived mode as soon as
/// it is decoded, so both codings see the same derivation order.
pub trait IntraModes {
    fn pred(&self, blk: usize) -> u8;
    fn set(&mut self, blk: usize, mode: u8);
}

/// The syntax elements the macroblock layer reads, in the order both
/// codings share. Implementations carry their own per-slice state: the
/// CAVLC reader with its pending `mb_skip_run`, the CABAC frontend
/// with its engine, contexts and per-slice flags.
pub trait Entropy {
    /// The next macroblock step at `mb`: parses `mb_skip_run`/`
    /// mb_skip_flag` for inter slices (nothing for I slices). CAVLC
    /// ends the slice at the RBSP's end; CABAC ends it through
    /// `end_mb` and refuses to run past `bound`.
    fn next_mb(&mut self, pic: &Picture, mb: usize, bound: usize) -> Result<Step>;
    /// After one decoded macroblock: CABAC reads `end_of_slice_flag`
    /// and returns false to end the slice; CAVLC always continues.
    fn end_mb(&mut self) -> Result<bool>;
    /// I_PCM sample bytes, aligned and read raw; CABAC re-initialises
    /// its engine after them.
    fn pcm(&mut self, out: &mut [u8]) -> Result<()>;
    /// `mb_type` in the CAVLC numbering of Tables 7-11/7-13/7-14,
    /// intra offsets included.
    fn mb_type(&mut self, pic: &Picture, mb: usize) -> Result<u32>;
    /// One `sub_mb_type` of an 8x8 macroblock: the P values 0..=3 or
    /// the B values 0..=12.
    fn sub_mb_type(&mut self) -> Result<u32>;
    /// `ref_idx_lX` of the partition origin at 4x4 luma position
    /// (x, y), with `count` active references.
    fn ref_idx(
        &mut self,
        pic: &Picture,
        mb: usize,
        x: i32,
        y: i32,
        list: usize,
        count: usize,
    ) -> Result<u8>;
    /// `mvd_lX` of the partition origin at 4x4 luma position (x, y).
    fn mvd(&mut self, pic: &Picture, mb: usize, x: i32, y: i32, list: usize) -> Result<[i32; 2]>;
    /// The 16 `prev_intra4x4_pred_mode_flag`/`rem_intra4x4_pred_mode`
    /// pairs, resolved against the predicted mode of each block (which
    /// sees the blocks derived before it) and recorded as they are
    /// derived.
    fn intra4x4_modes(&mut self, modes: &mut dyn IntraModes) -> Result<()>;
    /// `intra_chroma_pred_mode`.
    fn chroma_mode(&mut self, pic: &Picture, mb: usize) -> Result<u8>;
    /// `(CodedBlockPatternLuma, CodedBlockPatternChroma)`; `intra`
    /// selects the intra variant of the CAVLC table.
    fn coded_block_pattern(&mut self, pic: &Picture, mb: usize, intra: bool) -> Result<(u8, u8)>;
    /// `mb_qp_delta`.
    fn mb_qp_delta(&mut self) -> Result<i32>;
    /// A macroblock without residual data (or skipped, or I_PCM): the
    /// CABAC state of the next `mb_qp_delta` context resets.
    fn note_qp_absent(&mut self);
    /// One residual block of kind `kind` with the neighbour states
    /// `nb`; `cur_intra` is the current macroblock's intra flag. `plane`
    /// selects the Cb/Cr categories of 4:4:4 for the luma kinds (0 for
    /// luma and for the 4:2:0/4:2:2 chroma kinds).
    fn residual_block(
        &mut self,
        kind: ResKind,
        plane: usize,
        nb: BlockNb,
        cur_intra: bool,
    ) -> Result<cavlc::Levels>;
    /// `transform_size_8x8_flag`; `nb_8x8` is how many of the left and
    /// top macroblocks used the 8x8 transform (the CABAC context).
    fn transform8_flag(&mut self, nb_8x8: usize) -> Result<bool>;
    /// The four `prev_intra8x8_pred_mode_flag`/`rem_intra8x8_pred_mode`
    /// pairs, resolved against the predicted mode of each 8x8 block
    /// (derived like the 4x4 ones at the block's top-left position) and
    /// recorded as they are derived.
    fn intra8x8_modes(&mut self, modes: &mut dyn IntraModes) -> Result<()>;
    /// One 8x8 luma residual block: CABAC decodes the 64 scan positions
    /// with the 8x8 context maps and one coded_block_flag context
    /// (`block_nb`, the neighbours of the block's top-left 4x4); CAVLC
    /// decodes four 16-coefficient segments, each with the live 4x4
    /// neighbourhood context `seg_ctx(i4)` (the segments decoded
    /// before it count).
    /// `plane` selects the luma, Cb or Cr categories; `coded_flag` is
    /// whether CABAC reads the block's coded_block_flag (4:4:4) instead of
    /// inferring it (clause 7.3.5.3.3).
    fn residual_8x8(
        &mut self,
        plane: usize,
        coded_flag: bool,
        block_nb: BlockNb,
        seg_ctx: &mut dyn FnMut(usize, [u8; 4]) -> BlockNb,
        cur_intra: bool,
    ) -> Result<Levels64>;
}

/// The CAVLC frontend: the bit reader plus the pending `mb_skip_run`
/// and the slice kind, which fixes how the macroblock steps are read.
pub struct CavlcFront<'a> {
    reader: cavlc::Reader<'a>,
    kind: u32,
    /// Macroblocks left in the `mb_skip_run` being consumed.
    pending: u32,
    /// A run was consumed and the coded macroblock of this iteration
    /// is next.
    after_run: bool,
}

impl<'a> CavlcFront<'a> {
    pub fn new(rbsp: &'a [u8], header_bits: usize, kind: u32) -> Result<Self> {
        Ok(Self {
            reader: cavlc::Reader::new(rbsp, header_bits)?,
            kind,
            pending: 0,
            after_run: false,
        })
    }

    /// The reader, for syntax the trait does not cover.
    pub fn reader_mut(&mut self) -> &mut cavlc::Reader<'a> {
        &mut self.reader
    }
}

impl Entropy for CavlcFront<'_> {
    fn next_mb(&mut self, _pic: &Picture, _mb: usize, _bound: usize) -> Result<Step> {
        // The slice_data() loop of clause 7.3.5: a skip run, then one
        // coded macroblock, with more_rbsp_data() checked before each.
        if self.pending > 0 {
            self.pending -= 1;
            return Ok(Step::Skip);
        }
        if self.after_run {
            self.after_run = false;
            return Ok(if self.reader.more() {
                Step::Coded
            } else {
                Step::End
            });
        }
        if self.kind % 5 == 2 {
            // I slices carry no skip runs.
            return Ok(if self.reader.more() {
                Step::Coded
            } else {
                Step::End
            });
        }
        if !self.reader.more() {
            return Ok(Step::End);
        }
        let run = self.reader.ue(1 << 20)?;
        if run > 0 {
            self.pending = run - 1;
            self.after_run = true;
            return Ok(Step::Skip);
        }
        Ok(if self.reader.more() {
            Step::Coded
        } else {
            Step::End
        })
    }

    fn end_mb(&mut self) -> Result<bool> {
        Ok(true)
    }

    fn pcm(&mut self, out: &mut [u8]) -> Result<()> {
        self.reader.byte_align_pcm()?;
        for slot in out.iter_mut() {
            *slot = self.reader.u(8)? as u8;
        }
        Ok(())
    }

    fn mb_type(&mut self, _pic: &Picture, _mb: usize) -> Result<u32> {
        // Table 7-11 caps I at 25; P and B include their intra offsets
        // (30 and 48).
        let max = match self.kind % 5 {
            2 => 25,
            0 => 30,
            _ => 48,
        };
        self.reader.ue(max)
    }

    fn sub_mb_type(&mut self) -> Result<u32> {
        Ok(if self.kind % 5 == 1 {
            self.reader.ue(12)?
        } else {
            self.reader.ue(3)?
        })
    }

    fn ref_idx(
        &mut self,
        _pic: &Picture,
        _mb: usize,
        _x: i32,
        _y: i32,
        _list: usize,
        count: usize,
    ) -> Result<u8> {
        Ok(match count {
            0 | 1 => 0,
            2 => u8::from(!self.reader.flag()?),
            n => self.reader.ue((n - 1) as u32)? as u8,
        })
    }

    fn mvd(
        &mut self,
        _pic: &Picture,
        _mb: usize,
        _x: i32,
        _y: i32,
        _list: usize,
    ) -> Result<[i32; 2]> {
        let x = self.reader.se(-(1 << 15), (1 << 15) - 1)?;
        let y = self.reader.se(-(1 << 15), (1 << 15) - 1)?;
        Ok([x, y])
    }

    fn intra4x4_modes(&mut self, modes: &mut dyn IntraModes) -> Result<()> {
        // The 16 flag/rem pairs come first, then the derivation walks
        // the blocks with the predicted modes of the ones before.
        let mut prev = [false; 16];
        let mut rem = [0u8; 16];
        for blk in 0..16 {
            prev[blk] = self.reader.flag()?;
            if !prev[blk] {
                rem[blk] = self.reader.u(3)? as u8;
            }
        }
        for blk in 0..16 {
            let predicted = modes.pred(blk);
            let mode = if prev[blk] {
                predicted
            } else if rem[blk] < predicted {
                rem[blk]
            } else {
                rem[blk] + 1
            };
            modes.set(blk, mode);
        }
        Ok(())
    }

    fn chroma_mode(&mut self, _pic: &Picture, _mb: usize) -> Result<u8> {
        Ok(self.reader.ue(3)? as u8)
    }

    fn coded_block_pattern(&mut self, pic: &Picture, _mb: usize, intra: bool) -> Result<(u8, u8)> {
        let (luma, chroma) = if pic.chroma444 {
            cavlc::coded_block_pattern_luma_only(self.reader_mut(), intra)?
        } else if intra {
            cavlc::coded_block_pattern(self.reader_mut())?
        } else {
            cavlc::coded_block_pattern_inter(self.reader_mut())?
        };
        Ok((luma, chroma))
    }

    fn mb_qp_delta(&mut self) -> Result<i32> {
        self.reader.se(-32, 31)
    }

    fn note_qp_absent(&mut self) {}

    fn residual_block(
        &mut self,
        kind: ResKind,
        _plane: usize,
        nb: BlockNb,
        _cur_intra: bool,
    ) -> Result<cavlc::Levels> {
        let (max_coeff, chroma_dc) = match kind {
            ResKind::LumaDc => (16, false),
            ResKind::LumaAc => (15, false),
            ResKind::Luma4x4 => (16, false),
            ResKind::ChromaDc => (4, true),
            ResKind::ChromaDc422 => (8, true),
            ResKind::ChromaAc => (15, false),
        };
        cavlc::residual_block(self.reader_mut(), max_coeff, nb.left, nb.above, chroma_dc)
    }

    fn transform8_flag(&mut self, _nb_8x8: usize) -> Result<bool> {
        self.reader.flag()
    }

    fn intra8x8_modes(&mut self, modes: &mut dyn IntraModes) -> Result<()> {
        // Four flag/rem pairs, then the derivation against the predicted
        // mode of each 8x8 block.
        let mut prev = [false; 4];
        let mut rem = [0u8; 4];
        for blk in 0..4 {
            prev[blk] = self.reader.flag()?;
            if !prev[blk] {
                rem[blk] = self.reader.u(3)? as u8;
            }
        }
        for blk in 0..4 {
            let predicted = modes.pred(4 * blk);
            let mode = if prev[blk] {
                predicted
            } else if rem[blk] < predicted {
                rem[blk]
            } else {
                rem[blk] + 1
            };
            modes.set(4 * blk, mode);
        }
        Ok(())
    }

    fn residual_8x8(
        &mut self,
        _plane: usize,
        _coded_flag: bool,
        _block_nb: BlockNb,
        seg_ctx: &mut dyn FnMut(usize, [u8; 4]) -> BlockNb,
        _cur_intra: bool,
    ) -> Result<Levels64> {
        // Four residual_block calls of 16 coefficients each (clause
        // 7.3.5.3.1): segment s covers scan positions 16*s..16*s+16 with
        // the TotalCoeff context of the 4x4 block s, read live so the
        // segments decoded before it count.
        let mut out = Levels64 {
            coeff: [0; 64],
            total: 0,
            seg_totals: [0; 4],
        };
        // Clause 7.3.5.3.1: level8x8[4*i+i4x4] = level4x4[i].
        // These are scan indices, with no extra raster transposition.
        for idx in 0..4 {
            let nb = seg_ctx(idx, out.seg_totals);
            let levels = cavlc::residual_block(self.reader_mut(), 16, nb.left, nb.above, false)?;
            for k in 0..16 {
                out.coeff[4 * k + idx] = levels.coeff[k];
            }
            out.seg_totals[idx] = levels.total;
            out.total += levels.total;
        }
        Ok(out)
    }
}

/// The frontend of one slice: CAVLC or CABAC, dispatched per macroblock
/// syntax element.
pub enum Front<'a> {
    Cavlc(CavlcFront<'a>),
    Cabac(Cabac<'a>),
}

impl Front<'_> {
    pub fn is_cabac(&self) -> bool {
        matches!(self, Self::Cabac(_))
    }
}

impl Entropy for Front<'_> {
    fn next_mb(&mut self, pic: &Picture, mb: usize, bound: usize) -> Result<Step> {
        match self {
            Self::Cavlc(f) => f.next_mb(pic, mb, bound),
            Self::Cabac(f) => f.next_mb(pic, mb, bound),
        }
    }

    fn end_mb(&mut self) -> Result<bool> {
        match self {
            Self::Cavlc(f) => f.end_mb(),
            Self::Cabac(f) => f.end_mb(),
        }
    }

    fn pcm(&mut self, out: &mut [u8]) -> Result<()> {
        match self {
            Self::Cavlc(f) => f.pcm(out),
            Self::Cabac(f) => f.pcm(out),
        }
    }

    fn mb_type(&mut self, pic: &Picture, mb: usize) -> Result<u32> {
        match self {
            Self::Cavlc(f) => f.mb_type(pic, mb),
            Self::Cabac(f) => f.mb_type(pic, mb),
        }
    }

    fn sub_mb_type(&mut self) -> Result<u32> {
        match self {
            Self::Cavlc(f) => f.sub_mb_type(),
            Self::Cabac(f) => f.sub_mb_type(),
        }
    }

    fn ref_idx(
        &mut self,
        pic: &Picture,
        mb: usize,
        x: i32,
        y: i32,
        list: usize,
        count: usize,
    ) -> Result<u8> {
        match self {
            Self::Cavlc(f) => f.ref_idx(pic, mb, x, y, list, count),
            Self::Cabac(f) => f.ref_idx(pic, mb, x, y, list, count),
        }
    }

    fn mvd(&mut self, pic: &Picture, mb: usize, x: i32, y: i32, list: usize) -> Result<[i32; 2]> {
        match self {
            Self::Cavlc(f) => f.mvd(pic, mb, x, y, list),
            Self::Cabac(f) => f.mvd(pic, mb, x, y, list),
        }
    }

    fn intra4x4_modes(&mut self, modes: &mut dyn IntraModes) -> Result<()> {
        match self {
            Self::Cavlc(f) => f.intra4x4_modes(modes),
            Self::Cabac(f) => f.intra4x4_modes(modes),
        }
    }

    fn chroma_mode(&mut self, pic: &Picture, mb: usize) -> Result<u8> {
        match self {
            Self::Cavlc(f) => f.chroma_mode(pic, mb),
            Self::Cabac(f) => f.chroma_mode(pic, mb),
        }
    }

    fn coded_block_pattern(&mut self, pic: &Picture, mb: usize, intra: bool) -> Result<(u8, u8)> {
        match self {
            Self::Cavlc(f) => f.coded_block_pattern(pic, mb, intra),
            Self::Cabac(f) => f.coded_block_pattern(pic, mb, intra),
        }
    }

    fn mb_qp_delta(&mut self) -> Result<i32> {
        match self {
            Self::Cavlc(f) => f.mb_qp_delta(),
            Self::Cabac(f) => f.mb_qp_delta(),
        }
    }

    fn note_qp_absent(&mut self) {
        match self {
            Self::Cavlc(f) => f.note_qp_absent(),
            Self::Cabac(f) => f.note_qp_absent(),
        }
    }

    fn residual_block(
        &mut self,
        kind: ResKind,
        plane: usize,
        nb: BlockNb,
        cur_intra: bool,
    ) -> Result<cavlc::Levels> {
        match self {
            Self::Cavlc(f) => f.residual_block(kind, plane, nb, cur_intra),
            Self::Cabac(f) => f.residual_block(kind, plane, nb, cur_intra),
        }
    }

    fn transform8_flag(&mut self, nb_8x8: usize) -> Result<bool> {
        match self {
            Self::Cavlc(f) => f.transform8_flag(nb_8x8),
            Self::Cabac(f) => f.transform8_flag(nb_8x8),
        }
    }

    fn intra8x8_modes(&mut self, modes: &mut dyn IntraModes) -> Result<()> {
        match self {
            Self::Cavlc(f) => f.intra8x8_modes(modes),
            Self::Cabac(f) => f.intra8x8_modes(modes),
        }
    }

    fn residual_8x8(
        &mut self,
        plane: usize,
        coded_flag: bool,
        block_nb: BlockNb,
        seg_ctx: &mut dyn FnMut(usize, [u8; 4]) -> BlockNb,
        cur_intra: bool,
    ) -> Result<Levels64> {
        match self {
            Self::Cavlc(f) => f.residual_8x8(plane, coded_flag, block_nb, seg_ctx, cur_intra),
            Self::Cabac(f) => f.residual_8x8(plane, coded_flag, block_nb, seg_ctx, cur_intra),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packs a bit string plus the rbsp stop bit into bytes.
    fn pack(bits: &str) -> Vec<u8> {
        let mut acc = 0u128;
        let mut count = 0usize;
        for b in bits.bytes().chain(b"1".iter().copied()) {
            acc = acc << 1 | u32::from(b == b'1') as u128;
            count += 1;
        }
        let total = count.div_ceil(8) * 8;
        acc <<= total - count;
        (0..total)
            .step_by(8)
            .map(|i| (acc >> (total - 8 - i)) as u8)
            .collect()
    }

    fn front(data: &[u8], kind: u32) -> CavlcFront<'_> {
        CavlcFront::new(data, 0, kind).unwrap()
    }

    fn empty_pic() -> Picture {
        use rpv_h264::syntax::Sps;
        let sps = Sps {
            profile: 66,
            constraints: 0,
            level: 10,
            id: 0,
            chroma: 1,
            separate_plane: false,
            depth_luma: 8,
            depth_chroma: 8,
            qp_bypass: false,
            scaling_present: false,
            scaling: rpv_h264::ash::vk::native::StdVideoH264ScalingLists {
                scaling_list_present_mask: 0,
                use_default_scaling_matrix_mask: 0,
                ScalingList4x4: [[16; 16]; 6],
                ScalingList8x8: [[16; 64]; 6],
            },
            log2_frame_num: 4,
            poc_type: 2,
            log2_poc: 4,
            delta_always_zero: false,
            offset_non_ref: 0,
            offset_top_bottom: 0,
            offsets: Vec::new(),
            max_refs: 1,
            gaps_allowed: false,
            width_mbs: 2,
            height_map_units: 2,
            frame_only: true,
            mbaff: false,
            direct_8x8: true,
            crop: [0; 4],
            width: 32,
            height: 32,
            vui: None,
        };
        Picture::new(&sps)
    }

    /// The mb_skip_run machine reproduces the clause 7.3.5 loop: runs
    /// of skips separated by coded macroblocks, ending exactly when
    /// more_rbsp_data() runs out.
    #[test]
    fn cavlc_skip_run_steps_match_the_slice_loop() {
        // One iteration: run=2 (ue "011"), two skipped MBs, one coded
        // macroblock, then the data ends (the trailing "1" is the stop
        // bit).
        let data = pack(concat!(
            "011", // mb_skip_run = 2
            "1",   // coded mb_type ue(0)
        ));
        let mut f = front(&data, 0);
        let pic = empty_pic();
        assert_eq!(f.next_mb(&pic, 0, 4).unwrap(), Step::Skip);
        assert_eq!(f.next_mb(&pic, 1, 4).unwrap(), Step::Skip);
        assert_eq!(f.next_mb(&pic, 2, 4).unwrap(), Step::Coded);
        assert_eq!(f.next_mb(&pic, 3, 4).unwrap(), Step::End);
    }

    /// A zero-length run goes straight to the coded macroblock.
    #[test]
    fn cavlc_zero_run_decodes_one_coded_mb() {
        let data = pack(concat!(
            "1", // mb_skip_run = 0
            "1", // mb_type ue(0)
        ));
        let mut f = front(&data, 0);
        let pic = empty_pic();
        assert_eq!(f.next_mb(&pic, 0, 4).unwrap(), Step::Coded);
        assert_eq!(f.next_mb(&pic, 1, 4).unwrap(), Step::End);
    }
}
