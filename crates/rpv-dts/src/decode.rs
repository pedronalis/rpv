//! DTS Coherent Acoustics core decoder.
//!
//! This follows the core decoding chain of ETSI TS 102 114: frame header,
//! primary audio coding header, per-subframe side information, subband
//! ADPCM/VQ sample reconstruction, inverse ADPCM, joint intensity coding,
//! LFE interpolation and the 32-band QMF synthesis bank. The integer paths
//! keep the reference decoder's 23-bit sample scaling; the synthesis bank is
//! evaluated in float exactly like the oracle's default output format.

use crate::bits::Bits;
use crate::huff::Huffman;
use crate::imdct::Imdct32;
use crate::tables as t;
use rpv_core::{Error, Result};

const CHANNELS: usize = 7;
const SUBBANDS: usize = 32;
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
    0x16, // 2F1R: L R Cs
    0x17, // 3F1R: C L R Cs
    0x1c, // 2F2R: L R Ls Rs
    0x1d, // 3F2R: C L R Ls Rs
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
    prediction_mode: [[bool; SUBBANDS]; CHANNELS],
    prediction_vq_index: [[i32; SUBBANDS]; CHANNELS],
    bit_allocation: [[i32; SUBBANDS]; CHANNELS],
    transition_mode: [[[i32; SUBBANDS]; CHANNELS]; 16],
    scale_factors: [[[i32; 2]; SUBBANDS]; CHANNELS],
    joint_scale_sel: [usize; CHANNELS],
    joint_scale_factors: [[i32; SUBBANDS]; CHANNELS],
    subband: [[[i32; CAP]; SUBBANDS]; CHANNELS],
    lfe: [i32; LFE_HISTORY + 64],
    qmf: [Qmf; CHANNELS],
    imdct: Imdct32,
    quant_vlc: Vec<Huffman>,
    bitalloc_vlc: Vec<Huffman>,
    scale_vlc: Vec<Huffman>,
    tmode_vlc: Vec<Huffman>,
    /// Downmix coefficients declared in the core auxiliary data, if any.
    pub downmix: Option<Downmix>,
}

impl CoreDecoder {
    pub fn new() -> Self {
        Self {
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
            prediction_mode: [[false; SUBBANDS]; CHANNELS],
            prediction_vq_index: [[0; SUBBANDS]; CHANNELS],
            bit_allocation: [[0; SUBBANDS]; CHANNELS],
            transition_mode: [[[0; SUBBANDS]; CHANNELS]; 16],
            scale_factors: [[[0; 2]; SUBBANDS]; CHANNELS],
            joint_scale_sel: [0; CHANNELS],
            joint_scale_factors: [[0; SUBBANDS]; CHANNELS],
            subband: [[[0; CAP]; SUBBANDS]; CHANNELS],
            lfe: [0; LFE_HISTORY + 64],
            qmf: std::array::from_fn(|_| Qmf::new()),
            imdct: Imdct32::new(),
            quant_vlc: huff_set(&t::QUANT_INDEX_VLC),
            bitalloc_vlc: huff_set(&t::BIT_ALLOCATION_VLC),
            scale_vlc: huff_set(&t::SCALE_FACTOR_VLC),
            tmode_vlc: huff_set(&t::TRANSITION_MODE_VLC),
            downmix: None,
        }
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
    }

    /// Parse and decode one complete core frame at the start of `data`.
    /// Returns the decoded interleaved float samples and the samples per channel.
    pub fn decode_frame(&mut self, data: &[u8]) -> Result<(Vec<f32>, usize, usize)> {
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

        if !header.predictor_history {
            self.erase_adpcm_history();
        }

        let mut bits = Bits::new(data);
        bits.skip(104 + if header.crc_present { 16 } else { 0 })?;
        self.parse_frame_data(&mut bits, 0)?;
        self.parse_optional_info(&mut bits)?;

        let size = (header.frame_size as usize).min(data.len());
        let _ = bits.seek(size * 8);

        self.filter_frame()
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

    fn parse_coding_header(&mut self, bits: &mut Bits, xch_base: usize) -> Result<()> {
        self.nsubframes = bits.read(4)? as usize + 1;
        self.nchannels = bits.read(3)? as usize + 1;
        if self.nchannels != t::channels[self.audio_mode] as usize {
            return Err(Error::Invalid("dts: invalid primary channel count".into()));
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
            let n = bits.read(3)? as usize;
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
        if self.header.crc_present {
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

    fn parse_subframe_header(&mut self, bits: &mut Bits, sf: usize) -> Result<()> {
        self.nsubsubframes[sf] = bits.read(2)? as usize + 1;
        bits.skip(3)?;

        for ch in 0..self.nchannels {
            for band in 0..self.nsubbands[ch] {
                self.prediction_mode[ch][band] = bits.read(1)? != 0;
            }
        }
        for ch in 0..self.nchannels {
            for band in 0..self.nsubbands[ch] {
                if self.prediction_mode[ch][band] {
                    self.prediction_vq_index[ch][band] = bits.read(12)? as i32;
                }
            }
        }
        for ch in 0..self.nchannels {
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
        for ch in 0..self.nchannels {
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
        for ch in 0..self.nchannels {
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
        for ch in 0..self.nchannels {
            if self.joint_intensity_index[ch] != 0 {
                let sel = bits.read(3)? as usize;
                if sel == 7 {
                    return Err(Error::Invalid("dts: invalid joint scale code book".into()));
                }
                self.joint_scale_sel[ch] = sel;
            }
        }
        for ch in 0..self.nchannels {
            let src_ch = self.joint_intensity_index[ch] as i32 - 1;
            if src_ch >= 0 {
                let src_ch = src_ch as usize;
                let sel = self.joint_scale_sel[ch];
                for band in self.nsubbands[ch]..self.nsubbands[src_ch] {
                    self.joint_scale_factors[ch][band] = self.parse_joint_scale(bits, sel)?;
                }
            }
        }
        if self.header.drc_present {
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
                    *value = self.quant_vlc[table].decode(bits, 0)?;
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
        sub_pos: &mut usize,
        lfe_pos: &mut usize,
    ) -> Result<()> {
        let nsamples = self.nsubsubframes[sf] * SUBBAND_SAMPLES;
        if *sub_pos + nsamples > self.npcmblocks {
            return Err(Error::Invalid("dts: subband sample overflow".into()));
        }
        let mut vq_index = [[0i32; SUBBANDS]; CHANNELS];

        for ch in 0..self.nchannels {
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

        if self.header.lfe_present != 0 {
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
            for ch in 0..self.nchannels {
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

        for ch in 0..self.nchannels {
            inverse_adpcm(
                &mut self.subband[ch],
                &self.prediction_vq_index[ch],
                &self.prediction_mode[ch],
                *sub_pos,
                nsamples,
            );
        }

        for ch in 0..self.nchannels {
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

    fn parse_frame_data(&mut self, bits: &mut Bits, xch_base: usize) -> Result<()> {
        self.parse_coding_header(bits, xch_base)?;
        let mut sub_pos = 0usize;
        let mut lfe_pos = LFE_HISTORY;
        for sf in 0..self.nsubframes {
            self.parse_subframe_header(bits, sf)?;
            self.parse_subframe_audio(bits, sf, &mut sub_pos, &mut lfe_pos)?;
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

    fn parse_optional_info(&mut self, bits: &mut Bits) -> Result<()> {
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
        // Core extensions (XCh, XXCH, X96) are validated by the header but
        // intentionally not decoded: this decoder exposes the core channel
        // set, and DTS-HD extension sub-streams after the core frame are
        // ignored by the caller.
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

    fn filter_frame(&mut self) -> Result<(Vec<f32>, usize, usize)> {
        let nsamples = self.npcmblocks * PCMBLOCK_SAMPLES;
        let mut planes: [[f32; 128 * 32]; 8] = [[0.0; 128 * 32]; 8];
        let mut present = [false; 8];
        let window = if self.header.filter_perfect {
            &t::fir_32bands_perfect[..]
        } else {
            &t::fir_32bands_nonperfect[..]
        };

        for ch in 0..self.nchannels {
            let spkr = CH_TO_SPKR[self.audio_mode][ch];
            if spkr < 0 {
                return Err(Error::Invalid("dts: unmapped channel".into()));
            }
            let plane = spkr as usize;
            if plane >= 8 {
                return Err(Error::Invalid("dts: unsupported speaker".into()));
            }
            present[plane] = true;
            let samples = &self.subband[ch];
            let qmf = &mut self.qmf[ch];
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
                    &mut planes[plane][j * 32..][..32],
                );
            }
        }

        if self.header.lfe_present != 0 {
            let dec_select = self.header.lfe_present == 1;
            let coeff = if dec_select {
                &t::lfe_fir_128[..]
            } else {
                &t::lfe_fir_64[..]
            };
            let plane = &mut planes[5];
            lfe_fir(
                &mut plane[..nsamples],
                &self.lfe,
                coeff,
                self.npcmblocks,
                dec_select,
            );
            let nlfesamples = self.npcmblocks >> (if dec_select { 2 } else { 1 });
            for n in 0..LFE_HISTORY {
                self.lfe[n] = self.lfe[nlfesamples + n];
            }
            present[5] = true;
        }

        if (self.header.sumdiff_front && self.audio_mode > 0) || self.audio_mode == 3 {
            let (lo, hi) = planes.split_at_mut(2);
            butterflies(&mut lo[1][..nsamples], &mut hi[0][..nsamples]);
        }
        if self.header.sumdiff_surround && self.audio_mode >= 8 {
            let (lo, hi) = planes.split_at_mut(4);
            butterflies(&mut lo[3][..nsamples], &mut hi[0][..nsamples]);
        }

        // WAV channel order for the core layouts: walk the WAV speaker
        // indices in ascending order and take the DTS speaker mapped to each.
        let out_channels = present.iter().filter(|&&p| p).count();
        let mut out = vec![0.0f32; nsamples * out_channels];
        let mut c = 0;
        for wav_ch in 0..18 {
            let Some(spkr) = (0..8).find(|&s| DCA2WAV[s] == wav_ch && present[s]) else {
                continue;
            };
            for n in 0..nsamples {
                out[n * out_channels + c] = planes[spkr][n];
            }
            c += 1;
        }
        Ok((out, nsamples, out_channels))
    }
}

impl Default for CoreDecoder {
    fn default() -> Self {
        Self::new()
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

fn inverse_adpcm(
    samples: &mut [[i32; CAP]; SUBBANDS],
    vq_index: &[i32; SUBBANDS],
    prediction_mode: &[bool; SUBBANDS],
    ofs: usize,
    len: usize,
) {
    for band in 0..SUBBANDS {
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
