//! DTS Coherent Acoustics core decoder.
//!
//! This follows the core decoding chain of ETSI TS 102 114: frame header,
//! primary audio coding header, per-subframe side information, subband
//! ADPCM/VQ sample reconstruction, inverse ADPCM, joint intensity coding,
//! LFE interpolation and the 32-band QMF synthesis bank. The integer paths
//! keep the reference decoder's 23-bit sample scaling; the synthesis bank is
//! evaluated in float exactly like the oracle's default output format.

use crate::bits::Bits;
use crate::exss::Asset;
use crate::fixed::{FixedQmf, mul17, mul31};
use crate::huff::Huffman;
use crate::imdct::{Imdct32, Imdct64};
use crate::tables as t;
use crate::xll::CoreOutput;
use rpv_core::{Error, Result};

const CHANNELS: usize = 7;
const SUBBANDS: usize = 32;
const SUBBANDS_X96: usize = 64;
const SUBBAND_SAMPLES: usize = 8;
const PCMBLOCK_SAMPLES: usize = 32;
const ADPCM_COEFFS: usize = 4;
const LFE_HISTORY: usize = 8;
const CAP: usize = ADPCM_COEFFS + 128;

const CORE_SYNC: u32 = 0x7FFE_8001;
const CORE_SYNC_LE: u32 = 0xFE7F_0180;
const CORE_14B_BE: u32 = 0x1FFF_E800;
const CORE_14B_LE: u32 = 0xFF1F_00E8;
const SUBSTREAM_SYNC: u32 = 0x6458_2025;
const CORE_EXT_XCH: u32 = 0x001;
const CORE_EXT_XXCH: u32 = 0x002;
const CORE_EXT_X96: u32 = 0x004;
const EXSS_EXT_X96: u32 = 0x080;
const EXSS_EXT_XXCH: u32 = 0x040;
const SYNC_XCH: u32 = 0x5A5A_5A5A;
const SYNC_XXCH: u32 = 0x4700_4A03;
const SYNC_X96: u32 = 0x1D95_F262;
const EXT_AUDIO_XCH: u8 = 0;
const EXT_AUDIO_X96: u8 = 2;
const EXT_AUDIO_XXCH: u8 = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderType {
    Core,
    Xch,
    Xxch,
}

/// Core frame header fields (ETSI TS 102 114 section 5.3.1).
#[derive(Clone, Copy, Debug, Default)]
pub struct Header {
    pub normal_frame: bool,
    pub deficit_samples: u8,
    pub crc_present: bool,
    pub npcmblocks: u8,
    pub frame_size: u16,
    pub audio_mode: u8,
    pub sample_rate: u32,
    pub bit_rate: u32,
    pub drc_present: bool,
    pub ts_present: bool,
    pub aux_present: bool,
    pub ext_audio_type: u8,
    pub ext_audio_present: bool,
    pub sync_ssf: bool,
    pub lfe_present: u8,
    pub predictor_history: bool,
    pub filter_perfect: bool,
    pub pcm_bits: u8,
    pub es_format: bool,
    pub sumdiff_front: bool,
    pub sumdiff_surround: bool,
}

/// Declared downmix matrix carried in the core auxiliary data.
#[derive(Clone, Debug)]
pub struct Downmix {
    pub kind: u8,
    pub embedded: bool,
    pub coeffs: Vec<i32>,
}

const SAMPLE_RATES: [u32; 16] = [
    0, 8000, 16000, 32000, 0, 0, 11025, 22050, 44100, 0, 0, 12000, 24000, 48000, 96000, 192000,
];

const PCM_BITS: [u8; 8] = [16, 16, 20, 20, 0, 24, 24, 0];

const CHANNEL_MASKS: [u32; 10] = [
    0x01, // mono: C
    0x06, // dual mono: L R
    0x06, // stereo: L R
    0x06, // sum/difference: L R
    0x06, // stereo total: L R
    0x07, // 3F: C L R
    0x46, // 2F1R: L R Cs
    0x47, // 3F1R: C L R Cs
    0x1e, // 2F2R: L R Ls Rs
    0x1f, // 3F2R: C L R Ls Rs
];

// Primary channel to loudspeaker index, per audio mode.
const CH_TO_SPKR: [[i8; 5]; 10] = [
    [0, -1, -1, -1, -1],
    [1, 2, -1, -1, -1],
    [1, 2, -1, -1, -1],
    [1, 2, -1, -1, -1],
    [1, 2, -1, -1, -1],
    [0, 1, 2, -1, -1],
    [1, 2, 6, -1, -1],
    [0, 1, 2, 6, -1],
    [1, 2, 3, 4, -1],
    [0, 1, 2, 3, 4],
];

// DTS loudspeaker index -> WAV channel index (from the reference decoder).
const DCA2WAV: [usize; 28] = [
    2, 0, 1, 9, 10, 3, 8, 4, 5, 9, 10, 6, 7, 12, 13, 14, 3, 6, 7, 11, 12, 14, 16, 15, 17, 8, 4, 5,
];

const BLOCK_CODE_NBITS: [u32; 7] = [7, 10, 12, 13, 15, 17, 19];

fn norm(a: i64, bits: i32) -> i32 {
    if bits > 0 {
        ((a + (1i64 << (bits - 1))) >> bits) as i32
    } else {
        a as i32
    }
}

fn mul(a: i32, b: i32, bits: i32) -> i32 {
    norm(a as i64 * b as i64, bits)
}

fn clip23(a: i32) -> i32 {
    a.clamp(-(1 << 23), (1 << 23) - 1)
}

fn huff_set(table: &[&[(i16, u8)]]) -> Vec<Huffman> {
    table.iter().map(|pairs| Huffman::new(pairs)).collect()
}

#[derive(Clone)]
struct Qmf {
    hist1: [f32; 1024],
    hist2: [f32; 64],
    offset: usize,
}

impl Qmf {
    fn new() -> Self {
        Self {
            hist1: [0.0; 1024],
            hist2: [0.0; 64],
            offset: 0,
        }
    }
}

pub struct CoreDecoder {
    header: Header,
    sample_rate: u32,
    bit_rate: u32,
    audio_mode: usize,
    npcmblocks: usize,
    nsubframes: usize,
    nchannels: usize,
    ch_mask: u32,
    nsubbands: [usize; CHANNELS],
    subband_vq_start: [usize; CHANNELS],
    joint_intensity_index: [usize; CHANNELS],
    transition_mode_sel: [usize; CHANNELS],
    scale_factor_sel: [usize; CHANNELS],
    bit_allocation_sel: [usize; CHANNELS],
    quant_index_sel: [[usize; 10]; CHANNELS],
    scale_factor_adj: [[i32; 10]; CHANNELS],
    nsubsubframes: [usize; 16],
    prediction_mode: [[bool; SUBBANDS_X96]; CHANNELS],
    prediction_vq_index: [[i32; SUBBANDS_X96]; CHANNELS],
    bit_allocation: [[i32; SUBBANDS_X96]; CHANNELS],
    transition_mode: [[[i32; SUBBANDS]; CHANNELS]; 16],
    scale_factors: [[[i32; 2]; SUBBANDS]; CHANNELS],
    joint_scale_sel: [usize; CHANNELS],
    joint_scale_factors: [[i32; SUBBANDS_X96]; CHANNELS],
    subband: Box<[[[i32; CAP]; SUBBANDS]; CHANNELS]>,
    lfe: [i32; LFE_HISTORY + 64],
    qmf: [Qmf; CHANNELS],
    imdct: Imdct32,
    imdct64: Imdct64,
    quant_vlc: Vec<Huffman>,
    bitalloc_vlc: Vec<Huffman>,
    scale_vlc: Vec<Huffman>,
    tmode_vlc: Vec<Huffman>,
    /// Downmix coefficients declared in the core auxiliary data, if any.
    pub downmix: Option<Downmix>,

    // Core extension state.
    ext_audio_mask: u32,
    xch_pos: usize,
    xxch_pos: usize,
    x96_pos: usize,
    xxch_crc_present: bool,
    xxch_mask_nbits: usize,
    xxch_core_mask: u32,
    xxch_spkr_mask: u32,
    xxch_dmix_embedded: bool,
    xxch_dmix_scale_inv: i32,
    xxch_dmix_mask: [u32; 2],
    xxch_dmix_coeff: [i32; 2 * 6],
    x96_rev_no: usize,
    x96_crc_present: bool,
    x96_nchannels: usize,
    x96_high_res: usize,
    x96_subband_start: usize,
    x96_rand: u32,
    x96_subband: Box<[[[i32; CAP]; SUBBANDS_X96]; CHANNELS]>,
    fixed_qmf: [FixedQmf; CHANNELS],
    filter_mode: Option<(bool, bool)>,
    output_history_lfe_fixed: i32,
    float_filter_mode: Option<bool>,
    output_history_lfe_float: f32,
    planes: [Vec<f32>; 28],
    lfe_scratch: Vec<f32>,
}

impl CoreDecoder {
    pub fn new() -> Box<Self> {
        Box::new(Self {
            header: Header::default(),
            sample_rate: 0,
            bit_rate: 0,
            audio_mode: 0,
            npcmblocks: 0,
            nsubframes: 0,
            nchannels: 0,
            ch_mask: 0,
            nsubbands: [0; CHANNELS],
            subband_vq_start: [0; CHANNELS],
            joint_intensity_index: [0; CHANNELS],
            transition_mode_sel: [0; CHANNELS],
            scale_factor_sel: [0; CHANNELS],
            bit_allocation_sel: [0; CHANNELS],
            quant_index_sel: [[0; 10]; CHANNELS],
            scale_factor_adj: [[0; 10]; CHANNELS],
            nsubsubframes: [0; 16],
            prediction_mode: [[false; SUBBANDS_X96]; CHANNELS],
            prediction_vq_index: [[0; SUBBANDS_X96]; CHANNELS],
            bit_allocation: [[0; SUBBANDS_X96]; CHANNELS],
            transition_mode: [[[0; SUBBANDS]; CHANNELS]; 16],
            scale_factors: [[[0; 2]; SUBBANDS]; CHANNELS],
            joint_scale_sel: [0; CHANNELS],
            joint_scale_factors: [[0; SUBBANDS_X96]; CHANNELS],
            // Allocate large histories directly on the heap: Box::new(array)
            // still builds a full temporary on the worker's stack in debug.
            subband: vec![[[0; CAP]; SUBBANDS]; CHANNELS]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            lfe: [0; LFE_HISTORY + 64],
            qmf: std::array::from_fn(|_| Qmf::new()),
            imdct: Imdct32::new(),
            imdct64: Imdct64::new(),
            quant_vlc: huff_set(&t::QUANT_INDEX_VLC),
            bitalloc_vlc: huff_set(&t::BIT_ALLOCATION_VLC),
            scale_vlc: huff_set(&t::SCALE_FACTOR_VLC),
            tmode_vlc: huff_set(&t::TRANSITION_MODE_VLC),
            downmix: None,
            ext_audio_mask: 0,
            xch_pos: 0,
            xxch_pos: 0,
            x96_pos: 0,
            xxch_crc_present: false,
            xxch_mask_nbits: 0,
            xxch_core_mask: 0,
            xxch_spkr_mask: 0,
            xxch_dmix_embedded: false,
            xxch_dmix_scale_inv: 0,
            xxch_dmix_mask: [0; 2],
            xxch_dmix_coeff: [0; 2 * 6],
            x96_rev_no: 0,
            x96_crc_present: false,
            x96_nchannels: 0,
            x96_high_res: 0,
            x96_subband_start: 0,
            x96_rand: 0,
            x96_subband: vec![[[0; CAP]; SUBBANDS_X96]; CHANNELS]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            fixed_qmf: std::array::from_fn(|_| FixedQmf::new()),
            filter_mode: None,
            output_history_lfe_fixed: 0,
            float_filter_mode: None,
            output_history_lfe_float: 0.0,
            planes: std::array::from_fn(|_| Vec::new()),
            lfe_scratch: Vec::new(),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        let mut mask = self.ch_mask;
        let mut count = 0;
        while mask != 0 {
            count += (mask & 1) as usize;
            mask >>= 1;
        }
        count
    }

    pub fn flush(&mut self) {
        for ch in 0..CHANNELS {
            for band in 0..SUBBANDS {
                for i in 0..CAP {
                    self.subband[ch][band][i] = 0;
                }
            }
            self.qmf[ch] = Qmf::new();
        }
        self.lfe.fill(0);
        self.downmix = None;
        self.float_filter_mode = None;
        self.output_history_lfe_float = 0.0;
    }

    /// Parse and decode one complete core frame at the start of `data`.
    /// Returns the decoded interleaved float samples and the samples per channel.
    pub fn decode_frame(&mut self, data: &[u8]) -> Result<(Vec<f32>, usize, usize)> {
        self.parse_core_frame(data)?;
        self.filter_frame()
    }

    /// Parse the core frame and its extension sync positions, leaving the
    /// subband samples ready for either the float or the fixed synthesis bank.
    pub fn parse_core_frame(&mut self, data: &[u8]) -> Result<()> {
        let header = parse_header(data)?;
        self.npcmblocks = header.npcmblocks as usize;
        self.nsubframes = 0;
        self.header = header;
        self.sample_rate = header.sample_rate;
        self.bit_rate = header.bit_rate;
        self.audio_mode = header.audio_mode as usize;
        self.ch_mask = CHANNEL_MASKS[self.audio_mode];
        if header.lfe_present != 0 {
            self.ch_mask |= 1 << 5;
        }
        self.ext_audio_mask = 0;
        self.xch_pos = 0;
        self.xxch_pos = 0;
        self.x96_pos = 0;

        if !header.predictor_history {
            self.erase_adpcm_history();
            self.erase_x96_adpcm_history();
        }

        let mut bits = Bits::new(data);
        bits.skip(104 + if header.crc_present { 16 } else { 0 })?;
        self.parse_frame_data(&mut bits, HeaderType::Core, 0)?;
        self.parse_optional_info(&mut bits, data)?;

        let size = (header.frame_size as usize).min(data.len());
        let _ = bits.seek(size * 8);
        Ok(())
    }

    /// Speaker layout mask including LFE and decoded core extensions.
    pub fn wav_channel_mask(&self) -> u64 {
        DCA2WAV
            .iter()
            .enumerate()
            .filter(|(speaker, _)| self.ch_mask & (1 << speaker) != 0)
            .fold(0, |mask, (_, channel)| mask | (1u64 << channel))
    }

    pub fn channel_mask(&self) -> u32 {
        self.ch_mask
    }

    /// Number of core channels including decoded extensions.
    pub fn core_channels(&self) -> usize {
        self.nchannels
    }

    fn erase_adpcm_history(&mut self) {
        for ch in 0..CHANNELS {
            for band in 0..SUBBANDS {
                for i in 0..ADPCM_COEFFS {
                    self.subband[ch][band][i] = 0;
                }
            }
        }
    }

    fn parse_coding_header(
        &mut self,
        bits: &mut Bits,
        header: HeaderType,
        xch_base: usize,
    ) -> Result<()> {
        let header_pos = bits.pos();
        let mut header_size = 0usize;
        match header {
            HeaderType::Core => {
                self.nsubframes = bits.read(4)? as usize + 1;
                self.nchannels = bits.read(3)? as usize + 1;
                if self.nchannels != t::channels[self.audio_mode] as usize {
                    return Err(Error::Invalid("dts: invalid primary channel count".into()));
                }
                self.ch_mask = CHANNEL_MASKS[self.audio_mode];
                if self.header.lfe_present != 0 {
                    self.ch_mask |= 1 << 5;
                }
            }
            HeaderType::Xch => {
                self.nchannels = t::channels[self.audio_mode] as usize + 1;
                self.ch_mask |= 1 << 6;
            }
            HeaderType::Xxch => {
                header_size = bits.read(7)? as usize + 1;
                let nchannels = bits.read(3)? as usize + 1;
                if nchannels > 2 {
                    return Err(Error::Unsupported("dts: XXCH channel count".into()));
                }
                self.nchannels = t::channels[self.audio_mode] as usize + nchannels;
                let mask = bits.read(self.xxch_mask_nbits as u32 - 6)? << 6;
                self.xxch_spkr_mask = mask;
                if mask.count_ones() as usize != nchannels {
                    return Err(Error::Invalid("dts: XXCH speaker mask".into()));
                }
                if self.xxch_core_mask & mask != 0 {
                    return Err(Error::Invalid("dts: XXCH mask overlap".into()));
                }
                self.ch_mask = self.xxch_core_mask | mask;
                if bits.read(1)? != 0 {
                    self.xxch_dmix_embedded = bits.read(1)? != 0;
                    let code = bits.read(6)? as i32 * 4 - 41 - 3;
                    if code < 0 || code as usize >= 201 {
                        return Err(Error::Invalid("dts: XXCH downmix scale".into()));
                    }
                    self.xxch_dmix_scale_inv = crate::fixed_tables::INV_DMIXTABLE[code as usize];
                    for ch in 0..nchannels {
                        let mm = bits.read(self.xxch_mask_nbits as u32)?;
                        if mm & self.xxch_core_mask != mm {
                            return Err(Error::Invalid("dts: XXCH downmix map".into()));
                        }
                        self.xxch_dmix_mask[ch] = mm;
                    }
                    let mut coeff_ptr = 0usize;
                    for ch in 0..nchannels {
                        for n in 0..self.xxch_mask_nbits {
                            if self.xxch_dmix_mask[ch] & (1 << n) != 0 {
                                let code = bits.read(7)? as i32;
                                let sign = (code >> 6) - 1;
                                let index_code = code & 63;
                                if index_code != 0 {
                                    let index = (index_code * 4 - 3) as usize;
                                    if index >= 242 {
                                        return Err(Error::Invalid(
                                            "dts: XXCH downmix coefficient".into(),
                                        ));
                                    }
                                    self.xxch_dmix_coeff[coeff_ptr] =
                                        (crate::fixed_tables::DMIXTABLE[index] ^ sign) - sign;
                                } else {
                                    self.xxch_dmix_coeff[coeff_ptr] = 0;
                                }
                                coeff_ptr += 1;
                            }
                        }
                    }
                } else {
                    self.xxch_dmix_embedded = false;
                }
            }
        }
        for ch in xch_base..self.nchannels {
            self.nsubbands[ch] = bits.read(5)? as usize + 2;
            if self.nsubbands[ch] > SUBBANDS {
                return Err(Error::Invalid("dts: invalid subband count".into()));
            }
        }
        for ch in xch_base..self.nchannels {
            self.subband_vq_start[ch] = bits.read(5)? as usize + 1;
        }
        for ch in xch_base..self.nchannels {
            let mut n = bits.read(3)? as usize;
            if n != 0 && header == HeaderType::Xxch {
                n += xch_base - 1;
            }
            if n > self.nchannels {
                return Err(Error::Invalid("dts: invalid joint intensity index".into()));
            }
            self.joint_intensity_index[ch] = n;
        }
        for ch in xch_base..self.nchannels {
            self.transition_mode_sel[ch] = bits.read(2)? as usize;
        }
        for ch in xch_base..self.nchannels {
            let sel = bits.read(3)? as usize;
            if sel == 7 {
                return Err(Error::Invalid("dts: invalid scale factor code book".into()));
            }
            self.scale_factor_sel[ch] = sel;
        }
        for ch in xch_base..self.nchannels {
            let sel = bits.read(3)? as usize;
            if sel == 7 {
                return Err(Error::Invalid("dts: invalid bit allocation select".into()));
            }
            self.bit_allocation_sel[ch] = sel;
        }
        for n in 0..10 {
            let nbits = t::quant_index_sel_nbits[n] as u32;
            for ch in xch_base..self.nchannels {
                self.quant_index_sel[ch][n] = bits.read(nbits)? as usize;
            }
        }
        for n in 0..10 {
            for ch in xch_base..self.nchannels {
                if self.quant_index_sel[ch][n] < t::quant_index_group_size[n] as usize {
                    let idx = bits.read(2)? as usize;
                    self.scale_factor_adj[ch][n] = t::scale_factor_adj[idx] as i32;
                }
            }
        }
        if header == HeaderType::Xxch {
            if bits.pos() > header_pos + header_size * 8 {
                return Err(Error::Invalid("dts: XXCH header overflow".into()));
            }
            bits.seek(header_pos + header_size * 8)?;
        } else if self.header.crc_present {
            bits.skip(16)?;
        }
        Ok(())
    }

    fn parse_scale(&self, bits: &mut Bits, scale_index: &mut i32, sel: usize) -> Result<i32> {
        let table = if sel > 5 {
            &t::scale_factor_quant7[..]
        } else {
            &t::scale_factor_quant6[..]
        };
        if sel < 5 {
            *scale_index += self.scale_vlc[sel].decode(bits, -64)?;
        } else {
            *scale_index = bits.read(sel as u32 + 1)? as i32;
        }
        if *scale_index < 0 || *scale_index as usize >= table.len() {
            return Err(Error::Invalid("dts: invalid scale factor index".into()));
        }
        Ok(table[*scale_index as usize] as i32)
    }

    fn parse_joint_scale(&self, bits: &mut Bits, sel: usize) -> Result<i32> {
        let mut index = if sel < 5 {
            self.scale_vlc[sel].decode(bits, -64)?
        } else {
            bits.read(sel as u32 + 1)? as i32
        };
        index += 64;
        if index < 0 || index as usize >= t::joint_scale_factors.len() {
            return Err(Error::Invalid(
                "dts: invalid joint scale factor index".into(),
            ));
        }
        Ok(t::joint_scale_factors[index as usize] as i32)
    }

    fn parse_subframe_header(
        &mut self,
        bits: &mut Bits,
        sf: usize,
        header: HeaderType,
        xch_base: usize,
    ) -> Result<()> {
        if header == HeaderType::Core {
            self.nsubsubframes[sf] = bits.read(2)? as usize + 1;
            bits.skip(3)?;
        }

        for ch in xch_base..self.nchannels {
            for band in 0..self.nsubbands[ch] {
                self.prediction_mode[ch][band] = bits.read(1)? != 0;
            }
        }
        for ch in xch_base..self.nchannels {
            for band in 0..self.nsubbands[ch] {
                if self.prediction_mode[ch][band] {
                    self.prediction_vq_index[ch][band] = bits.read(12)? as i32;
                }
            }
        }
        for ch in xch_base..self.nchannels {
            let sel = self.bit_allocation_sel[ch];
            for band in 0..self.subband_vq_start[ch] {
                let abits = if sel < 5 {
                    self.bitalloc_vlc[sel].decode(bits, 1)?
                } else {
                    bits.read(sel as u32 - 1)? as i32
                };
                if abits > 26 {
                    return Err(Error::Invalid("dts: invalid bit allocation".into()));
                }
                self.bit_allocation[ch][band] = abits;
            }
        }
        for ch in xch_base..self.nchannels {
            self.transition_mode[sf][ch] = [0; SUBBANDS];
            if self.nsubsubframes[sf] > 1 {
                let sel = self.transition_mode_sel[ch];
                for band in 0..self.subband_vq_start[ch] {
                    if self.bit_allocation[ch][band] != 0 {
                        self.transition_mode[sf][ch][band] = self.tmode_vlc[sel].decode(bits, 0)?;
                    }
                }
            }
        }
        for ch in xch_base..self.nchannels {
            let sel = self.scale_factor_sel[ch];
            let mut scale_index = 0i32;
            for band in 0..self.subband_vq_start[ch] {
                if self.bit_allocation[ch][band] != 0 {
                    self.scale_factors[ch][band][0] =
                        self.parse_scale(bits, &mut scale_index, sel)?;
                    if self.transition_mode[sf][ch][band] != 0 {
                        self.scale_factors[ch][band][1] =
                            self.parse_scale(bits, &mut scale_index, sel)?;
                    }
                } else {
                    self.scale_factors[ch][band][0] = 0;
                }
            }
            for band in self.subband_vq_start[ch]..self.nsubbands[ch] {
                self.scale_factors[ch][band][0] = self.parse_scale(bits, &mut scale_index, sel)?;
            }
        }
        for ch in xch_base..self.nchannels {
            if self.joint_intensity_index[ch] != 0 {
                let sel = bits.read(3)? as usize;
                if sel == 7 {
                    return Err(Error::Invalid("dts: invalid joint scale code book".into()));
                }
                self.joint_scale_sel[ch] = sel;
            }
        }
        for ch in xch_base..self.nchannels {
            let src_ch = self.joint_intensity_index[ch] as i32 - 1;
            if src_ch >= 0 {
                let src_ch = src_ch as usize;
                let sel = self.joint_scale_sel[ch];
                for band in self.nsubbands[ch]..self.nsubbands[src_ch] {
                    self.joint_scale_factors[ch][band] = self.parse_joint_scale(bits, sel)?;
                }
            }
        }
        if self.header.drc_present && header == HeaderType::Core {
            bits.skip(8)?;
        }
        if self.header.crc_present {
            bits.skip(16)?;
        }
        Ok(())
    }

    fn extract_audio(
        &self,
        bits: &mut Bits,
        audio: &mut [i32; 16],
        abits: i32,
        ch: usize,
    ) -> Result<i32> {
        if abits == 0 {
            audio.fill(0);
            return Ok(0);
        }
        if abits <= 10 {
            let sel = self.quant_index_sel[ch][abits as usize - 1];
            if sel < t::quant_index_group_size[abits as usize - 1] as usize {
                let table = t::QUANT_INDEX_OFFSETS[abits as usize - 1] + sel;
                for value in audio.iter_mut().take(SUBBAND_SAMPLES) {
                    *value = self.quant_vlc[table]
                        .decode(bits, t::bitalloc_offsets[abits as usize - 1])?;
                }
                return Ok(1);
            }
            if abits <= 7 {
                let nbits = BLOCK_CODE_NBITS[abits as usize - 1];
                let code1 = bits.read(nbits)? as i64;
                let code2 = bits.read(nbits)? as i64;
                let levels = t::quant_levels[abits as usize] as i64;
                let offset = (levels - 1) / 2;
                let mut c1 = code1;
                let mut c2 = code2;
                for value in audio.iter_mut().take(4) {
                    *value = (c1 % levels - offset) as i32;
                    c1 /= levels;
                }
                for value in audio.iter_mut().skip(4) {
                    *value = (c2 % levels - offset) as i32;
                    c2 /= levels;
                }
                if c1 | c2 != 0 {
                    return Err(Error::Invalid("dts: invalid block code".into()));
                }
                return Ok(0);
            }
        }
        let nbits = abits as u32 - 3;
        for value in audio.iter_mut().take(SUBBAND_SAMPLES) {
            *value = bits.read_signed(nbits)?;
        }
        Ok(0)
    }

    fn parse_subframe_audio(
        &mut self,
        bits: &mut Bits,
        sf: usize,
        header: HeaderType,
        xch_base: usize,
        sub_pos: &mut usize,
        lfe_pos: &mut usize,
    ) -> Result<()> {
        let nsamples = self.nsubsubframes[sf] * SUBBAND_SAMPLES;
        if *sub_pos + nsamples > self.npcmblocks {
            return Err(Error::Invalid("dts: subband sample overflow".into()));
        }
        let mut vq_index = [[0i32; SUBBANDS]; CHANNELS];

        for ch in xch_base..self.nchannels {
            for band in self.subband_vq_start[ch]..self.nsubbands[ch] {
                vq_index[ch][band] = bits.read(10)? as i32;
            }
            if self.subband_vq_start[ch] < self.nsubbands[ch] {
                for band in self.subband_vq_start[ch]..self.nsubbands[ch] {
                    let coeff = &t::high_freq_vq[vq_index[ch][band] as usize];
                    let scale = self.scale_factors[ch][band][0];
                    let dst = &mut self.subband[ch][band];
                    for j in 0..nsamples {
                        dst[ADPCM_COEFFS + *sub_pos + j] =
                            clip23((coeff[j] as i32 * scale + (1 << 3)) >> 4);
                    }
                }
            }
        }

        if self.header.lfe_present != 0 && header == HeaderType::Core {
            let nlfe = 2 * self.header.lfe_present as usize * self.nsubsubframes[sf];
            let mut audio = [0i32; 16];
            for value in audio.iter_mut().take(nlfe) {
                *value = bits.read_signed(8)?;
            }
            let index = bits.read(8)? as usize;
            if index >= t::scale_factor_quant7.len() {
                return Err(Error::Invalid("dts: invalid LFE scale".into()));
            }
            let scale = mul(4697620, t::scale_factor_quant7[index] as i32, 23);
            let mut ofs = *lfe_pos;
            for value in audio.iter().take(nlfe) {
                self.lfe[ofs] = clip23((value * scale) >> 4);
                ofs += 1;
            }
            *lfe_pos = ofs;
        }

        let mut ofs = *sub_pos;
        for ssf in 0..self.nsubsubframes[sf] {
            let mut audio = [0i32; 16];
            for ch in xch_base..self.nchannels {
                for band in 0..self.subband_vq_start[ch] {
                    let abits = self.bit_allocation[ch][band];
                    let ret = self.extract_audio(bits, &mut audio, abits, ch)?;
                    let step_size = if self.bit_rate == 3 {
                        t::lossless_quant[abits as usize] as i32
                    } else {
                        t::lossy_quant[abits as usize] as i32
                    };
                    let trans_ssf = self.transition_mode[sf][ch][band];
                    let mut scale = if trans_ssf == 0 || (ssf as i32) < trans_ssf {
                        self.scale_factors[ch][band][0]
                    } else {
                        self.scale_factors[ch][band][1]
                    };
                    if ret > 0 {
                        let adj = self.scale_factor_adj[ch][abits as usize - 1] as i64;
                        scale = clip23(((adj * scale as i64) >> 22) as i32);
                    }
                    dequantize(
                        &mut self.subband[ch][band][ADPCM_COEFFS + ofs..][..SUBBAND_SAMPLES],
                        &audio[..SUBBAND_SAMPLES],
                        step_size,
                        scale,
                    );
                }
            }
            if (ssf == self.nsubsubframes[sf] - 1 || self.header.sync_ssf)
                && bits.read(16)? != 0xffff
            {
                return Err(Error::Invalid("dts: DSYNC check failed".into()));
            }
            ofs += SUBBAND_SAMPLES;
        }

        for ch in xch_base..self.nchannels {
            inverse_adpcm(
                &mut self.subband[ch],
                &self.prediction_vq_index[ch],
                &self.prediction_mode[ch],
                *sub_pos,
                nsamples,
            );
        }

        for ch in xch_base..self.nchannels {
            let src_ch = self.joint_intensity_index[ch] as i32 - 1;
            if src_ch >= 0 {
                let src_ch = src_ch as usize;
                let src = self.subband[src_ch];
                let dst = &mut self.subband[ch];
                for band in self.nsubbands[ch]..self.nsubbands[src_ch] {
                    let scale = self.joint_scale_factors[ch][band];
                    for j in 0..nsamples {
                        let idx = ADPCM_COEFFS + *sub_pos + j;
                        dst[band][idx] = clip23(mul(src[band][idx], scale, 17));
                    }
                }
            }
        }

        *sub_pos = ofs;
        Ok(())
    }

    fn parse_frame_data(
        &mut self,
        bits: &mut Bits,
        header: HeaderType,
        xch_base: usize,
    ) -> Result<()> {
        self.parse_coding_header(bits, header, xch_base)?;
        let mut sub_pos = 0usize;
        let mut lfe_pos = LFE_HISTORY;
        for sf in 0..self.nsubframes {
            self.parse_subframe_header(bits, sf, header, xch_base)?;
            self.parse_subframe_audio(bits, sf, header, xch_base, &mut sub_pos, &mut lfe_pos)?;
        }
        for ch in xch_base..self.nchannels {
            let mut active = self.nsubbands[ch];
            if self.joint_intensity_index[ch] != 0 {
                active = active.max(self.nsubbands[self.joint_intensity_index[ch] - 1]);
            }
            for band in 0..active {
                let samples = &mut self.subband[ch][band];
                for i in 0..ADPCM_COEFFS {
                    samples[i] = samples[self.npcmblocks + i];
                }
            }
            for band in active..SUBBANDS {
                self.subband[ch][band].fill(0);
            }
        }
        Ok(())
    }

    fn parse_optional_info(&mut self, bits: &mut Bits, data: &[u8]) -> Result<()> {
        if self.header.ts_present {
            bits.skip(32)?;
        }
        self.downmix = None;
        if self.header.aux_present {
            match self.parse_aux_data(bits) {
                Ok(downmix) => self.downmix = downmix,
                Err(_) => self.downmix = None,
            }
        }
        if !self.header.ext_audio_present {
            return Ok(());
        }
        let words = (data.len() / 4).min(self.header.frame_size as usize / 4);
        if words < 2 {
            return Ok(());
        }
        let last_pos = bits.pos() / 32;
        let mut w2 = 0u32;
        let mut sync_pos = words - 1;
        while sync_pos >= last_pos {
            let base = sync_pos * 4;
            let w1 =
                u32::from_be_bytes([data[base], data[base + 1], data[base + 2], data[base + 3]]);
            match self.header.ext_audio_type {
                EXT_AUDIO_XCH => {
                    if w1 == SYNC_XCH {
                        let size = (w2 >> 22) as usize + 1;
                        let dist = self.header.frame_size as usize - base;
                        if size >= 96
                            && (size == dist || size - 1 == dist)
                            && (w2 >> 15) & 0x7f == 8
                        {
                            self.xch_pos = base * 8 + 49;
                            break;
                        }
                    }
                }
                EXT_AUDIO_X96 => {
                    let size = (w2 >> 20) as usize + 1;
                    let dist = self.header.frame_size as usize - base;
                    if w1 == SYNC_X96 && size >= 96 && size == dist {
                        self.x96_pos = base * 8 + 44;
                        break;
                    }
                }
                EXT_AUDIO_XXCH => {
                    let size = (w2 >> 26) as usize + 1;
                    let dist = data.len() - base;
                    if w1 == SYNC_XXCH && size >= 11 && size <= dist {
                        self.xxch_pos = base * 8;
                        break;
                    }
                }
                _ => {}
            }
            w2 = w1;
            sync_pos -= 1;
        }
        Ok(())
    }

    fn parse_aux_data(&self, bits: &mut Bits) -> Result<Option<Downmix>> {
        bits.skip(6)?;
        bits.align(32)?;
        if bits.read(32)? != 0x9A11_05A0 {
            return Err(Error::Invalid("dts: invalid auxiliary data sync".into()));
        }
        if bits.read(1)? != 0 {
            bits.skip(47)?;
        }
        let embedded = bits.read(1)? != 0;
        let mut downmix = None;
        if embedded {
            let kind = bits.read(3)? as u8;
            if kind as usize >= 7 {
                return Err(Error::Invalid("dts: invalid downmix type".into()));
            }
            let m = t::dmix_primary_nch[kind as usize] as usize;
            let n = t::channels[self.audio_mode] as usize + (self.header.lfe_present != 0) as usize;
            let mut coeffs = Vec::with_capacity(m * n);
            for _ in 0..m * n {
                let code = bits.read(9)? as i32;
                let sign = (code >> 8) - 1;
                let index = (code & 0xff) as usize;
                if index >= t::dmixtable.len() {
                    return Err(Error::Invalid("dts: invalid downmix coefficient".into()));
                }
                coeffs.push((t::dmixtable[index] as i32 ^ sign) - sign);
            }
            downmix = Some(Downmix {
                kind,
                embedded,
                coeffs,
            });
        }
        bits.align(8)?;
        bits.skip(16)?;
        Ok(downmix)
    }

    fn erase_x96_adpcm_history(&mut self) {
        for ch in 0..CHANNELS {
            for band in 0..SUBBANDS_X96 {
                for i in 0..ADPCM_COEFFS {
                    self.x96_subband[ch][band][i] = 0;
                }
            }
        }
    }

    /// Map a coded channel to its DTS speaker index, including extensions.
    fn map_prm_ch_to_spkr(&self, ch: usize) -> Option<usize> {
        let primary = t::channels[self.audio_mode] as usize;
        if ch < primary {
            let spkr = CH_TO_SPKR[self.audio_mode][ch];
            if spkr < 0 {
                return None;
            }
            let spkr = spkr as usize;
            if self.ext_audio_mask & (CORE_EXT_XXCH | EXSS_EXT_XXCH) != 0 {
                if self.xxch_core_mask & (1 << spkr) != 0 {
                    return Some(spkr);
                }
                if spkr == 3 && self.xxch_core_mask & (1 << 9) != 0 {
                    return Some(9);
                }
                if spkr == 4 && self.xxch_core_mask & (1 << 10) != 0 {
                    return Some(10);
                }
                return None;
            }
            return Some(spkr);
        }
        if self.ext_audio_mask & CORE_EXT_XCH != 0 && ch == primary {
            return Some(6);
        }
        if self.ext_audio_mask & (CORE_EXT_XXCH | EXSS_EXT_XXCH) != 0 {
            let mut pos = primary;
            for spkr in 6..self.xxch_mask_nbits {
                if self.xxch_spkr_mask & (1 << spkr) != 0 {
                    if pos == ch {
                        return Some(spkr);
                    }
                    pos += 1;
                }
            }
        }
        None
    }

    /// Decode the core extensions carried either in the core substream or in
    /// the extension substream. X96 is only decoded when no XLL frame is
    /// present, matching the reference decoder.
    pub fn parse_core_extensions(
        &mut self,
        core_data: &[u8],
        exss_data: Option<&[u8]>,
        asset: &Asset,
        xll_present: bool,
    ) -> Result<()> {
        let exss_mask = if exss_data.is_some() {
            asset.extension_mask
        } else {
            0
        };
        if exss_mask & EXSS_EXT_XXCH != 0 {
            let exss = exss_data.unwrap();
            if asset.xxch_offset + asset.xxch_size <= exss.len() {
                let slice = &exss[asset.xxch_offset..asset.xxch_offset + asset.xxch_size];
                match self.parse_xxch_frame(slice) {
                    Ok(()) => self.ext_audio_mask |= EXSS_EXT_XXCH,
                    Err(e) => {
                        self.reset_to_primary();
                        return Err(e);
                    }
                }
            }
        } else if self.xxch_pos != 0 {
            let start = self.xxch_pos / 8;
            if start < core_data.len() {
                match self.parse_xxch_frame(&core_data[start..]) {
                    Ok(()) => self.ext_audio_mask |= CORE_EXT_XXCH,
                    Err(_) => self.reset_to_primary(),
                }
            }
        } else if self.xch_pos != 0 {
            match self.parse_xch_frame(core_data) {
                Ok(()) => self.ext_audio_mask |= CORE_EXT_XCH,
                Err(_) => self.reset_to_primary(),
            }
        }

        if !xll_present {
            if exss_mask & EXSS_EXT_X96 != 0 {
                let exss = exss_data.unwrap();
                if asset.x96_offset + asset.x96_size <= exss.len() {
                    let slice = &exss[asset.x96_offset..asset.x96_offset + asset.x96_size];
                    match self.parse_x96_frame_exss(slice) {
                        Ok(()) => self.ext_audio_mask |= EXSS_EXT_X96,
                        Err(_) => self.ext_audio_mask &= !EXSS_EXT_X96,
                    }
                }
            } else if self.x96_pos != 0 && self.x96_pos / 8 < core_data.len() {
                match self.parse_x96_frame(core_data) {
                    Ok(()) => self.ext_audio_mask |= CORE_EXT_X96,
                    Err(_) => self.ext_audio_mask &= !CORE_EXT_X96,
                }
            }
        }
        Ok(())
    }

    /// Whether a 96 kHz core extension was decoded for this frame.
    pub fn has_x96(&self) -> bool {
        self.ext_audio_mask & (CORE_EXT_X96 | EXSS_EXT_X96) != 0
    }

    fn reset_to_primary(&mut self) {
        self.nchannels = t::channels[self.audio_mode] as usize;
        self.ch_mask = CHANNEL_MASKS[self.audio_mode];
        if self.header.lfe_present != 0 {
            self.ch_mask |= 1 << 5;
        }
    }

    fn parse_xch_frame(&mut self, data: &[u8]) -> Result<()> {
        if self.ch_mask & (1 << 6) != 0 {
            return Err(Error::Invalid("dts: XCH over existing Cs".into()));
        }
        let primary = t::channels[self.audio_mode] as usize;
        let mut bits = Bits::new(data);
        bits.seek(self.xch_pos)?;
        self.parse_frame_data(&mut bits, HeaderType::Xch, primary)?;
        bits.seek(self.header.frame_size as usize * 8)?;
        Ok(())
    }

    fn parse_xxch_frame(&mut self, data: &[u8]) -> Result<()> {
        let mut bits = Bits::new(data);
        let header_pos = bits.pos();
        if bits.read(32)? != SYNC_XXCH {
            return Err(Error::Invalid("dts: XXCH sync".into()));
        }
        let header_size = bits.read(6)? as usize + 1;
        self.xxch_crc_present = bits.read(1)? != 0;
        self.xxch_mask_nbits = bits.read(5)? as usize + 1;
        if self.xxch_mask_nbits <= 6 {
            return Err(Error::Invalid("dts: XXCH mask width".into()));
        }
        let nchsets = bits.read(2)? as usize + 1;
        if nchsets != 1 {
            return Err(Error::Unsupported("dts: XXCH channel sets".into()));
        }
        let frame_size = bits.read(14)? as usize + 1;
        self.xxch_core_mask = bits.read(self.xxch_mask_nbits as u32)?;
        let mut mask = self.ch_mask;
        if mask & (1 << 3) != 0 && self.xxch_core_mask & (1 << 9) != 0 {
            mask = (mask & !(1 << 3)) | (1 << 9);
        }
        if mask & (1 << 4) != 0 && self.xxch_core_mask & (1 << 10) != 0 {
            mask = (mask & !(1 << 4)) | (1 << 10);
        }
        if mask != self.xxch_core_mask {
            return Err(Error::Invalid("dts: XXCH core mask".into()));
        }
        bits.seek(header_pos + header_size * 8)?;
        let primary = t::channels[self.audio_mode] as usize;
        self.parse_frame_data(&mut bits, HeaderType::Xxch, primary)?;
        bits.seek(header_pos + (header_size + frame_size) * 8)?;
        Ok(())
    }

    fn parse_x96_frame(&mut self, data: &[u8]) -> Result<()> {
        let mut bits = Bits::new(data);
        bits.seek(self.x96_pos)?;
        self.x96_rev_no = bits.read(4)? as usize;
        if !(1..=8).contains(&self.x96_rev_no) {
            return Err(Error::Invalid("dts: X96 revision".into()));
        }
        self.x96_crc_present = false;
        self.x96_nchannels = self.nchannels;
        self.parse_x96_frame_data(&mut bits, false, 0)?;
        bits.seek(self.header.frame_size as usize * 8)?;
        Ok(())
    }

    fn parse_x96_frame_exss(&mut self, data: &[u8]) -> Result<()> {
        let mut bits = Bits::new(data);
        let header_pos = bits.pos();
        if bits.read(32)? != SYNC_X96 {
            return Err(Error::Invalid("dts: X96 sync".into()));
        }
        let header_size = bits.read(6)? as usize + 1;
        self.x96_rev_no = bits.read(4)? as usize;
        if !(1..=8).contains(&self.x96_rev_no) {
            return Err(Error::Invalid("dts: X96 revision".into()));
        }
        self.x96_crc_present = bits.read(1)? != 0;
        let nchsets = bits.read(2)? as usize + 1;
        let mut sizes = [0usize; 4];
        let mut nchannels = [0usize; 4];
        for size in sizes.iter_mut().take(nchsets) {
            *size = bits.read(12)? as usize + 1;
        }
        for count in nchannels.iter_mut().take(nchsets) {
            *count = bits.read(3)? as usize + 1;
        }
        bits.seek(header_pos + header_size * 8)?;
        self.x96_nchannels = 0;
        let mut base = 0usize;
        for i in 0..nchsets {
            let set_pos = bits.pos();
            if base + nchannels[i] <= self.nchannels {
                self.x96_nchannels = base + nchannels[i];
                self.parse_x96_frame_data(&mut bits, true, base)?;
            }
            base += nchannels[i];
            bits.seek(set_pos + sizes[i] * 8)?;
        }
        Ok(())
    }

    fn parse_x96_coding_header(
        &mut self,
        bits: &mut Bits,
        exss: bool,
        xch_base: usize,
    ) -> Result<()> {
        let header_pos = bits.pos();
        let mut header_size = 0usize;
        if exss {
            header_size = bits.read(7)? as usize + 1;
        }
        self.x96_high_res = bits.read(1)? as usize;
        if self.x96_rev_no < 8 {
            self.x96_subband_start = bits.read(5)? as usize;
            if self.x96_subband_start > 27 {
                return Err(Error::Invalid("dts: X96 subband start".into()));
            }
        } else {
            self.x96_subband_start = SUBBANDS;
        }
        for ch in xch_base..self.x96_nchannels {
            self.nsubbands[ch] = bits.read(6)? as usize + 1;
            if self.nsubbands[ch] < SUBBANDS {
                return Err(Error::Invalid("dts: X96 subband count".into()));
            }
        }
        for ch in xch_base..self.x96_nchannels {
            let mut n = bits.read(3)? as usize;
            if n != 0 && xch_base > 0 {
                n += xch_base - 1;
            }
            if n > self.x96_nchannels {
                return Err(Error::Invalid("dts: X96 joint index".into()));
            }
            self.joint_intensity_index[ch] = n;
        }
        for ch in xch_base..self.x96_nchannels {
            let sel = bits.read(3)? as usize;
            if sel >= 6 {
                return Err(Error::Invalid("dts: X96 scale book".into()));
            }
            self.scale_factor_sel[ch] = sel;
        }
        for ch in xch_base..self.x96_nchannels {
            self.bit_allocation_sel[ch] = bits.read(3)? as usize;
        }
        for n in 0..6 + 4 * self.x96_high_res {
            let nbits = t::quant_index_sel_nbits[n] as u32;
            for ch in xch_base..self.x96_nchannels {
                self.quant_index_sel[ch][n] = bits.read(nbits)? as usize;
            }
        }
        if exss {
            if bits.pos() > header_pos + header_size * 8 {
                return Err(Error::Invalid("dts: X96 header overflow".into()));
            }
            bits.seek(header_pos + header_size * 8)?;
        } else if self.header.crc_present {
            bits.skip(16)?;
        }
        Ok(())
    }

    fn parse_x96_subframe_header(&mut self, bits: &mut Bits, xch_base: usize) -> Result<()> {
        for ch in xch_base..self.x96_nchannels {
            for band in self.x96_subband_start..self.nsubbands[ch] {
                self.prediction_mode[ch][band] = bits.read(1)? != 0;
            }
        }
        for ch in xch_base..self.x96_nchannels {
            for band in self.x96_subband_start..self.nsubbands[ch] {
                if self.prediction_mode[ch][band] {
                    self.prediction_vq_index[ch][band] = bits.read(12)? as i32;
                }
            }
        }
        for ch in xch_base..self.x96_nchannels {
            let sel = self.bit_allocation_sel[ch];
            let mut abits = 0i32;
            for band in self.x96_subband_start..self.nsubbands[ch] {
                if sel < 7 {
                    let table = t::QUANT_INDEX_OFFSETS[5 + 2 * self.x96_high_res] + sel;
                    abits += self.quant_vlc[table]
                        .decode(bits, t::bitalloc_offsets[5 + 2 * self.x96_high_res])?;
                } else {
                    abits = bits.read(3 + self.x96_high_res as u32)? as i32;
                }
                if abits < 0 || abits > 7 + 8 * self.x96_high_res as i32 {
                    return Err(Error::Invalid("dts: X96 bit allocation".into()));
                }
                self.bit_allocation[ch][band] = abits;
            }
        }
        for ch in xch_base..self.x96_nchannels {
            let sel = self.scale_factor_sel[ch];
            let mut scale_index = 0i32;
            for band in self.x96_subband_start..self.nsubbands[ch] {
                self.scale_factors[ch][band >> 1][band & 1] =
                    self.parse_scale(bits, &mut scale_index, sel)?;
            }
        }
        for ch in xch_base..self.x96_nchannels {
            if self.joint_intensity_index[ch] != 0 {
                let sel = bits.read(3)? as usize;
                if sel == 7 {
                    return Err(Error::Invalid("dts: X96 joint scale".into()));
                }
                self.joint_scale_sel[ch] = sel;
            }
        }
        for ch in xch_base..self.x96_nchannels {
            let src = self.joint_intensity_index[ch] as i32 - 1;
            if src >= 0 {
                let sel = self.joint_scale_sel[ch];
                for band in self.nsubbands[ch]..self.nsubbands[src as usize] {
                    self.joint_scale_factors[ch][band] = self.parse_joint_scale(bits, sel)?;
                }
            }
        }
        if self.header.crc_present {
            bits.skip(16)?;
        }
        Ok(())
    }

    fn rand_x96(&mut self) -> i32 {
        self.x96_rand = 1_103_515_245u32
            .wrapping_mul(self.x96_rand)
            .wrapping_add(12_345);
        (self.x96_rand & 0x7fff_ffff) as i32 - 0x4000_0000
    }

    fn parse_x96_subframe_audio(
        &mut self,
        bits: &mut Bits,
        sf: usize,
        xch_base: usize,
        sub_pos: &mut usize,
    ) -> Result<()> {
        let nsamples = self.nsubsubframes[sf] * SUBBAND_SAMPLES;
        if *sub_pos + nsamples > self.npcmblocks {
            return Err(Error::Invalid("dts: X96 subband overflow".into()));
        }
        for ch in xch_base..self.x96_nchannels {
            for band in self.x96_subband_start..self.nsubbands[ch] {
                let scale = self.scale_factors[ch][band >> 1][band & 1];
                let alloc = self.bit_allocation[ch][band];
                let start = ADPCM_COEFFS + *sub_pos;
                match alloc {
                    0 => {
                        if scale <= 1 {
                            self.x96_subband[ch][band][start..start + nsamples].fill(0);
                        } else {
                            for n in 0..nsamples {
                                let r = self.rand_x96();
                                self.x96_subband[ch][band][start + n] = mul31(r, scale);
                            }
                        }
                    }
                    1 => {
                        let mut written = 0usize;
                        for ssf in 0..self.nsubsubframes[sf].div_ceil(2) {
                            let vq = t::high_freq_vq[bits.read(10)? as usize];
                            let count = (nsamples - ssf * 16).min(16);
                            for n in 0..count {
                                self.x96_subband[ch][band][start + written] =
                                    clip23((vq[n] as i32 * scale + (1 << 3)) >> 4);
                                written += 1;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut ofs = *sub_pos;
        for ssf in 0..self.nsubsubframes[sf] {
            for ch in xch_base..self.x96_nchannels {
                for band in self.x96_subband_start..self.nsubbands[ch] {
                    let abits = self.bit_allocation[ch][band] - 1;
                    if abits < 1 {
                        continue;
                    }
                    let mut audio = [0i32; 16];
                    self.extract_audio(bits, &mut audio, abits, ch)?;
                    let step_size = if self.bit_rate == 3 {
                        t::lossless_quant[abits as usize] as i32
                    } else {
                        t::lossy_quant[abits as usize] as i32
                    };
                    let scale = self.scale_factors[ch][band >> 1][band & 1];
                    dequantize(
                        &mut self.x96_subband[ch][band][ADPCM_COEFFS + ofs..][..SUBBAND_SAMPLES],
                        &audio[..SUBBAND_SAMPLES],
                        step_size,
                        scale,
                    );
                }
            }
            if (ssf == self.nsubsubframes[sf] - 1 || self.header.sync_ssf)
                && bits.read(16)? != 0xffff
            {
                return Err(Error::Invalid("dts: X96 DSYNC".into()));
            }
            ofs += SUBBAND_SAMPLES;
        }
        for ch in xch_base..self.x96_nchannels {
            for band in self.x96_subband_start..self.nsubbands[ch] {
                if !self.prediction_mode[ch][band] {
                    continue;
                }
                let coeff = &t::adpcm_vb[self.prediction_vq_index[ch][band] as usize];
                for j in 0..nsamples {
                    let pos = ADPCM_COEFFS + *sub_pos + j;
                    let mut pred = 0i64;
                    for i in 0..ADPCM_COEFFS {
                        pred += self.x96_subband[ch][band][pos - 1 - i] as i64 * coeff[i] as i64;
                    }
                    let x = clip23(norm(pred, 13));
                    self.x96_subband[ch][band][pos] = clip23(self.x96_subband[ch][band][pos] + x);
                }
            }
        }
        for ch in xch_base..self.x96_nchannels {
            let src = self.joint_intensity_index[ch] as i32 - 1;
            if src >= 0 {
                let src = src as usize;
                for band in self.nsubbands[ch]..self.nsubbands[src] {
                    let scale = self.joint_scale_factors[ch][band];
                    for j in 0..nsamples {
                        let idx = ADPCM_COEFFS + *sub_pos + j;
                        self.x96_subband[ch][band][idx] =
                            clip23(mul17(self.x96_subband[src][band][idx], scale));
                    }
                }
            }
        }
        *sub_pos = ofs;
        Ok(())
    }

    fn parse_x96_frame_data(&mut self, bits: &mut Bits, exss: bool, xch_base: usize) -> Result<()> {
        self.parse_x96_coding_header(bits, exss, xch_base)?;
        let mut sub_pos = 0usize;
        for sf in 0..self.nsubframes {
            self.parse_x96_subframe_header(bits, xch_base)?;
            self.parse_x96_subframe_audio(bits, sf, xch_base, &mut sub_pos)?;
        }
        for ch in xch_base..self.x96_nchannels {
            let mut active = self.nsubbands[ch];
            if self.joint_intensity_index[ch] != 0 {
                active = active.max(self.nsubbands[self.joint_intensity_index[ch] - 1]);
            }
            for band in 0..SUBBANDS_X96 {
                if band >= self.x96_subband_start && band < active {
                    for i in 0..ADPCM_COEFFS {
                        self.x96_subband[ch][band][i] =
                            self.x96_subband[ch][band][self.npcmblocks + i];
                    }
                } else {
                    self.x96_subband[ch][band].fill(0);
                }
            }
        }
        Ok(())
    }

    /// Fixed-point synthesis of the core (with optional X96 high band) into
    /// the PCM used for residual combination with XLL.
    pub fn filter_core_fixed(&mut self, x96_synth: bool) -> Result<CoreOutput> {
        let nsamples = (self.npcmblocks * PCMBLOCK_SAMPLES) << usize::from(x96_synth);
        let rate = self.sample_rate << usize::from(x96_synth);
        let mut output = CoreOutput::new();
        output.sample_rate = rate;
        output.nsamples = nsamples;
        output.ch_mask = self.ch_mask;
        if self.filter_mode != Some((x96_synth, true)) {
            for qmf in self.fixed_qmf.iter_mut() {
                qmf.reset();
            }
            self.output_history_lfe_fixed = 0;
            self.filter_mode = Some((x96_synth, true));
        }
        let window: &[i32] = if x96_synth {
            &crate::fixed_tables::fir_64bands
        } else if self.header.filter_perfect {
            &crate::fixed_tables::fir_32bands_perfect
        } else {
            &crate::fixed_tables::fir_32bands_nonperfect
        };
        for ch in 0..self.nchannels {
            let spkr = self
                .map_prm_ch_to_spkr(ch)
                .ok_or_else(|| Error::Invalid("dts: unmapped channel".into()))?;
            let mut out = vec![0i32; nsamples];
            let qmf = &mut self.fixed_qmf[ch];
            if x96_synth {
                for j in 0..self.npcmblocks {
                    let mut input = [0i32; 64];
                    for i in 0..32 {
                        input[i] = self.subband[ch][i][ADPCM_COEFFS + j];
                    }
                    if ch < self.x96_nchannels {
                        for i in 0..32 {
                            input[i] += self.x96_subband[ch][i][ADPCM_COEFFS + j];
                        }
                        for i in 32..64 {
                            input[i] = self.x96_subband[ch][i][ADPCM_COEFFS + j];
                        }
                    }
                    crate::fixed::synth64(qmf, window, &input, &mut out[j * 64..]);
                }
            } else {
                for j in 0..self.npcmblocks {
                    let mut input = [0i32; 32];
                    for i in 0..32 {
                        input[i] = self.subband[ch][i][ADPCM_COEFFS + j];
                    }
                    crate::fixed::synth32(qmf, window, &input, &mut out[j * 32..]);
                }
            }
            output.samples[spkr] = Some(out);
        }
        if self.header.lfe_present != 0 {
            let mut out = vec![0i32; nsamples];
            let nlfesamples = self.npcmblocks >> 1;
            if x96_synth {
                let start = nsamples / 2;
                crate::fixed::lfe_fir(&mut out[start..], &self.lfe, self.npcmblocks);
                let mut hist = self.output_history_lfe_fixed;
                let src = out[start..].to_vec();
                crate::fixed::lfe_x96(&mut out, &src, &mut hist, nsamples / 2);
                self.output_history_lfe_fixed = hist;
            } else {
                crate::fixed::lfe_fir(&mut out, &self.lfe, self.npcmblocks);
            }
            for n in 0..LFE_HISTORY {
                self.lfe[n] = self.lfe[nlfesamples + n];
            }
            output.samples[5] = Some(out);
        }
        Ok(output)
    }

    pub(crate) fn filter_frame(&mut self) -> Result<(Vec<f32>, usize, usize)> {
        let x96 = self.has_x96();
        let nsamples = (self.npcmblocks * PCMBLOCK_SAMPLES) << usize::from(x96);
        let mut present = [false; 28];
        let mut zeroed = [false; 28];
        let ensure_plane = |planes: &mut [Vec<f32>; 28],
                            present: &[bool; 28],
                            zeroed: &mut [bool; 28],
                            idx: usize| {
            if !present[idx] && !zeroed[idx] {
                planes[idx].resize(nsamples, 0.0);
                planes[idx][..nsamples].fill(0.0);
                zeroed[idx] = true;
            }
        };
        if self.float_filter_mode != Some(x96) {
            for qmf in self.qmf.iter_mut() {
                *qmf = Qmf::new();
            }
            self.output_history_lfe_float = 0.0;
            self.float_filter_mode = Some(x96);
        }
        let window = if x96 {
            &t::fir_64bands[..]
        } else if self.header.filter_perfect {
            &t::fir_32bands_perfect[..]
        } else {
            &t::fir_32bands_nonperfect[..]
        };

        for ch in 0..self.nchannels {
            let plane = self
                .map_prm_ch_to_spkr(ch)
                .ok_or_else(|| Error::Invalid("dts: unmapped channel".into()))?;
            if plane >= 28 {
                return Err(Error::Invalid("dts: unsupported speaker".into()));
            }
            present[plane] = true;
            self.planes[plane].resize(nsamples, 0.0);
            let samples = &self.subband[ch];
            let qmf = &mut self.qmf[ch];
            if x96 {
                let high = if ch < self.x96_nchannels {
                    Some(&self.x96_subband[ch])
                } else {
                    None
                };
                for j in 0..self.npcmblocks {
                    let mut input = [0.0f32; 64];
                    for i in 0..64usize {
                        let sign = i.wrapping_sub(1) & 2 != 0;
                        let value = if i < 32 {
                            let lo = samples[i][ADPCM_COEFFS + j] as f32;
                            let hi = high.map_or(0.0, |h| h[i][ADPCM_COEFFS + j] as f32);
                            lo + hi
                        } else {
                            high.map_or(0.0, |h| h[i][ADPCM_COEFFS + j] as f32)
                        };
                        input[i] = if sign { -value } else { value };
                    }
                    synth_block64(
                        &self.imdct64,
                        qmf,
                        window,
                        &input,
                        &mut self.planes[plane][j * 64..][..64],
                    );
                }
            } else {
                for j in 0..self.npcmblocks {
                    let mut input = [0.0f32; 32];
                    for i in 0..32 {
                        let v = samples[i][ADPCM_COEFFS + j] as f32;
                        input[i] = if (i.wrapping_sub(1)) & 2 != 0 { -v } else { v };
                    }
                    synth_block(
                        &self.imdct,
                        qmf,
                        window,
                        &input,
                        &mut self.planes[plane][j * 32..][..32],
                    );
                }
            }
        }

        if self.header.lfe_present != 0 {
            let dec_select = self.header.lfe_present == 1;
            let coeff = if dec_select {
                &t::lfe_fir_128[..]
            } else {
                &t::lfe_fir_64[..]
            };
            self.planes[5].resize(nsamples, 0.0);
            if x96 {
                let half = nsamples / 2;
                lfe_fir(
                    &mut self.planes[5][half..nsamples],
                    &self.lfe,
                    coeff,
                    self.npcmblocks,
                    dec_select,
                );
                let tail = nsamples - half;
                self.lfe_scratch.resize(tail, 0.0);
                self.lfe_scratch
                    .copy_from_slice(&self.planes[5][half..nsamples]);
                let mut hist = self.output_history_lfe_float;
                lfe_x96(
                    &mut self.planes[5][..nsamples],
                    &self.lfe_scratch[..tail],
                    &mut hist,
                );
                self.output_history_lfe_float = hist;
            } else {
                lfe_fir(
                    &mut self.planes[5][..nsamples],
                    &self.lfe,
                    coeff,
                    self.npcmblocks,
                    dec_select,
                );
            }
            let nlfesamples = self.npcmblocks >> (if dec_select { 2 } else { 1 });
            for n in 0..LFE_HISTORY {
                self.lfe[n] = self.lfe[nlfesamples + n];
            }
            present[5] = true;
        }

        // Undo embedded XCH downmix.
        if self.header.es_format && self.ext_audio_mask & CORE_EXT_XCH != 0 && self.audio_mode >= 8
        {
            ensure_plane(&mut self.planes, &present, &mut zeroed, 3);
            ensure_plane(&mut self.planes, &present, &mut zeroed, 4);
            ensure_plane(&mut self.planes, &present, &mut zeroed, 6);
            let (left, right) = self.planes.split_at_mut(6);
            let cs = &right[0][..nsamples];
            let (p3_lo, p4_hi) = left.split_at_mut(4);
            let p3 = &mut p3_lo[3][..nsamples];
            let p4 = &mut p4_hi[0][..nsamples];
            for n in 0..nsamples {
                p3[n] -= cs[n] * std::f32::consts::FRAC_1_SQRT_2;
                p4[n] -= cs[n] * std::f32::consts::FRAC_1_SQRT_2;
            }
        }
        // Undo embedded XXCH downmix.
        if self.ext_audio_mask & (CORE_EXT_XXCH | EXSS_EXT_XXCH) != 0 && self.xxch_dmix_embedded {
            let scale_inv = self.xxch_dmix_scale_inv as f32 * (1.0 / (1 << 16) as f32);
            let xch_base = t::channels[self.audio_mode] as usize;
            let mut coeff_ptr = 0usize;
            for ch in xch_base..self.nchannels {
                let src = self
                    .map_prm_ch_to_spkr(ch)
                    .ok_or_else(|| Error::Invalid("dts: unmapped XXCH channel".into()))?;
                if src >= 28 {
                    return Err(Error::Invalid("dts: unsupported XXCH speaker".into()));
                }
                for spkr in 0..self.xxch_mask_nbits {
                    if self.xxch_dmix_mask[ch - xch_base] & (1 << spkr) != 0 {
                        let coeff = self.xxch_dmix_coeff[coeff_ptr];
                        coeff_ptr += 1;
                        if coeff != 0 {
                            let gain = coeff as f32 * (-1.0 / (1 << 15) as f32);
                            ensure_plane(&mut self.planes, &present, &mut zeroed, src);
                            ensure_plane(&mut self.planes, &present, &mut zeroed, spkr);
                            if src == spkr {
                                for n in 0..nsamples {
                                    let v = self.planes[spkr][n];
                                    self.planes[spkr][n] = v + v * gain;
                                }
                            } else if src < spkr {
                                let (lo, hi) = self.planes.split_at_mut(spkr);
                                let source = &lo[src][..nsamples];
                                let dst = &mut hi[0][..nsamples];
                                for n in 0..nsamples {
                                    dst[n] += source[n] * gain;
                                }
                            } else {
                                let (lo, hi) = self.planes.split_at_mut(src);
                                let dst = &mut lo[spkr][..nsamples];
                                let source = &hi[0][..nsamples];
                                for n in 0..nsamples {
                                    dst[n] += source[n] * gain;
                                }
                            }
                        }
                    }
                }
            }
            for spkr in 0..self.xxch_mask_nbits {
                if self.xxch_core_mask & (1 << spkr) != 0 {
                    ensure_plane(&mut self.planes, &present, &mut zeroed, spkr);
                    for n in 0..nsamples {
                        self.planes[spkr][n] *= scale_inv;
                    }
                }
            }
        }

        if self.ext_audio_mask & (CORE_EXT_XXCH | CORE_EXT_XCH | EXSS_EXT_XXCH) == 0 {
            if (self.header.sumdiff_front && self.audio_mode > 0) || self.audio_mode == 3 {
                ensure_plane(&mut self.planes, &present, &mut zeroed, 1);
                ensure_plane(&mut self.planes, &present, &mut zeroed, 2);
                let (lo, hi) = self.planes.split_at_mut(2);
                butterflies(&mut lo[1][..nsamples], &mut hi[0][..nsamples]);
            }
            if self.header.sumdiff_surround && self.audio_mode >= 8 {
                ensure_plane(&mut self.planes, &present, &mut zeroed, 3);
                ensure_plane(&mut self.planes, &present, &mut zeroed, 4);
                let (lo, hi) = self.planes.split_at_mut(4);
                butterflies(&mut lo[3][..nsamples], &mut hi[0][..nsamples]);
            }
        }

        // WAV channel order: walk the WAV speaker indices in ascending order
        // and take the DTS speaker mapped to each.
        let out_channels = present.iter().filter(|&&p| p).count();
        let mut out = vec![0.0f32; nsamples * out_channels];
        let mut c = 0;
        for wav_ch in 0..18 {
            let Some(spkr) = (0..28).find(|&s| DCA2WAV[s] == wav_ch && present[s]) else {
                continue;
            };
            for n in 0..nsamples {
                out[n * out_channels + c] = self.planes[spkr][n];
            }
            c += 1;
        }
        Ok((out, nsamples, out_channels))
    }
}

fn dequantize(out: &mut [i32], audio: &[i32], step_size: i32, scale: i32) {
    let mut step_scale = step_size as i64 * scale as i64;
    let mut shift = 0i32;
    if step_scale > (1 << 23) {
        shift = 64 - (step_scale >> 23).leading_zeros() as i32;
        step_scale >>= shift;
    }
    let bits = 22 - shift;
    for (o, &a) in out.iter_mut().zip(audio) {
        *o = clip23(norm(a as i64 * step_scale, bits));
    }
}

fn inverse_adpcm<const N: usize>(
    samples: &mut [[i32; CAP]; N],
    vq_index: &[i32],
    prediction_mode: &[bool],
    ofs: usize,
    len: usize,
) {
    for band in 0..N {
        if !prediction_mode[band] {
            continue;
        }
        let coeff = &t::adpcm_vb[vq_index[band] as usize];
        let data = &mut samples[band];
        for j in 0..len {
            let pos = ADPCM_COEFFS + ofs + j;
            let mut pred = 0i64;
            for i in 0..ADPCM_COEFFS {
                pred += data[pos - 1 - i] as i64 * coeff[i] as i64;
            }
            let x = clip23(norm(pred, 13));
            data[pos] = clip23(data[pos] + x);
        }
    }
}

fn synth_block(imdct: &Imdct32, qmf: &mut Qmf, window: &[f32], input: &[f32; 32], out: &mut [f32]) {
    let base = qmf.offset;
    let mut time = [0.0f32; 32];
    imdct.transform(input, &mut time);
    qmf.hist1[base..base + 32].copy_from_slice(&time);

    let scale = 1.0f32 / (1 << 17) as f32;
    for i in 0..16 {
        let mut a = qmf.hist2[i];
        let mut b = qmf.hist2[i + 16];
        let mut c = 0.0f32;
        let mut d = 0.0f32;
        let mut j = 0usize;
        while j < 512 - base {
            a += window[i + j] * (-qmf.hist1[base + 15 - i + j]);
            b += window[i + j + 16] * qmf.hist1[base + i + j];
            c += window[i + j + 32] * qmf.hist1[base + 16 + i + j];
            d += window[i + j + 48] * qmf.hist1[base + 31 - i + j];
            j += 64;
        }
        while j < 512 {
            a += window[i + j] * (-qmf.hist1[base + 15 - i + j - 512]);
            b += window[i + j + 16] * qmf.hist1[base + i + j - 512];
            c += window[i + j + 32] * qmf.hist1[base + 16 + i + j - 512];
            d += window[i + j + 48] * qmf.hist1[base + 31 - i + j - 512];
            j += 64;
        }
        out[i] = a * scale;
        out[i + 16] = b * scale;
        qmf.hist2[i] = c;
        qmf.hist2[i + 16] = d;
    }
    qmf.offset = (base + 512 - 32) & 511;
}

fn synth_block64(
    imdct: &Imdct64,
    qmf: &mut Qmf,
    window: &[f32],
    input: &[f32; 64],
    out: &mut [f32],
) {
    let base = qmf.offset;
    let mut time = [0.0f32; 64];
    imdct.transform(input, &mut time);
    qmf.hist1[base..base + 64].copy_from_slice(&time);

    let scale = 1.0f32 / (1 << 16) as f32;
    for i in 0..32 {
        let mut a = qmf.hist2[i];
        let mut b = qmf.hist2[i + 32];
        let mut c = 0.0f32;
        let mut d = 0.0f32;
        let mut j = 0usize;
        while j < 1024 - base {
            a += window[i + j] * (-qmf.hist1[base + 31 - i + j]);
            b += window[i + j + 32] * qmf.hist1[base + i + j];
            c += window[i + j + 64] * qmf.hist1[base + 32 + i + j];
            d += window[i + j + 96] * qmf.hist1[base + 63 - i + j];
            j += 128;
        }
        while j < 1024 {
            a += window[i + j] * (-qmf.hist1[base + 31 - i + j - 1024]);
            b += window[i + j + 32] * qmf.hist1[base + i + j - 1024];
            c += window[i + j + 64] * qmf.hist1[base + 32 + i + j - 1024];
            d += window[i + j + 96] * qmf.hist1[base + 63 - i + j - 1024];
            j += 128;
        }
        out[i] = a * scale;
        out[i + 32] = b * scale;
        qmf.hist2[i] = c;
        qmf.hist2[i + 32] = d;
    }
    qmf.offset = (base + 1024 - 64) & 1023;
}

fn lfe_x96(dst: &mut [f32], src: &[f32], hist: &mut f32) {
    let mut prev = *hist;
    for (i, &sample) in src.iter().enumerate() {
        let a = 0.25f32 * sample + 0.75f32 * prev;
        let b = 0.75f32 * sample + 0.25f32 * prev;
        prev = sample;
        dst[2 * i] = a;
        dst[2 * i + 1] = b;
    }
    *hist = prev;
}

fn lfe_fir(out: &mut [f32], history: &[i32], coeff: &[f32], npcmblocks: usize, dec_select: bool) {
    let factor = if dec_select { 128 } else { 64 };
    let ncoeffs = if dec_select { 4 } else { 8 };
    let nlfesamples = npcmblocks >> (if dec_select { 2 } else { 1 });
    for i in 0..nlfesamples {
        for j in 0..factor / 2 {
            let mut a = 0.0f32;
            let mut b = 0.0f32;
            for k in 0..ncoeffs {
                let sample = history[LFE_HISTORY + i - k] as f32;
                a += coeff[j * ncoeffs + k] * sample;
                b += coeff[255 - j * ncoeffs - k] * sample;
            }
            out[i * factor + j] = a;
            out[i * factor + factor / 2 + j] = b;
        }
    }
}

fn butterflies(v1: &mut [f32], v2: &mut [f32]) {
    for (a, b) in v1.iter_mut().zip(v2.iter_mut()) {
        let t = *a - *b;
        *a += *b;
        *b = t;
    }
}

/// Parse a core frame header from a converted (16-bit big-endian) buffer.
#[allow(clippy::field_reassign_with_default)]
pub fn parse_header(data: &[u8]) -> Result<Header> {
    if data.len() < 18 {
        return Err(Error::Invalid("dts: short frame header".into()));
    }
    let mut bits = Bits::new(data);
    if bits.read(32)? != CORE_SYNC {
        return Err(Error::Invalid("dts: bad core sync".into()));
    }
    let mut h = Header::default();
    h.normal_frame = bits.read(1)? != 0;
    h.deficit_samples = bits.read(5)? as u8 + 1;
    if h.deficit_samples != PCMBLOCK_SAMPLES as u8 {
        return Err(Error::Invalid("dts: unsupported deficit samples".into()));
    }
    h.crc_present = bits.read(1)? != 0;
    h.npcmblocks = bits.read(7)? as u8 + 1;
    if h.npcmblocks & 7 != 0 {
        return Err(Error::Invalid("dts: bad PCM block count".into()));
    }
    h.frame_size = bits.read(14)? as u16 + 1;
    if h.frame_size < 96 {
        return Err(Error::Invalid("dts: bad frame size".into()));
    }
    h.audio_mode = bits.read(6)? as u8;
    if h.audio_mode as usize >= CHANNEL_MASKS.len() {
        return Err(Error::Unsupported("dts: unsupported audio mode".into()));
    }
    let sr_code = bits.read(4)? as usize;
    h.sample_rate = SAMPLE_RATES[sr_code];
    if h.sample_rate == 0 {
        return Err(Error::Invalid("dts: bad sample rate".into()));
    }
    let br_code = bits.read(5)? as usize;
    h.bit_rate = t::bit_rates[br_code];
    if bits.read(1)? != 0 {
        return Err(Error::Invalid("dts: reserved header bit set".into()));
    }
    h.drc_present = bits.read(1)? != 0;
    h.ts_present = bits.read(1)? != 0;
    h.aux_present = bits.read(1)? != 0;
    let _hdcd = bits.read(1)?;
    h.ext_audio_type = bits.read(3)? as u8;
    h.ext_audio_present = bits.read(1)? != 0;
    h.sync_ssf = bits.read(1)? != 0;
    h.lfe_present = bits.read(2)? as u8;
    if h.lfe_present == 3 {
        return Err(Error::Invalid("dts: invalid LFE flag".into()));
    }
    h.predictor_history = bits.read(1)? != 0;
    if h.crc_present {
        bits.skip(16)?;
    }
    h.filter_perfect = bits.read(1)? != 0;
    let _encoder_rev = bits.read(4)?;
    let _copy_hist = bits.read(2)?;
    let pcmr_code = bits.read(3)? as usize;
    h.pcm_bits = PCM_BITS[pcmr_code];
    if h.pcm_bits == 0 {
        return Err(Error::Invalid("dts: invalid PCM resolution".into()));
    }
    h.es_format = pcmr_code & 1 != 0;
    h.sumdiff_front = bits.read(1)? != 0;
    h.sumdiff_surround = bits.read(1)? != 0;
    let _dn_code = bits.read(4)?;
    Ok(h)
}

/// Convert a raw DTS packet of any bitstream variant into big-endian 16-bit
/// form. Returns `None` when no sync word is present.
pub fn normalize(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 {
        return None;
    }
    let marker = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    match marker {
        CORE_SYNC | SUBSTREAM_SYNC => Some(data.to_vec()),
        CORE_SYNC_LE => {
            let mut out = data.to_vec();
            let (words, _) = out.as_chunks_mut::<2>();
            for word in words {
                word.swap(0, 1);
            }
            Some(out)
        }
        CORE_14B_BE | CORE_14B_LE => {
            let mut out = Vec::with_capacity(data.len());
            let mut acc = 0u32;
            let mut nbits = 0u32;
            let (words, _) = data.as_chunks::<2>();
            for word in words {
                let v = if marker == CORE_14B_BE {
                    u16::from_be_bytes([word[0], word[1]])
                } else {
                    u16::from_le_bytes([word[0], word[1]])
                };
                acc = (acc << 14) | (v & 0x3fff) as u32;
                nbits += 14;
                while nbits >= 8 {
                    nbits -= 8;
                    out.push((acc >> nbits) as u8);
                }
            }
            if nbits > 0 {
                out.push((acc << (8 - nbits)) as u8);
            }
            Some(out)
        }
        _ => None,
    }
}

pub(crate) fn normalize_cow(data: &[u8]) -> Option<std::borrow::Cow<'_, [u8]>> {
    if data.len() < 4 {
        return None;
    }
    let marker = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    match marker {
        CORE_SYNC | SUBSTREAM_SYNC => Some(std::borrow::Cow::Borrowed(data)),
        _ => normalize(data).map(std::borrow::Cow::Owned),
    }
}
