//! CABAC arithmetic decoding for H.264 slices: the decoding engine of
//! clause 9.3.3.2, context initialisation of clause 9.3.4.1 and the
//! macroblock layer syntax elements of clause 9.3.3.1, for progressive
//! 8 or 10 bit 4:2:0 streams, including 8x8 transforms.
//!
//! The engine follows the clause 9.3.3.2 formulation with a 9 bit
//! `codIRange`/`codIOffset` pair and bit-at-a-time renormalisation;
//! context states are stored packed as `pStateIdx << 1 | valMPS`.

use crate::cabac_tables as tables;
use crate::cavlc::{Levels, Levels64};
use crate::entropy::{BlockNb, Entropy, IntraModes, ResKind, Step};
use crate::intra::luma_block_idx;
use crate::picture::Picture;
use rpv_core::{Error, Result};

fn invalid(s: &str) -> Error {
    Error::Invalid(format!("H.264 CABAC: {s}"))
}

/// Input bits the reservoir loads per refill.
const CABAC_BITS: u32 = 16;
/// `codIOffset` sits at this bit of [`Engine::low`].
const OFFSET_SHIFT: u32 = CABAC_BITS + 1;
const RESERVOIR_MASK: u32 = (1 << CABAC_BITS) - 1;

/// Packed context state after an MPS bin, indexed by the packed state
/// `pStateIdx << 1 | valMPS` (Table 9-45 transIdxMPS).
const MPS_NEXT: [u8; 128] = {
    let mut t = [0u8; 128];
    let mut s = 0;
    while s < 128 {
        let state = s >> 1;
        let next = if state >= 62 { state } else { state + 1 };
        t[s] = ((next << 1) | (s & 1)) as u8;
        s += 1;
    }
    t
};

/// Packed context state after an LPS bin (Table 9-45 transIdxLPS);
/// state 0 also flips valMPS.
const LPS_NEXT: [u8; 128] = {
    let mut t = [0u8; 128];
    let mut s = 0;
    while s < 128 {
        let state = s >> 1;
        let mps = if state == 0 { (s & 1) ^ 1 } else { s & 1 };
        t[s] = (((tables::TRANS_LPS[state] as usize) << 1) | mps) as u8;
        s += 1;
    }
    t
};

/// Loads the 16 bits at byte `pos` big endian, zero beyond the end of
/// the RBSP.
#[inline(always)]
fn load16(rbsp: &[u8], pos: usize) -> u32 {
    match rbsp.get(pos..pos + 2) {
        Some(b) => u32::from(u16::from_be_bytes([b[0], b[1]])),
        None => u32::from(rbsp.get(pos).copied().unwrap_or(0)) << 8,
    }
}

/// The arithmetic decoding engine (clause 9.3.3.2) over one slice RBSP.
///
/// `codIOffset` is kept scaled by 2^17 in `low`, with the next unread
/// input bits below it: they sit left aligned from bit 16 down,
/// followed by a marker bit, so the marker's position counts them. A
/// renormalisation shifts `range` and `low` together by the leading
/// zero count of `range`; once the marker reaches bit 16 the reservoir
/// loads 16 more bits under it. Comparing `low` with `range << 17` is
/// the same as comparing `codIOffset` with `codIRange`.
#[derive(Clone, Copy)]
pub struct Engine<'a> {
    rbsp: &'a [u8],
    /// The byte the next refill loads.
    pos: usize,
    range: u32,
    low: u32,
    /// The initial `codIOffset` was 510 or 511, which clause 9.3.1.2
    /// forbids: no bin of such a slice is meaningful.
    corrupt: bool,
}

impl<'a> Engine<'a> {
    /// Initialises the engine at byte `byte` of the RBSP (clause
    /// 9.3.3.2.1): `codIRange` 510 and a 9 bit `codIOffset`.
    pub fn new(rbsp: &'a [u8], byte: usize) -> Self {
        // 16 bits: 9 of offset at bits 17..=25, 7 pending at 10..=16
        // and the marker at bit 9.
        let low = (load16(rbsp, byte) << 10) | (1 << 9);
        Self {
            rbsp,
            pos: byte + 2,
            range: 510,
            low,
            corrupt: (low >> OFFSET_SHIFT) >= 510,
        }
    }

    /// The bit position of the next unread input bit, relative to
    /// `rbsp` (the bits consumed into `codIOffset` so far).
    #[inline(always)]
    fn bit_pos(&self) -> usize {
        self.pos * 8 + self.low.trailing_zeros() as usize - CABAC_BITS as usize
    }

    /// Whether a bin consumed input past the end of the RBSP.
    #[inline(always)]
    fn exhausted(&self) -> bool {
        self.bit_pos() > self.rbsp.len() * 8
    }

    /// Loads 16 input bits under the marker once it reached bit 16 or
    /// above; the new marker sits 16 bits lower.
    #[inline(always)]
    fn refill(&mut self) {
        let marker = self.low.trailing_zeros();
        let bits = load16(self.rbsp, self.pos);
        self.pos += 2;
        // Wrapping only matters for a corrupt slice, whose `low` may
        // have lost its marker; a valid one never wraps.
        self.low = self
            .low
            .wrapping_sub(1u32.wrapping_shl(marker))
            .wrapping_add(bits.wrapping_shl(marker.wrapping_sub(CABAC_BITS - 1)))
            .wrapping_add(1u32.wrapping_shl(marker.wrapping_sub(CABAC_BITS)));
    }

    /// Renormalisation (clause 9.3.3.2.2): scales `range` up to 256 or
    /// more in one shift, moving as many input bits into the offset.
    #[inline(always)]
    fn renormalise(&mut self) {
        let shift = self.range.leading_zeros().saturating_sub(23);
        self.range <<= shift;
        self.low <<= shift;
        if self.low & RESERVOIR_MASK == 0 {
            self.refill();
        }
    }

    /// Decodes one regular bin with the context state at `ctx`
    /// (clause 9.3.3.2.3 DecodeDecision). Returns the bin value.
    #[inline(always)]
    fn decision(&mut self, ctx: &mut u8) -> bool {
        let s = *ctx as usize;
        let r_lps = u32::from(tables::RANGE_LPS[s >> 1][(self.range >> 6) as usize & 3]);
        self.range -= r_lps;
        let scaled = self.range << OFFSET_SHIFT;
        if self.low < scaled {
            *ctx = MPS_NEXT[s];
            if self.range < 256 {
                self.range <<= 1;
                self.low <<= 1;
                if self.low & RESERVOIR_MASK == 0 {
                    self.refill();
                }
            }
            s & 1 == 1
        } else {
            // LPS: the offset moves into the LPS interval, which
            // becomes the new range.
            self.low -= scaled;
            self.range = r_lps;
            *ctx = LPS_NEXT[s];
            self.renormalise();
            s & 1 == 0
        }
    }

    /// Decodes one bypass bin (clause 9.3.3.2.3 DecodeBypass).
    #[inline(always)]
    fn bypass(&mut self) -> bool {
        self.low <<= 1;
        if self.low & RESERVOIR_MASK == 0 {
            self.refill();
        }
        let scaled = self.range << OFFSET_SHIFT;
        if self.low >= scaled {
            self.low -= scaled;
            true
        } else {
            false
        }
    }

    /// Decodes `n` bypass bins (n <= 24) as one MSB-first value: up to
    /// six bins per step take their input bits together and resolve
    /// them by long division against the scaled range.
    #[inline(always)]
    fn bypass_bits(&mut self, mut n: u32) -> u32 {
        let mut value = 0u32;
        while n > 0 {
            // Pending input bits above the marker; at least one.
            let pending = CABAC_BITS.saturating_sub(self.low.trailing_zeros()).max(1);
            let chunk = n.min(pending).min(6);
            self.low <<= chunk;
            let mut i = chunk;
            while i > 0 {
                i -= 1;
                let scaled = self.range << (OFFSET_SHIFT + i);
                value <<= 1;
                if self.low >= scaled {
                    self.low -= scaled;
                    value |= 1;
                }
            }
            if self.low & RESERVOIR_MASK == 0 {
                self.refill();
            }
            n -= chunk;
        }
        value
    }

    /// Decodes a terminate bin (clause 9.3.3.2.4): `true` is the value 1
    /// of `end_of_slice_flag` and of the I_PCM `mb_type` bin.
    fn terminate(&mut self) -> bool {
        self.range -= 2;
        if self.low >= self.range << OFFSET_SHIFT {
            true
        } else {
            if self.range < 256 {
                self.range <<= 1;
                self.low <<= 1;
                if self.low & RESERVOIR_MASK == 0 {
                    self.refill();
                }
            }
            false
        }
    }

    /// Reads `out` raw bytes starting at the next byte boundary and
    /// re-initialises the engine after them (clause 9.3.3.2.1 after an
    /// I_PCM macroblock); the alignment bits in between are skipped.
    fn pcm(&mut self, out: &mut [u8]) -> Result<()> {
        // The engine's consumed bit count rounds up to the next byte
        // boundary: `div_ceil(8)` of the bit position IS that byte
        // index (the pcm_alignment_zero_bits of clause 7.3.5.3).
        let byte = self.bit_pos().div_ceil(8);
        if byte + out.len() > self.rbsp.len() {
            return Err(invalid("I_PCM samples past the slice end"));
        }
        out.copy_from_slice(&self.rbsp[byte..byte + out.len()]);
        *self = Engine::new(self.rbsp, byte + out.len());
        Ok(())
    }

    /// `codIOffset`, for tests.
    #[cfg(test)]
    fn offset(&self) -> u32 {
        self.low >> OFFSET_SHIFT
    }

    /// Replaces `codIOffset`, keeping the pending input bits.
    #[cfg(test)]
    fn set_offset(&mut self, offset: u32) {
        self.low = (offset << OFFSET_SHIFT) | (self.low & ((1 << OFFSET_SHIFT) - 1));
    }
}

/// Today's bit-at-a-time engine, kept as the oracle of the
/// reservoir engine's equivalence test.
#[cfg(test)]
mod oracle {
    use super::{invalid, tables};
    use rpv_core::Result;

    /// The arithmetic decoding engine (clause 9.3.3.2) over one slice RBSP.
    pub struct Engine<'a> {
        pub rbsp: &'a [u8],
        /// Next unread bit, relative to `rbsp`.
        pub bit: usize,
        pub range: u32,
        pub offset: u32,
        pub exhausted: bool,
    }

    impl<'a> Engine<'a> {
        /// Initialises the engine at byte `byte` of the RBSP (clause
        /// 9.3.3.2.1): `codIRange` 510 and a 9 bit `codIOffset`.
        pub fn new(rbsp: &'a [u8], byte: usize) -> Self {
            let mut engine = Self {
                rbsp,
                bit: byte * 8,
                range: 510,
                offset: 0,
                exhausted: false,
            };
            engine.offset = engine.read(9);
            engine
        }

        /// Reads `n` bits, zero beyond the end of the RBSP.
        fn read(&mut self, n: u32) -> u32 {
            let mut value = 0u32;
            for _ in 0..n {
                let byte = match self.rbsp.get(self.bit / 8) {
                    Some(byte) => *byte,
                    None => {
                        self.exhausted = true;
                        0
                    }
                };
                let bit = 7 - (self.bit % 8);
                value = value << 1 | u32::from((byte >> bit) & 1);
                self.bit += 1;
            }
            value
        }

        /// Renormalisation: doubles `codIRange` until it reaches 256,
        /// shifting one input bit into `codIOffset` each time.
        fn renormalise(&mut self) {
            while self.range < 256 {
                self.range <<= 1;
                self.offset = (self.offset << 1) | self.read(1);
            }
        }

        /// Decodes one regular bin with the context state at `ctx`
        /// (clause 9.3.3.2.3 DecodeDecision). Returns the bin value.
        pub fn decision(&mut self, ctx: &mut u8) -> bool {
            let state = (*ctx >> 1) as usize;
            let mps = *ctx & 1 == 1;
            let r_lps = u32::from(tables::RANGE_LPS[state][(self.range >> 6) as usize & 3]);
            self.range -= r_lps;
            let (bin, state) = if self.offset >= self.range {
                // LPS: the offset moves into the LPS interval, which becomes
                // the new range. State 0 also flips valMPS (Table 9-45).
                self.offset -= self.range;
                self.range = r_lps;
                let next = tables::TRANS_LPS[state];
                if state == 0 {
                    *ctx = ((next as usize) << 1 | usize::from(!mps)) as u8;
                    self.renormalise();
                    return !mps;
                }
                (!mps, next as usize)
            } else {
                // MPS: the state successor is s + 1, with state 62 staying
                // at 62 and state 63 at 63 (Table 9-46).
                (mps, if state >= 62 { state } else { state + 1 })
            };
            *ctx = ((state << 1) | usize::from(mps)) as u8;
            self.renormalise();
            bin
        }

        /// Decodes one bypass bin (clause 9.3.3.2.3 DecodeBypass).
        pub fn bypass(&mut self) -> bool {
            self.offset = (self.offset << 1) | self.read(1);
            if self.offset >= self.range {
                self.offset -= self.range;
                true
            } else {
                false
            }
        }

        /// Decodes a terminate bin (clause 9.3.3.2.4): `true` is the value 1
        /// of `end_of_slice_flag` and of the I_PCM `mb_type` bin.
        pub fn terminate(&mut self) -> bool {
            self.range -= 2;
            if self.offset >= self.range {
                true
            } else {
                self.renormalise();
                false
            }
        }

        /// Reads `out` raw bytes starting at the next byte boundary and
        /// re-initialises the engine after them (clause 9.3.3.2.1 after an
        /// I_PCM macroblock); the alignment bits in between are skipped.
        pub fn pcm(&mut self, out: &mut [u8]) -> Result<()> {
            // The engine's consumed bit count rounds up to the next byte
            // boundary: `div_ceil(8)` of the bit position IS that byte
            // index (the pcm_alignment_zero_bits of clause 7.3.5.3).
            let byte = self.bit.div_ceil(8);
            if byte + out.len() > self.rbsp.len() {
                return Err(invalid("I_PCM samples past the slice end"));
            }
            out.copy_from_slice(&self.rbsp[byte..byte + out.len()]);
            *self = Engine::new(self.rbsp, byte + out.len());
            Ok(())
        }
    }
}

/// The residual block categories with their context offsets of Tables
/// 9-30/9-40/9-41: `coded_block_flag` at 85+, `significant_coeff_flag`
/// at 105+, `last_significant_coeff_flag` at 166+ and
/// `coeff_abs_level_minus1` at 227+, all plus a per-category stride.
#[derive(Clone, Copy)]
pub enum BlockCat {
    /// Luma DC of Intra_16x16: 16 coefficients.
    LumaDc,
    /// Luma AC of Intra_16x16: 15 coefficients.
    LumaAc,
    /// Luma of Intra_4x4 and inter macroblocks: 16 coefficients.
    Luma4x4,
    /// Chroma DC of 4:2:0: 4 coefficients.
    ChromaDc,
    ChromaDc422,
    /// Chroma AC: 15 coefficients.
    ChromaAc,
    /// Luma 8x8 transform block: 64 coefficients with their own
    /// significance maps (Tables 9-40/9-41 as the oracle stores them).
    Luma8x8,
}

impl BlockCat {
    /// ctxIdxOffset plus ctxIdxBlockCatOffset per ctxBlockCat 0..=13 for
    /// frame coded blocks (Tables 9-34 and 9-40): 0..=5 luma and 4:2:0/
    /// 4:2:2 chroma, 6..=9 Cb and 10..=13 Cr of 4:4:4.
    const SIG: [usize; 14] = [
        105, 120, 134, 149, 152, 402, 484, 499, 513, 660, 528, 543, 557, 718,
    ];
    const LAST: [usize; 14] = [
        166, 181, 195, 210, 213, 417, 572, 587, 601, 690, 616, 631, 645, 748,
    ];
    const ABS: [usize; 14] = [
        227, 237, 247, 257, 266, 426, 952, 962, 972, 708, 982, 992, 1002, 766,
    ];
    const CBF: [usize; 14] = [
        85, 89, 93, 97, 101, 1012, 460, 464, 468, 1016, 472, 476, 480, 1020,
    ];

    /// ctxBlockCat of Table 9-42; `plane` 1/2 selects the Cb/Cr
    /// categories of the luma kinds with 4:4:4.
    fn index(self, plane: usize) -> usize {
        let plane = plane.min(2);
        match self {
            Self::LumaDc => [0, 6, 10][plane],
            Self::LumaAc => [1, 7, 11][plane],
            Self::Luma4x4 => [2, 8, 12][plane],
            Self::ChromaDc | Self::ChromaDc422 => 3,
            Self::ChromaAc => 4,
            Self::Luma8x8 => [5, 9, 13][plane],
        }
    }

    fn max_coeff(self) -> usize {
        match self {
            Self::ChromaDc => 4,
            Self::ChromaDc422 => 8,
            Self::LumaAc | Self::ChromaAc => 15,
            Self::Luma8x8 => 64,
            _ => 16,
        }
    }
}

/// ctxIdxInc of `significant_coeff_flag` per scan position of an 8x8
/// luma block, progressive (the field variant stays out of scope).
const SIG8: [usize; 63] = [
    0, 1, 2, 3, 4, 5, 5, 4, 4, 3, 3, 4, 4, 4, 5, 5, 4, 4, 4, 4, 3, 3, 6, 7, 7, 7, 8, 9, 10, 9, 8,
    7, 7, 6, 11, 12, 13, 11, 6, 7, 8, 9, 14, 10, 9, 8, 6, 11, 12, 13, 11, 6, 9, 14, 10, 9, 11, 12,
    13, 11, 14, 10, 12,
];

/// ctxIdxInc of `last_significant_coeff_flag` per scan position.
const LAST8: [usize; 63] = [
    0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7, 7, 8, 8, 8,
];

/// ctxIdxInc of the `coeff_abs_level_minus1` bins per decoding node
/// (Table 9-43): the first bin of a level of 1 uses `+1..=4`, the bins
/// of a level above 1 use `+5..=9`.
const ABS_LEVEL1: [usize; 8] = [1, 2, 3, 4, 0, 0, 0, 0];
const ABS_LEVELGT1: [usize; 8] = [5, 5, 5, 5, 6, 7, 8, 9];
/// Node transitions after a level of 1 and of more than 1 (Table 9-43).
const ABS_NEXT1: [usize; 8] = [1, 2, 3, 3, 4, 5, 6, 7];
const ABS_NEXTGT1: [usize; 8] = [4, 4, 4, 4, 5, 6, 7, 7];

/// Initialises the 1024 context states of one slice (clause 9.3.4.1):
/// the (m, n) pairs of Table 9-42 indexed by ctxIdx, with `INIT[0]` for
/// I slices and `INIT[1 + cabac_init_idc]` for P and B slices.
fn init_states(kind: u32, init_idc: u8, qp: i32) -> Box<[u8; 1024]> {
    let qp = qp.clamp(0, 51); // Clause 9.3.4.1 uses clipped SliceQPY.
    let table = if kind % 5 == 2 {
        &tables::INIT[0]
    } else {
        &tables::INIT[1 + init_idc as usize]
    };
    let mut states = Box::new([0u8; 1024]);
    for (ctx, &[m, n]) in states.iter_mut().zip(table.iter()) {
        let pre = ((m as i32 * qp) >> 4) + n as i32;
        let pre = pre.clamp(1, 126);
        if pre <= 63 {
            *ctx = ((63 - pre) << 1) as u8; // state = 63 - pre, MPS = 0
        } else {
            *ctx = (((pre - 64) << 1) | 1) as u8; // state = pre - 64, MPS = 1
        }
    }
    states
}

/// The CABAC frontend of one slice: the engine plus the slice's context
/// states and the state the syntax elements carry across macroblocks
/// (the last `mb_qp_delta` for its context).
pub struct Cabac<'a> {
    engine: Engine<'a>,
    states: Box<[u8; 1024]>,
    kind: u32,
    /// The slice's index in the picture, for the same-slice rule of
    /// every context derivation: the current macroblock's own state is
    /// only written after its context bins.
    slice_idx: u32,
    last_qp_diff: i32,
}

impl<'a> Cabac<'a> {
    /// Builds the frontend for one slice over its RBSP (`header_bits`
    /// is the bit length of the slice header; the engine starts at the
    /// next byte boundary).
    pub fn new(
        rbsp: &'a [u8],
        header_bits: usize,
        kind: u32,
        init_idc: u8,
        qp: i32,
        slice_idx: u32,
    ) -> Self {
        Self {
            engine: Engine::new(rbsp, header_bits.div_ceil(8)),
            states: init_states(kind, init_idc, qp),
            kind,
            slice_idx,
            last_qp_diff: 0,
        }
    }

    /// One regular bin at `ctxIdx`.
    fn bin(&mut self, ctx: usize) -> bool {
        self.engine.decision(&mut self.states[ctx])
    }

    /// The macroblocks to the left and above, available for a context
    /// derivation when inside the picture and in this slice.
    fn neighbours(&self, pic: &Picture, mb: usize) -> (Option<usize>, Option<usize>) {
        let same = |pic: &Picture, n: usize| pic.mb[n].slice == self.slice_idx;
        let left = (!mb.is_multiple_of(pic.width_mbs) && same(pic, mb - 1)).then(|| mb - 1);
        let top =
            (mb >= pic.width_mbs && same(pic, mb - pic.width_mbs)).then(|| mb - pic.width_mbs);
        (left, top)
    }

    /// `mb_type` of an intra macroblock of an I, P or B slice
    /// (Tables 9-34/9-25/9-26): 0 is Intra_4x4 and 25 is I_PCM; the
    /// context base is 3 for I slices and 17/32 inside P and B slices.
    fn intra_mb_type(&mut self, base: usize, i_slice: bool, pic: &Picture, mb: usize) -> u32 {
        let mut base = base;
        if i_slice {
            // ctxIdxInc from the left and top macroblocks being
            // Intra_16x16 (or I_PCM); the remaining bins shift by 2.
            let (left, top) = self.neighbours(pic, mb);
            let intra16 =
                |n: Option<usize>| n.is_some_and(|n| pic.mb[n].intra && !pic.mb[n].intra4x4);
            let ctx = usize::from(intra16(left)) + usize::from(intra16(top));
            if !self.engine.decision(&mut self.states[base + ctx]) {
                return 0; // Intra_4x4
            }
            base += 2;
        } else if !self.engine.decision(&mut self.states[base]) {
            return 0; // Intra_4x4
        }
        // The second bin is a terminate bin: 1 selects I_PCM.
        if self.engine.terminate() {
            return 25;
        }
        let mut mb_type = 1; // Intra_16x16
        if self.engine.decision(&mut self.states[base + 1]) {
            mb_type += 12; // CodedBlockPatternLuma
        }
        if self.engine.decision(&mut self.states[base + 2]) {
            // CodedBlockPatternChroma: 1 (DC) or 2 (DC and AC).
            mb_type += 4 + 4 * u32::from(
                self.engine
                    .decision(&mut self.states[base + 2 + i_slice as usize]),
            );
        }
        mb_type += 2 * u32::from(
            self.engine
                .decision(&mut self.states[base + 3 + i_slice as usize]),
        );
        mb_type += u32::from(
            self.engine
                .decision(&mut self.states[base + 3 + 2 * i_slice as usize]),
        );
        mb_type
    }

    /// The ctxIdxInc of `ref_idx_lX`: whether the 4x4 block at (x, y)
    /// references a picture other than index zero, direct blocks
    /// excluded (clause 9.3.3.1.2).
    fn ref_nb(&self, pic: &Picture, mb: usize, x: i32, y: i32, list: usize) -> usize {
        let width_mbs = pic.width_mbs as i32;
        let (tx, ty) = (
            (mb as i32 % width_mbs) + (x >> 4),
            (mb as i32 / width_mbs) + (y >> 4),
        );
        if tx < 0 || tx >= width_mbs || ty < 0 || ty >= pic.height_mbs as i32 {
            return 0;
        }
        let target = (ty * width_mbs + tx) as usize;
        if pic.mb[target].slice != self.slice_idx {
            return 0;
        }
        let m = &pic.motion[target * 16 + luma_block_idx((x & 15) as usize, (y & 15) as usize)];
        usize::from(m.written && m.pred[list] && !m.direct && m.refidx[list] > 0)
    }

    /// The ctxIdxInc of `mvd_lX` for one component: the summed decoded
    /// magnitudes of the 4x4 blocks to the left and above (clause
    /// 9.3.3.1.2), zero for unavailable neighbours.
    fn mvd_neighbour(
        &self,
        pic: &Picture,
        mb: usize,
        x: i32,
        y: i32,
        list: usize,
        comp: usize,
    ) -> usize {
        let width_mbs = pic.width_mbs as i32;
        let (tx, ty) = (
            (mb as i32 % width_mbs) + (x >> 4),
            (mb as i32 / width_mbs) + (y >> 4),
        );
        if tx < 0 || tx >= width_mbs || ty < 0 || ty >= pic.height_mbs as i32 {
            return 0;
        }
        let target = (ty * width_mbs + tx) as usize;
        if pic.mb[target].slice != self.slice_idx {
            return 0;
        }
        let block = target * 16 + luma_block_idx((x & 15) as usize, (y & 15) as usize);
        pic.mvd[block][list][comp] as usize
    }
}

impl Entropy for Cabac<'_> {
    fn next_mb(&mut self, pic: &Picture, mb: usize, bound: usize) -> Result<Step> {
        if self.engine.exhausted() {
            return Err(invalid("truncated arithmetic payload"));
        }
        if self.engine.corrupt {
            return Err(invalid("initial codIOffset 510 or 511"));
        }
        if mb >= bound {
            return Err(invalid(
                "missing end_of_slice_flag before picture/slice edge",
            ));
        }
        if self.kind % 5 == 2 {
            return Ok(Step::Coded);
        }
        // mb_skip_flag: ctxIdx 11..13 for P slices and 24..26 for B
        // slices, ctxIdxInc the SUM of the left and top macroblocks being
        // available and not skipped (Table 9-12; both add 1, no 2* weight).
        let (left, top) = self.neighbours(pic, mb);
        let not_skip = |n: Option<usize>| n.is_some_and(|n| !pic.mb[n].skip);
        let mut ctx = usize::from(not_skip(left)) + usize::from(not_skip(top));
        if self.kind % 5 == 1 {
            ctx += 13;
        }
        if self.bin(11 + ctx) {
            Ok(Step::Skip)
        } else {
            Ok(Step::Coded)
        }
    }

    fn end_mb(&mut self) -> Result<bool> {
        // end_of_slice_flag: a terminate bin, value 1 ends the slice.
        let ended = self.engine.terminate();
        if self.engine.exhausted() {
            return Err(invalid("truncated arithmetic payload"));
        }
        Ok(!ended)
    }

    fn pcm(&mut self, out: &mut [u8]) -> Result<()> {
        self.engine.pcm(out)
    }

    fn mb_type(&mut self, pic: &Picture, mb: usize) -> Result<u32> {
        Ok(match self.kind % 5 {
            2 => self.intra_mb_type(3, true, pic, mb),
            0 => {
                // P slices: inter types first (Table 9-25), then the
                // intra range at the CAVLC offset 5.
                if !self.bin(14) {
                    if !self.bin(15) {
                        3 * u32::from(self.bin(16)) // P_L0_16x16, P_8x8
                    } else {
                        2 - u32::from(self.bin(17)) // P_L0_8x16, P_L0_16x8
                    }
                } else {
                    5 + self.intra_mb_type(17, false, pic, mb)
                }
            }
            _ => {
                // B slices (Table 9-26): ctxIdxInc from the left and
                // top macroblocks not predicting B_Direct_16x16.
                let (left, top) = self.neighbours(pic, mb);
                let not_direct = |n: Option<usize>| n.is_some_and(|n| !pic.mb[n].direct16);
                let ctx = usize::from(not_direct(left)) + usize::from(not_direct(top));
                if !self.bin(27 + ctx) {
                    0 // B_Direct_16x16
                } else if !self.bin(30) {
                    1 + u32::from(self.bin(32)) // B_L0/B_L1_16x16
                } else {
                    let mut bits = u32::from(self.bin(31)) << 3;
                    bits |= u32::from(self.bin(32)) << 2;
                    bits |= u32::from(self.bin(32)) << 1;
                    bits |= u32::from(self.bin(32));
                    if bits < 8 {
                        bits + 3 // B_Bi_16x16 .. B_L1_L0_16x8
                    } else if bits == 13 {
                        23 + self.intra_mb_type(32, false, pic, mb)
                    } else if bits == 14 {
                        11 // B_L1_L0_8x16
                    } else if bits == 15 {
                        22 // B_8x8
                    } else {
                        bits = bits * 2 + u32::from(self.bin(32));
                        bits - 4 // B_Bi_16x8 .. B_Bi_Bi_8x16
                    }
                }
            }
        })
    }

    fn sub_mb_type(&mut self) -> Result<u32> {
        Ok(if self.kind % 5 == 1 {
            // Table 9-36: the B values 0..=12 of Table 7-17.
            if !self.bin(36) {
                0 // B_Direct_8x8
            } else if !self.bin(37) {
                1 + u32::from(self.bin(39)) // B_L0_8x8, B_L1_8x8
            } else {
                let mut sub = 3;
                if self.bin(38) {
                    if self.bin(39) {
                        return Ok(11 + u32::from(self.bin(39)));
                    }
                    sub += 4;
                }
                sub + 2 * u32::from(self.bin(39)) + u32::from(self.bin(39))
            }
        } else {
            // Table 9-37: the P values 0..=3 of Table 7-15.
            if self.bin(21) {
                0 // 8x8
            } else if !self.bin(22) {
                1 // 8x4
            } else if self.bin(23) {
                2 // 4x8
            } else {
                3 // 4x4
            }
        })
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
        if count <= 1 {
            return Ok(0);
        }
        // Unary bins at ctxIdx 54.., ctxIdxInc from the left and top
        // 4x4 blocks referencing a picture other than index zero;
        // blocks derived by B_Direct never contribute.
        let mut ctx =
            self.ref_nb(pic, mb, x - 4, y, list) + 2 * self.ref_nb(pic, mb, x, y - 4, list);
        let mut refidx = 0u8;
        while self.bin(54 + ctx) {
            refidx += 1;
            ctx = (ctx >> 2) + 4;
            if refidx >= 32 {
                return Err(invalid("ref_idx out of range"));
            }
        }
        Ok(refidx)
    }

    fn mvd(&mut self, pic: &Picture, mb: usize, x: i32, y: i32, list: usize) -> Result<[i32; 2]> {
        let mut mvd = [0i32; 2];
        #[allow(clippy::needless_range_loop)]
        for comp in 0..2 {
            let amvd = self.mvd_neighbour(pic, mb, x - 4, y, list, comp)
                + self.mvd_neighbour(pic, mb, x, y - 4, list, comp);
            // Component x uses ctxIdx 40..46 and y 47..53: the first bin
            // at +2 - (amvd < 3) - (amvd < 33), the next three at +3..6
            // and the rest at +6 (clause 9.3.3.1.2).
            let base = 40 + comp * 7;
            if !self.bin(base + 2 - usize::from(amvd < 3) - usize::from(amvd < 33)) {
                continue;
            }
            let mut value = 1i32;
            let mut ctx = base + 3;
            while value < 9 && self.bin(ctx) {
                if value < 4 {
                    ctx += 1;
                }
                value += 1;
            }
            if value >= 9 {
                // UEG0 escape: a unary bypass prefix grows the value by
                // 2^k per bin, then k bypass bits refine it.
                let mut k = 3;
                while self.engine.bypass() {
                    value += 1 << k;
                    k += 1;
                    if k > 24 {
                        return Err(invalid("mvd overflow"));
                    }
                }
                while k > 0 {
                    k -= 1;
                    value += i32::from(self.engine.bypass()) << k;
                }
            }
            // The sign bin carries the sign: 1 is negative.
            mvd[comp] = if self.engine.bypass() { -value } else { value };
        }
        Ok(mvd)
    }

    fn intra4x4_modes(&mut self, modes: &mut dyn IntraModes) -> Result<()> {
        for blk in 0..16usize {
            // prev_intra4x4_pred_mode_flag (ctxIdx 68), then the 3 bit
            // rem_intra4x4_pred_mode at ctxIdx 69; the derived mode is
            // recorded before the next block's prediction reads it.
            let predicted = modes.pred(blk);
            let mode = if self.bin(68) {
                predicted
            } else {
                let mut rem = u8::from(self.bin(69));
                rem |= u8::from(self.bin(69)) << 1;
                rem |= u8::from(self.bin(69)) << 2;
                if rem < predicted { rem } else { rem + 1 }
            };
            modes.set(blk, mode);
        }
        Ok(())
    }

    fn chroma_mode(&mut self, pic: &Picture, mb: usize) -> Result<u8> {
        // intra_chroma_pred_mode: ctxIdxInc is the sum of the left and
        // top macroblocks having a non-DC chroma mode (Table 9-11), the
        // remaining bins at 67.
        let (left, top) = self.neighbours(pic, mb);
        let chroma = |n: Option<usize>| n.is_some_and(|n| pic.mb[n].chroma_mode != 0);
        let ctx = usize::from(chroma(left)) + usize::from(chroma(top));
        if !self.bin(64 + ctx) {
            return Ok(0);
        }
        if !self.bin(67) {
            return Ok(1);
        }
        // The third bin separates mode 2 (bin 0) from mode 3 (bin 1).
        Ok(2 + u8::from(self.bin(67)))
    }

    fn coded_block_pattern(&mut self, pic: &Picture, mb: usize, intra: bool) -> Result<(u8, u8)> {
        let (left, top) = self.neighbours(pic, mb);
        // Unavailable neighbours carry every luma quadrant coded (no
        // ctxIdxInc) and no chroma pattern (Table 9-39's inference).
        let cbp = |n: Option<usize>| n.map_or(0x0f, |n| pic.mb[n].cbp);
        let (a, b) = (cbp(left), cbp(top));
        // Luma: the four bins decode the quadrants, each ctxIdxInc from
        // the not-coded state of the neighbour quadrant and of the
        // quadrants decoded before (ctxIdx 73..76).
        let mut cbp_luma = 0u8;
        let bit = |front: &mut Self, ctx: usize| u8::from(front.bin(73 + ctx));
        cbp_luma |= bit(
            self,
            usize::from(a & 0x02 == 0) + 2 * usize::from(b & 0x04 == 0),
        );
        cbp_luma |= bit(
            self,
            usize::from(cbp_luma & 0x01 == 0) + 2 * usize::from(b & 0x08 == 0),
        ) << 1;
        cbp_luma |= bit(
            self,
            usize::from(a & 0x08 == 0) + 2 * usize::from(cbp_luma & 0x01 == 0),
        ) << 2;
        cbp_luma |= bit(
            self,
            usize::from(cbp_luma & 0x04 == 0) + 2 * usize::from(cbp_luma & 0x02 == 0),
        ) << 3;
        if pic.chroma444 {
            // ChromaArrayType 3 has no suffix bins (clause 9.3.2.6).
            return Ok((cbp_luma, 0));
        }
        // Chroma: ctxIdx 77..80 for the first bin and 81..84 for the
        // second (the value 2 against 1).
        let (ca, cb) = ((a >> 4) & 3, (b >> 4) & 3);
        let ctx = usize::from(ca > 0) + 2 * usize::from(cb > 0);
        if !self.bin(77 + ctx) {
            let _ = intra;
            return Ok((cbp_luma, 0));
        }
        let ctx = 4 + usize::from(ca == 2) + 2 * usize::from(cb == 2);
        Ok((cbp_luma, 1 + u8::from(self.bin(77 + ctx))))
    }

    fn mb_qp_delta(&mut self) -> Result<i32> {
        // Unary bins at ctxIdx 60..63; the first bin's ctxIdxInc is the
        // last macroblock's delta being nonzero.
        if !self.bin(60 + usize::from(self.last_qp_diff != 0)) {
            self.last_qp_diff = 0;
            return Ok(0);
        }
        let mut value = 1i32;
        let mut ctx = 2;
        while self.bin(60 + ctx) {
            ctx = 3;
            value += 1;
            if value > 102 {
                return Err(invalid("mb_qp_delta out of range"));
            }
        }
        let delta = if value & 1 == 1 {
            (value + 1) >> 1
        } else {
            -((value + 1) >> 1)
        };
        self.last_qp_diff = delta;
        Ok(delta)
    }

    fn note_qp_absent(&mut self) {
        // A macroblock without mb_qp_delta resets the context state the
        // next macroblock's delta starts from (clause 9.3.3.1.2).
        self.last_qp_diff = 0;
    }

    fn transform8_flag(&mut self, nb_8x8: usize) -> Result<bool> {
        // ctxIdx 399 + the left and top macroblocks' transform sizes
        // (clause 9.3.3.1.3).
        Ok(self.bin(399 + nb_8x8))
    }

    fn intra8x8_modes(&mut self, modes: &mut dyn IntraModes) -> Result<()> {
        // The same 68/69 contexts as the 4x4 modes, one pair per 8x8
        // block, predicted like the 4x4 block at its top-left position.
        for blk in 0..4usize {
            let predicted = modes.pred(4 * blk);
            let mode = if self.bin(68) {
                predicted
            } else {
                let mut rem = u8::from(self.bin(69));
                rem |= u8::from(self.bin(69)) << 1;
                rem |= u8::from(self.bin(69)) << 2;
                if rem < predicted { rem } else { rem + 1 }
            };
            modes.set(4 * blk, mode);
        }
        Ok(())
    }

    fn residual_8x8(
        &mut self,
        plane: usize,
        coded_flag: bool,
        block_nb: BlockNb,
        _seg_ctx: &mut dyn FnMut(usize, [u8; 4]) -> BlockNb,
        cur_intra: bool,
    ) -> Result<Levels64> {
        let index = BlockCat::Luma8x8.index(plane);
        let mut out = Levels64 {
            coeff: [0; 64],
            total: 0,
            seg_totals: [0; 4],
        };
        // The engine lives in a local for the whole block so its state
        // stays in registers across the bins.
        let mut e = self.engine;
        let states = &mut *self.states;
        // Clause 7.3.5.3.3: for 64 coefficients and ChromaArrayType != 3,
        // coded_block_flag is absent and inferred to be 1. Reading it
        // would consume the first significance bin and desynchronise CABAC.
        // 4:4:4 reads it with the ctxBlockCat 5/9/13 contexts at 1012.
        if coded_flag {
            let coded = |nb: Option<u8>| nb.map_or(usize::from(cur_intra), |v| usize::from(v > 0));
            let ctx = BlockCat::CBF[index] + coded(block_nb.left) + 2 * coded(block_nb.above);
            if !e.decision(&mut states[ctx]) {
                self.engine = e;
                return Ok(out);
            }
        }
        // Significance map over the 64 scan positions with the 8x8
        // context increments (clause 9.3.3.3.2, the 8x8 variant), then
        // the levels with the luma 8x8 abs context base.
        let (sig, last) = (BlockCat::SIG[index], BlockCat::LAST[index]);
        let count = decode_levels::<64>(
            &mut e,
            states,
            |pos| sig + SIG8[pos],
            |pos| last + LAST8[pos],
            BlockCat::ABS[index],
            9,
            &mut out.coeff,
        );
        self.engine = e;
        out.total = count? as u8;
        out.seg_totals = [out.total; 4];
        Ok(out)
    }

    fn residual_block(
        &mut self,
        kind: ResKind,
        plane: usize,
        nb: BlockNb,
        cur_intra: bool,
    ) -> Result<Levels> {
        let cat = match kind {
            ResKind::LumaDc => BlockCat::LumaDc,
            ResKind::LumaAc => BlockCat::LumaAc,
            ResKind::Luma4x4 => BlockCat::Luma4x4,
            ResKind::ChromaDc => BlockCat::ChromaDc,
            ResKind::ChromaDc422 => BlockCat::ChromaDc422,
            ResKind::ChromaAc => BlockCat::ChromaAc,
        };
        let index = cat.index(plane);
        let mut e = self.engine;
        let states = &mut *self.states;
        // coded_block_flag: ctxIdxInc from the neighbours' coded blocks;
        // an unavailable neighbour contributes 1 for an intra macroblock
        // and 0 for an inter macroblock.
        let coded = |nb: Option<u8>| nb.map_or(usize::from(cur_intra), |v| usize::from(v > 0));
        let mut out = Levels::zero();
        if !e.decision(&mut states[BlockCat::CBF[index] + coded(nb.left) + 2 * coded(nb.above)]) {
            self.engine = e;
            return Ok(out);
        }
        // Significance map over the scan positions: the significant and
        // last-significant bins run to max_coeff - 2; when they run out,
        // the last position of the block is implicitly significant.
        // Chroma DC (ctxBlockCat 3) shares its significance contexts
        // per quarter of the block and caps the level contexts at +8.
        let (sig, last, abs) = (
            BlockCat::SIG[index],
            BlockCat::LAST[index],
            BlockCat::ABS[index],
        );
        let coeff = &mut out.coeff[..cat.max_coeff()];
        let count = match cat {
            BlockCat::ChromaDc => decode_levels::<4>(
                &mut e,
                states,
                |pos| sig + pos.min(2),
                |pos| last + pos.min(2),
                abs,
                8,
                coeff,
            ),
            BlockCat::ChromaDc422 => decode_levels::<8>(
                &mut e,
                states,
                |pos| sig + (pos / 2).min(2),
                |pos| last + (pos / 2).min(2),
                abs,
                8,
                coeff,
            ),
            _ => decode_levels::<16>(
                &mut e,
                states,
                |pos| sig + pos,
                |pos| last + pos,
                abs,
                9,
                coeff,
            ),
        };
        self.engine = e;
        out.total = count? as u8;
        Ok(out)
    }
}

/// Decodes the significance map, then the levels and signs from the last
/// significant position down, of one block of `coeff.len()` coefficients
/// (at most `N`), writing each level straight into `coeff`. `sig_ctx` and
/// `last_ctx` give the ctxIdx of a scan position; the
/// `coeff_abs_level_minus1` context node tracks the levels decoded so
/// far (Table 9-43), its greater-than-one increment capped at `gt1_cap`.
/// Returns the significant coefficient count.
#[inline(always)]
fn decode_levels<const N: usize>(
    e: &mut Engine<'_>,
    states: &mut [u8; 1024],
    sig_ctx: impl Fn(usize) -> usize,
    last_ctx: impl Fn(usize) -> usize,
    abs: usize,
    gt1_cap: usize,
    coeff: &mut [i32],
) -> Result<usize> {
    let max = coeff.len();
    let mut positions = [0u8; N];
    let mut count = 0usize;
    let mut pos = 0usize;
    loop {
        if pos == max - 1 {
            // The last position is implicitly significant.
            positions[count] = pos as u8;
            count += 1;
            break;
        }
        if e.decision(&mut states[sig_ctx(pos)]) {
            positions[count] = pos as u8;
            count += 1;
            if e.decision(&mut states[last_ctx(pos)]) {
                break;
            }
        }
        pos += 1;
    }
    let mut node = 0usize;
    for &pos in positions[..count].iter().rev() {
        let level = if !e.decision(&mut states[abs + ABS_LEVEL1[node]]) {
            node = ABS_NEXT1[node];
            1i32
        } else {
            let ctx = &mut states[abs + ABS_LEVELGT1[node].min(gt1_cap)];
            node = ABS_NEXTGT1[node];
            let mut value = 2i32;
            while value < 15 && e.decision(ctx) {
                value += 1;
            }
            if value >= 15 {
                // UEG0 escape: a unary bypass prefix, then the
                // exponent's bits in one batch.
                let mut k = 0u32;
                while e.bypass() {
                    k += 1;
                    if k > 23 {
                        return Err(invalid("coeff_abs_level_minus1 overflow"));
                    }
                }
                value = ((1i32 << k) | e.bypass_bits(k) as i32) + 14;
            }
            value
        };
        // The sign bin: 1 is negative.
        let level = if e.bypass() { -level } else { level };
        if !(-131072..=131071).contains(&level) {
            return Err(invalid("coefficient level out of spec range"));
        }
        coeff[pos as usize] = level;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Clause 7.3.5.3.3: maxNumCoeff=64 and ChromaArrayType=1
    // infer coded_block_flag=1 without consuming a bin. Arrange the
    // arithmetic state to code one positive unit coefficient at scan 0.
    #[test]
    fn luma8x8_infers_coded_block_flag_for_420() {
        let rbsp = [0; 16];
        let mut cabac = Cabac::new(&rbsp, 0, 2, 0, 26, 0);
        cabac.states.fill(126); // Certain MPS=0, including unused CBF.
        cabac.states[402] = 127; // significant_coeff_flag[0]=1.
        cabac.states[417] = 127; // last_significant_coeff_flag[0]=1.
        let before_cbf = cabac.states[1012..1016].to_vec();
        let result = cabac
            .residual_8x8(
                0,
                false,
                BlockNb {
                    left: None,
                    above: None,
                },
                &mut |_, _| BlockNb {
                    left: None,
                    above: None,
                },
                true,
            )
            .unwrap();
        assert_eq!(result.total, 1);
        assert_eq!(result.coeff[0], 1);
        assert!(result.coeff[1..].iter().all(|v| *v == 0));
        assert_eq!(&cabac.states[1012..1016], before_cbf);
    }

    fn small_picture() -> Picture {
        let nals =
            rpv_core::bits::nal_units(include_bytes!("../tests/data/synth-high8-cabac.h264"), 0)
                .unwrap();
        let nal = nals.iter().find(|n| n[0] & 31 == 7).unwrap();
        Picture::new(&rpv_h264::syntax::parse_sps(nal).unwrap())
    }

    #[test]
    fn truncated_initial_cabac_payload_is_not_synthesized_as_skip() {
        let pic = small_picture();
        let mut front = Cabac::new(&[], 0, 0, 0, 26, 0);
        assert!(matches!(
            front.next_mb(&pic, 0, pic.mb.len()),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn cabac_picture_edge_requires_end_of_slice_flag() {
        let pic = small_picture();
        let data = [0; 16];
        let mut front = Cabac::new(&data, 0, 0, 0, 26, 0);
        assert!(matches!(
            front.next_mb(&pic, pic.mb.len(), pic.mb.len()),
            Err(Error::Invalid(_))
        ));
    }

    /// Packs a bit string into bytes, MSB first.
    fn pack(bits: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut acc = 0u8;
        let mut n = 0;
        for b in bits.bytes() {
            acc = acc << 1 | u8::from(b == b'1');
            n += 1;
            if n == 8 {
                out.push(acc);
                acc = 0;
                n = 0;
            }
        }
        if n > 0 {
            out.push(acc << (8 - n));
        }
        out
    }

    /// The engine's exact arithmetic on one decision of each kind: with
    /// pStateIdx 63 the LPS range is 2, so the initial offset 510 (all
    /// nine header bits one) decodes the LPS, leaving range 2 which
    /// renormalises to 256 with seven offset bits.
    #[test]
    fn engine_decodes_a_fixed_bin_stream() {
        let data = pack("11111111 01000000");
        let mut engine = Engine::new(&data, 0);
        let mut ctx = (63u8 << 1) | 1; // state 63, MPS 1
        assert_eq!(engine.range, 510);
        assert_eq!(engine.offset(), 0b111111110);
        assert!(!engine.decision(&mut ctx));
        assert_eq!(engine.range, 256);
        // State 63 transitions to 63 on the LPS path; only state 0
        // flips valMPS, so it stays 1 here (Table 9-45).
        assert_eq!(ctx >> 1, 63);
        assert_eq!(ctx & 1, 1);
        // Renormalisation consumed seven input bits: 9 + 7 = 16.
        assert_eq!(engine.bit_pos(), 16);
    }

    /// A bypass bin consumes exactly one input bit.
    #[test]
    fn bypass_consumes_one_bit_per_bin() {
        let data = pack("10000000 00000000");
        let mut engine = Engine::new(&data, 0);
        engine.range = 256;
        engine.set_offset(0);
        assert!(!engine.bypass());
        assert!(!engine.bypass());
        assert_eq!(engine.bit_pos(), 9 + 2);
    }

    /// A terminate bin with offset inside the MPS interval decodes 0
    /// and renormalises; the same engine then decodes 1 when the
    /// offset sits above the reduced range.
    #[test]
    fn terminate_marks_the_slice_end() {
        let data = pack("00000000 00000000");
        let mut engine = Engine::new(&data, 0);
        engine.range = 256;
        engine.set_offset(100);
        // range 254 renormalises with one shift to 508.
        assert!(!engine.terminate());
        assert_eq!(engine.range, 508);
        // 507 sits above range 508 - 2: the terminate bin is 1.
        engine.set_offset(507);
        assert!(engine.terminate());
    }

    /// Context initialisation (clause 9.3.4.1): I-slice ctxIdx 60 has
    /// (m, n) = (0, 41), constant across QPs; P-slice ctxIdx 0 with
    /// init_idc 0 has (20, -15), preCtxState 17 at QP 26.
    #[test]
    fn context_init_follows_the_spec_formula() {
        let states = init_states(2, 0, 26);
        assert_eq!(states[60], (63 - 41) << 1);
        let pb = init_states(0, 0, 26);
        assert_eq!(pb[0], (63 - 17) << 1);
        // mb_skip_flag of P slices: ctxIdx 11 has (m, n) = (23, 33),
        // (22, 25) and (29, 16) per init_idc, giving preCtxState 70 (the
        // MPS side of the formula), 60 and 63 at QP 26.
        assert_eq!(init_states(0, 0, 26)[11], ((70 - 64) << 1) | 1);
        assert_eq!(init_states(0, 1, 26)[11], (63 - 60) << 1);
        assert_eq!(init_states(0, 2, 26)[11], (63 - 63) << 1);
    }

    /// The I_PCM sample bytes start at the byte the decoding engine's
    /// consumed bit count rounds up to (the pcm_alignment_zero_bits of
    /// clause 7.3.5.3), and the engine re-initialises at the byte after
    /// them (clause 9.3.3.2.1). A past version divided the bit count by
    /// 8 twice and read the samples from byte 0 of the slice data,
    /// desynchronising every macroblock after the first I_PCM one
    /// (task 421: CAPCM1_Sand_E, CAPCMNL1_Sand_E, CAPM3_Sony_D).
    #[test]
    fn pcm_samples_start_at_the_aligned_byte() {
        let data = [
            0b11111111, 0b01000000, // the engine offset that selects the LPS
            0b11111111, 0b00101111, 0b10101010, 0b11001100, // I_PCM samples
            0b01010101, 0b00110111, // the re-initialisation offset bits
        ];
        // One LPS decision at pStateIdx 63 consumes the 9 initialising
        // bits plus 7 renormalisation bits: 16 bits, byte aligned at 2.
        let mut engine = Engine::new(&data, 0);
        assert_eq!(engine.offset(), 0b111111110);
        let mut ctx = (63u8 << 1) | 1;
        engine.decision(&mut ctx);
        assert_eq!(engine.bit_pos(), 16);
        let mut samples = [0u8; 4];
        engine.pcm(&mut samples).unwrap();
        assert_eq!(samples, [0b11111111, 0b00101111, 0b10101010, 0b11001100]);
        // Re-initialised at byte 2 + 4: a fresh range and the 9 bit
        // offset of byte 6 onward (01010101 0 = 170).
        assert_eq!(engine.range, 510);
        assert_eq!(engine.offset(), 0b010101010);

        // Without any bin the engine sits at bit 9: the alignment
        // rounds UP to byte 2, not down to byte 1.
        let mut engine = Engine::new(&data, 0);
        let mut samples = [0u8; 4];
        engine.pcm(&mut samples).unwrap();
        assert_eq!(samples, [0b11111111, 0b00101111, 0b10101010, 0b11001100]);
        assert_eq!(engine.offset(), 0b010101010);
    }

    /// xorshift64*: a fixed-seed generator for the equivalence test.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// The reservoir engine decodes the same bins, leaves the same
    /// context states, range, offset and bit position as the bit-at-a-time
    /// oracle after every call: random streams (empty, short and long, so
    /// most runs read far past the end), random mixes of decision, bypass
    /// and terminate bins and of bypass batches over random context states, I_PCM
    /// re-initialisation after a terminate bin of 1, and the exhausted flag.
    #[test]
    fn reservoir_engine_matches_bit_serial_oracle() {
        const CASES: usize = 20_000;
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let (mut bins, mut corrupt) = (0usize, 0usize);
        for case in 0..CASES {
            let len = match case % 4 {
                0 => rng.below(4) as usize,
                1 => rng.below(16) as usize,
                _ => rng.below(200) as usize,
            };
            let data: Vec<u8> = (0..len)
                .map(|_| match rng.below(8) {
                    0 => 0,
                    1 => 0xff,
                    _ => rng.next() as u8,
                })
                .collect();
            let start = if len > 0 && rng.below(4) == 0 {
                rng.below(len as u64) as usize
            } else {
                0
            };
            let mut new = Engine::new(&data, start);
            let mut old = oracle::Engine::new(&data, start);
            if old.offset >= 510 {
                // Forbidden initial offset: the new engine flags the
                // slice instead of decoding meaningless bins.
                assert!(new.corrupt, "case {case}");
                corrupt += 1;
                continue;
            }
            assert!(!new.corrupt, "case {case}");
            let mut ctx_new: Vec<u8> = (0..8).map(|_| rng.below(128) as u8).collect();
            let mut ctx_old = ctx_new.clone();
            let ops = rng.below(600) as usize;
            for op in 0..ops {
                let what = rng.below(100);
                let (a, b) = if what < 75 {
                    let c = rng.below(8) as usize;
                    let r = (new.decision(&mut ctx_new[c]), old.decision(&mut ctx_old[c]));
                    assert_eq!(ctx_new[c], ctx_old[c], "case {case} op {op} ctx");
                    r
                } else if what < 90 {
                    (new.bypass(), old.bypass())
                } else if what < 98 {
                    // A batch of bypass bins against as many single ones.
                    let n = rng.below(25) as u32;
                    let batch = new.bypass_bits(n);
                    let single = (0..n).fold(0u32, |v, _| v << 1 | u32::from(old.bypass()));
                    assert_eq!(batch, single, "case {case} op {op} batch of {n}");
                    (true, true)
                } else {
                    (new.terminate(), old.terminate())
                };
                assert_eq!(a, b, "case {case} op {op} bin");
                bins += 1;
                assert_eq!(new.range, old.range, "case {case} op {op} range");
                assert_eq!(new.offset(), old.offset, "case {case} op {op} offset");
                assert_eq!(new.bit_pos(), old.bit, "case {case} op {op} bit");
                assert_eq!(new.exhausted(), old.exhausted, "case {case} op {op} end");
                if what >= 98 && a {
                    // A terminate bin of 1 ends the slice or starts I_PCM
                    // samples: re-initialise after a few raw bytes.
                    let n = rng.below(6) as usize;
                    let (mut pn, mut po) = (vec![0u8; n], vec![0u8; n]);
                    let (rn, ro) = (new.pcm(&mut pn), old.pcm(&mut po));
                    assert_eq!(rn.is_ok(), ro.is_ok(), "case {case} op {op} pcm");
                    if rn.is_err() {
                        break;
                    }
                    assert_eq!(pn, po, "case {case} op {op} pcm samples");
                    if old.offset >= 510 {
                        assert!(new.corrupt, "case {case} op {op}");
                        break;
                    }
                    assert_eq!(new.offset(), old.offset, "case {case} op {op} pcm offset");
                    assert_eq!(new.bit_pos(), old.bit, "case {case} op {op} pcm bit");
                }
            }
        }
        // The run covers enough bins; 0xff bytes make forbidden starts common.
        assert!(bins > 3_000_000, "{bins} bins");
        assert!(corrupt < CASES / 5, "{corrupt} forbidden starts");
    }
}
