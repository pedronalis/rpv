//! Windows Media Audio version 1 and 2 decoder (`wmav1`, `wmav2`).
//!
//! The codec parameters come from the container: sample rate, channels (one or two), the
//! average bit rate and the block alignment of the `WAVEFORMATEX`, plus the extradata flags
//! word (exponent coding, bit reservoir, variable block length). Each packet holds one
//! superframe of `block_align` bytes. With the bit reservoir a superframe carries a header
//! (frame count and the bit length of the frame that started in the previous superframe)
//! and frames cross superframe boundaries; without it a superframe is exactly one frame.
//!
//! A frame is `2^frame_len_bits` samples per channel, split into MDCT blocks of 128 to 2048
//! coefficients. Each block codes the spectral envelope (exponents) either as ten LSP
//! coefficients or as Huffman-coded band deltas, then run/level Huffman coded spectral
//! values, optional perceptual noise substitution of high bands, optional mid/side stereo,
//! an inverse MDCT and sine-window overlap-add.
//!
//! The output follows FFmpeg's `wmav1`/`wmav2` decoders: the first two frames of a stream
//! (its MDCT delay) are discarded, and [`Decoder::finish`] produces the extra frame of
//! overlap tail at end of stream. Floating point evaluation order matches the reference; the
//! residual differences come from the FFT and fused multiply-add rounding and measured at
//! most `3.6e-7` at full scale against FFmpeg (see `tests/oracle.rs`).
//!
//! Corrupt input yields [`Error::Invalid`] (including non-finite output) and the decoder
//! stays usable. WMA version 1 streams that combine variable block lengths with VLC
//! exponents are [`Error::Unsupported`]: the reference decoder derives their band layout
//! from tables it never fills, so there is no defined output to reproduce. A frame spanning
//! a whole superframe is decoded with its saved length counted in bytes; FFmpeg counts the
//! bytes as bits there and loses those frames.

#![forbid(unsafe_code)]
// The band loops mirror the reference indexing across several parallel arrays.
#![allow(clippy::needless_range_loop)]

pub mod lossless;
pub mod pro;
mod pro_tables;
#[doc(hidden)]
pub mod tables;
pub mod voice;
mod voice_tables;

use rpv_core::{
    AudioCoding, AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo,
};
use rpv_dsp::Imdct;
use std::collections::VecDeque;
use tables::{
    COEF_TABLES, CoefTable, EXPONENT_BAND_22050, EXPONENT_BAND_32000, EXPONENT_BAND_44100,
    HGAIN_HUFFTAB, LSP_CODEBOOK, POW_TAB, SCALE_BITS, SCALE_CODES,
};

const BLOCK_MIN_BITS: u32 = 7;
const BLOCK_MAX_SIZE: usize = 1 << 11;
const BLOCK_NB_SIZES: usize = 5;
const HIGH_BAND_MAX_SIZE: usize = 16;
const NB_LSP_COEFS: usize = 10;
const MAX_CODED_SUPERFRAME_SIZE: usize = 32768;
const NOISE_TAB_SIZE: usize = 8192;
const LSP_POW_BITS: u32 = 7;
const MAX_CHANNELS: usize = 2;
/// The reference bit reader caches 25 bits; longer superframe offsets are not decodable.
const MIN_CACHE_BITS: u32 = 25;

const CRITICAL_FREQS: [u32; 25] = [
    100, 200, 300, 400, 510, 630, 770, 920, 1080, 1270, 1480, 1720, 2000, 2320, 2700, 3150, 3700,
    4400, 5300, 6400, 7700, 9500, 12000, 15500, 24500,
];

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("WMA {what}"))
}

/// Floor of log2, zero for zero (`av_log2`).
fn log2(value: u32) -> u32 {
    31 - (value | 1).leading_zeros()
}

/// Most-significant-bit-first reader limited to `end` bits.
pub(crate) struct Bits<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) pos: usize,
    pub(crate) end: usize,
    /// Bits a lenient reader may run past `end`; zero for a strict reader.
    slack: usize,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8], end: usize) -> Self {
        Self {
            data,
            pos: 0,
            end: end.min(data.len() * 8),
            slack: 0,
        }
    }

    /// A reader that, like FFmpeg's checked reader, never fails: past `end` it returns the
    /// bytes that follow in `data` (zero beyond it) and stops advancing 8 bits past `end`.
    /// Decoders whose reference reads a truncated frame this way use it to match the output.
    pub(crate) fn lenient(data: &'a [u8], end: usize) -> Self {
        Self {
            slack: 8,
            ..Self::new(data, end)
        }
    }

    fn lenient_read(&mut self, count: u32) -> u32 {
        let mut value = 0u64;
        for at in self.pos..self.pos + count as usize {
            let bit = self
                .data
                .get(at >> 3)
                .map_or(0, |byte| (byte >> (7 - (at & 7))) & 1);
            value = (value << 1) | u64::from(bit);
        }
        self.pos = (self.pos + count as usize).min(self.end + self.slack);
        value as u32
    }

    pub(crate) fn left(&self) -> usize {
        self.end.saturating_sub(self.pos)
    }

    pub(crate) fn bit(&mut self) -> Result<u32> {
        if self.slack > 0 && self.pos >= self.end {
            return Ok(self.lenient_read(1));
        }
        if self.pos >= self.end {
            return Err(invalid("frame ends inside a field"));
        }
        let bit = (self.data[self.pos >> 3] >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(u32::from(bit))
    }

    pub(crate) fn read(&mut self, count: u32) -> Result<u32> {
        if self.slack > 0 && count as usize > self.left() {
            return Ok(self.lenient_read(count));
        }
        if count as usize > self.left() {
            return Err(invalid("frame ends inside a field"));
        }
        let mut value = 0u64;
        let mut need = count;
        while need > 0 {
            let byte = u32::from(self.data[self.pos >> 3]);
            let used = (self.pos & 7) as u32;
            let take = (8 - used).min(need);
            let bits = (byte >> (8 - used - take)) & ((1 << take) - 1);
            value = (value << take) | u64::from(bits);
            self.pos += take as usize;
            need -= take;
        }
        Ok(value as u32)
    }

    pub(crate) fn skip(&mut self, count: usize) -> Result<()> {
        if self.slack > 0 && count > self.left() {
            self.pos = (self.pos + count).min(self.end + self.slack);
            return Ok(());
        }
        if count > self.left() {
            return Err(invalid("frame ends inside a field"));
        }
        self.pos += count;
        Ok(())
    }

    pub(crate) fn align(&mut self) {
        self.pos = (self.pos + 7) & !7;
    }
}

const LEAF: u32 = 1 << 31;

/// Prefix code decoder: a binary tree walked one bit at a time. Child `0` is "no code".
pub(crate) struct Vlc {
    nodes: Vec<[u32; 2]>,
}

impl Vlc {
    /// `codes` yields `(code, length, symbol)`; zero-length entries are unused symbols.
    fn new(codes: impl IntoIterator<Item = (u32, u8, u32)>) -> Self {
        let mut nodes = vec![[0u32; 2]];
        for (code, len, symbol) in codes {
            let mut node = 0usize;
            for at in (0..u32::from(len)).rev() {
                let bit = ((code >> at) & 1) as usize;
                if at == 0 {
                    debug_assert_eq!(nodes[node][bit], 0, "prefix conflict");
                    nodes[node][bit] = LEAF | symbol;
                } else {
                    let next = nodes[node][bit];
                    debug_assert_eq!(next & LEAF, 0, "prefix conflict");
                    node = if next == 0 {
                        nodes.push([0; 2]);
                        let index = nodes.len() - 1;
                        nodes[node][bit] = index as u32;
                        index
                    } else {
                        next as usize
                    };
                }
            }
        }
        Self { nodes }
    }

    /// Canonical code from lengths alone, as the reference builds its tables: entry `i`
    /// (symbol `i`) takes the next code of its length in list order, left aligned.
    pub(crate) fn from_lengths(lens: impl IntoIterator<Item = u8>) -> Self {
        let mut next = 0u64;
        Self::new(lens.into_iter().enumerate().map(|(symbol, len)| {
            let shift = 32 - u32::from(len);
            let code = (next >> shift) as u32;
            next += 1 << shift;
            (code, len, symbol as u32)
        }))
    }

    pub(crate) fn decode(&self, bits: &mut Bits) -> Result<u32> {
        let mut node = 0usize;
        loop {
            let entry = self.nodes[node][bits.bit()? as usize];
            if entry & LEAF != 0 {
                return Ok(entry & !LEAF);
            }
            if entry == 0 {
                return Err(invalid("unknown Huffman code"));
            }
            node = entry as usize;
        }
    }
}

/// Spectral run/level code: symbol 0 escapes, 1 ends the block, others map to (run, level).
struct CoefVlc {
    vlc: Vlc,
    run: Vec<u16>,
    level: Vec<f32>,
}

impl CoefVlc {
    fn new(table: &CoefTable) -> Self {
        let n = table.bits.len();
        let vlc = Vlc::new(
            table
                .codes
                .iter()
                .zip(table.bits)
                .enumerate()
                .map(|(symbol, (&code, &len))| (code, len, symbol as u32)),
        );
        let mut run = vec![0u16; n];
        let mut level = vec![0f32; n];
        let mut i = 2;
        for (index, &count) in table.levels.iter().enumerate() {
            for j in 0..count {
                if i < n {
                    run[i] = j;
                    level[i] = (index + 1) as f32;
                }
                i += 1;
            }
        }
        Self { vlc, run, level }
    }
}

/// Stream parameters fixed at initialisation.
struct Params {
    version: u32,
    channels: usize,
    sample_rate: u32,
    block_align: usize,
    use_exp_vlc: bool,
    use_bit_reservoir: bool,
    use_variable_block_len: bool,
    use_noise_coding: bool,
    byte_offset_bits: u32,
    frame_len_bits: u32,
    frame_len: usize,
    nb_block_sizes: usize,
    exponent_bands: [[u16; 25]; BLOCK_NB_SIZES],
    high_band_start: [usize; BLOCK_NB_SIZES],
    coefs_start: usize,
    coefs_end: [usize; BLOCK_NB_SIZES],
    exponent_high_sizes: [usize; BLOCK_NB_SIZES],
    exponent_high_bands: [[usize; HIGH_BAND_MAX_SIZE]; BLOCK_NB_SIZES],
    noise_mult: f32,
    noise_table: Vec<f32>,
    coef_table: usize,
    coef_vlc: [CoefVlc; 2],
    exp_vlc: Option<Vlc>,
    hgain_vlc: Option<Vlc>,
    windows: Vec<Vec<f32>>,
    lsp_cos_table: Vec<f32>,
    lsp_pow_e_table: [f32; 256],
    lsp_pow_m_table1: [f32; 1 << LSP_POW_BITS],
    lsp_pow_m_table2: [f32; 1 << LSP_POW_BITS],
}

impl Params {
    fn new(version: u32, stream: &StreamInfo, coding: AudioCoding) -> Result<Self> {
        let channels = usize::from(stream.channels);
        let sample_rate = stream.sample_rate;
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(invalid("channel count"));
        }
        if sample_rate == 0 || sample_rate > 50000 {
            return Err(invalid("sample rate"));
        }
        if coding.block_align == 0 || coding.bit_rate == 0 {
            return Err(Error::Unsupported(
                "WMA without block alignment or bit rate".into(),
            ));
        }
        if coding.block_align as usize > MAX_CODED_SUPERFRAME_SIZE {
            return Err(invalid("block alignment"));
        }
        let bit_rate = i64::try_from(coding.bit_rate).map_err(|_| invalid("bit rate"))?;
        let extradata = &stream.extradata;
        let u16le = |at: usize| u16::from_le_bytes([extradata[at], extradata[at + 1]]);
        let flags2 = match version {
            1 if extradata.len() >= 4 => u32::from(u16le(2)),
            2 if extradata.len() >= 6 => u32::from(u16le(4)),
            _ => 0,
        };
        let use_exp_vlc = flags2 & 1 != 0;
        let use_bit_reservoir = flags2 & 2 != 0;
        let mut use_variable_block_len = flags2 & 4 != 0;
        if version == 2 && extradata.len() >= 8 && u16le(4) == 0xd && use_variable_block_len {
            use_variable_block_len = false;
        }
        if version == 1 && use_variable_block_len && use_exp_vlc {
            return Err(Error::Unsupported(
                "WMA v1 with variable block length and VLC exponents".into(),
            ));
        }

        let frame_len_bits = if sample_rate <= 16000 {
            9
        } else if sample_rate <= 22050 || (sample_rate <= 32000 && version == 1) {
            10
        } else {
            11
        };
        let frame_len = 1usize << frame_len_bits;
        let nb_block_sizes = if use_variable_block_len {
            let mut nb = ((flags2 >> 3) & 3) as usize + 1;
            if bit_rate / channels as i64 >= 32000 {
                nb += 2;
            }
            nb.min((frame_len_bits - BLOCK_MIN_BITS) as usize) + 1
        } else {
            1
        };

        let mut use_noise_coding = true;
        let mut high_freq = sample_rate as f32 * 0.5;
        let mut sample_rate1 = sample_rate;
        if version == 2 {
            sample_rate1 = match sample_rate {
                44100.. => 44100,
                22050.. => 22050,
                16000.. => 16000,
                11025.. => 11025,
                8000.. => 8000,
                other => other,
            };
        }
        let bps = bit_rate as f32 / (channels as u32 * sample_rate) as f32;
        let offset = (f64::from(bps * frame_len as f32) / 8.0 + 0.5) as i32;
        let byte_offset_bits = log2(offset.max(0) as u32) + 2;
        if byte_offset_bits + 3 > MIN_CACHE_BITS {
            return Err(Error::Unsupported("WMA superframe offset too wide".into()));
        }
        let bps1 = if channels == 2 {
            (f64::from(bps) * 1.6) as f32
        } else {
            bps
        };
        let scaled = |high_freq: f32, factor: f64| (f64::from(high_freq) * factor) as f32;
        let (bps, bps1) = (f64::from(bps), f64::from(bps1));
        match sample_rate1 {
            44100 => {
                if bps1 >= 0.61 {
                    use_noise_coding = false;
                } else {
                    high_freq = scaled(high_freq, 0.4);
                }
            }
            22050 => {
                if bps1 >= 1.16 {
                    use_noise_coding = false;
                } else if bps1 >= 0.72 {
                    high_freq = scaled(high_freq, 0.7);
                } else {
                    high_freq = scaled(high_freq, 0.6);
                }
            }
            16000 => {
                high_freq = scaled(high_freq, if bps > 0.5 { 0.5 } else { 0.3 });
            }
            11025 => high_freq = scaled(high_freq, 0.7),
            8000 => {
                if bps <= 0.625 {
                    high_freq = scaled(high_freq, 0.5);
                } else if bps > 0.75 {
                    use_noise_coding = false;
                } else {
                    high_freq = scaled(high_freq, 0.65);
                }
            }
            _ => {
                let factor = if bps >= 0.8 {
                    0.75
                } else if bps >= 0.6 {
                    0.6
                } else {
                    0.5
                };
                high_freq = scaled(high_freq, factor);
            }
        }

        let coefs_start = if version == 1 { 3 } else { 0 };
        let mut exponent_sizes = [0usize; BLOCK_NB_SIZES];
        let mut exponent_bands = [[0u16; 25]; BLOCK_NB_SIZES];
        let mut high_band_start = [0usize; BLOCK_NB_SIZES];
        let mut coefs_end = [0usize; BLOCK_NB_SIZES];
        let mut exponent_high_sizes = [0usize; BLOCK_NB_SIZES];
        let mut exponent_high_bands = [[0usize; HIGH_BAND_MAX_SIZE]; BLOCK_NB_SIZES];
        let rate = sample_rate as usize;
        for k in 0..nb_block_sizes {
            let block_len = frame_len >> k;
            if version == 1 {
                // Version 1 always computes into the first row (only one block size reaches
                // here, see the variable block length check above).
                let mut lpos = 0;
                let mut i = 0;
                while i < 25 {
                    let a = CRITICAL_FREQS[i] as usize;
                    let pos = ((block_len * 2 * a + (rate >> 1)) / rate).min(block_len);
                    exponent_bands[0][i] = (pos - lpos) as u16;
                    if pos >= block_len {
                        i += 1;
                        break;
                    }
                    lpos = pos;
                    i += 1;
                }
                exponent_sizes[0] = i;
            } else {
                let a = frame_len_bits as i32 - BLOCK_MIN_BITS as i32 - k as i32;
                let table = if (0..3).contains(&a) {
                    if sample_rate >= 44100 {
                        Some(EXPONENT_BAND_44100[a as usize])
                    } else if sample_rate >= 32000 {
                        Some(EXPONENT_BAND_32000[a as usize])
                    } else if sample_rate >= 22050 {
                        Some(EXPONENT_BAND_22050[a as usize])
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(table) = table {
                    let n = usize::from(table[0]);
                    for i in 0..n {
                        exponent_bands[k][i] = u16::from(table[i + 1]);
                    }
                    exponent_sizes[k] = n;
                } else {
                    let mut j = 0;
                    let mut lpos = 0;
                    for &a in &CRITICAL_FREQS {
                        let a = a as usize;
                        let pos =
                            (((block_len * 2 * a + (rate << 1)) / (4 * rate)) << 2).min(block_len);
                        if pos > lpos {
                            exponent_bands[k][j] = (pos - lpos) as u16;
                            j += 1;
                        }
                        if pos >= block_len {
                            break;
                        }
                        lpos = pos;
                    }
                    exponent_sizes[k] = j;
                }
            }
            coefs_end[k] = (frame_len - (frame_len * 9) / 100) >> k;
            high_band_start[k] =
                (f64::from((block_len * 2) as f32 * high_freq / sample_rate as f32) + 0.5) as usize;
            let mut j = 0;
            let mut pos = 0;
            for i in 0..exponent_sizes[k] {
                let mut start = pos;
                pos += usize::from(exponent_bands[k][i]);
                let mut end = pos;
                start = start.max(high_band_start[k]);
                end = end.min(coefs_end[k]);
                if end > start {
                    if j == HIGH_BAND_MAX_SIZE {
                        return Err(Error::Unsupported("WMA high band layout".into()));
                    }
                    exponent_high_bands[k][j] = end - start;
                    j += 1;
                }
            }
            exponent_high_sizes[k] = j;
        }

        let windows = (0..nb_block_sizes)
            .map(|k| {
                let n = frame_len >> k;
                (0..n)
                    .map(|i| {
                        (((i as f64) + 0.5) * (std::f64::consts::PI / (2.0 * n as f64))) as f32
                    })
                    .map(f32::sin)
                    .collect()
            })
            .collect();

        let noise_mult = if use_exp_vlc { 0.02f32 } else { 0.04f32 };
        let mut noise_table = Vec::new();
        if use_noise_coding {
            let norm = ((1.0 / (1u64 << 31) as f64) * 3f64.sqrt() * f64::from(noise_mult)) as f32;
            let mut seed = 1u32;
            noise_table = (0..NOISE_TAB_SIZE)
                .map(|_| {
                    seed = seed.wrapping_mul(314159).wrapping_add(1);
                    seed as i32 as f32 * norm
                })
                .collect();
        }

        let coef_vlc_table = if sample_rate >= 32000 {
            if bps1 < 0.72 {
                0
            } else if bps1 < 1.16 {
                1
            } else {
                2
            }
        } else {
            2
        };
        let coef_vlc = [
            CoefVlc::new(&COEF_TABLES[coef_vlc_table * 2]),
            CoefVlc::new(&COEF_TABLES[coef_vlc_table * 2 + 1]),
        ];
        let hgain_vlc = use_noise_coding.then(|| {
            let mut code = 0u64;
            Vlc::new(HGAIN_HUFFTAB.iter().map(|&(symbol, len)| {
                let value = (code >> (32 - len)) as u32;
                code += 1 << (32 - len);
                (value, len, u32::from(symbol))
            }))
        });
        let exp_vlc = use_exp_vlc.then(|| {
            Vlc::new(
                SCALE_CODES
                    .iter()
                    .zip(SCALE_BITS)
                    .enumerate()
                    .map(|(symbol, (&code, len))| (code, len, symbol as u32)),
            )
        });

        let wdel = (std::f64::consts::PI / frame_len as f64) as f32;
        let lsp_cos_table = (0..frame_len)
            .map(|i| (2.0 * f64::from(wdel * i as f32).cos()) as f32)
            .collect();
        let mut lsp_pow_e_table = [0f32; 256];
        for (i, value) in lsp_pow_e_table.iter_mut().enumerate() {
            *value = ((i as f64 - 126.0) * -0.25) as f32;
            *value = value.exp2();
        }
        let mut lsp_pow_m_table1 = [0f32; 1 << LSP_POW_BITS];
        let mut lsp_pow_m_table2 = [0f32; 1 << LSP_POW_BITS];
        let mut b = 1.0f32;
        for i in (0..1usize << LSP_POW_BITS).rev() {
            let m = (1 << LSP_POW_BITS) + i;
            let a = (f64::from(m as f32) * (0.5 / f64::from(1u32 << LSP_POW_BITS))) as f32;
            let a = (1.0 / f64::from(a).sqrt().sqrt()) as f32;
            lsp_pow_m_table1[i] = 2.0 * a - b;
            lsp_pow_m_table2[i] = b - a;
            b = a;
        }

        Ok(Self {
            version,
            channels,
            sample_rate,
            block_align: coding.block_align as usize,
            use_exp_vlc,
            use_bit_reservoir,
            use_variable_block_len,
            use_noise_coding,
            byte_offset_bits,
            frame_len_bits,
            frame_len,
            nb_block_sizes,
            exponent_bands,
            high_band_start,
            coefs_start,
            coefs_end,
            exponent_high_sizes,
            exponent_high_bands,
            noise_mult,
            noise_table,
            coef_table: coef_vlc_table,
            coef_vlc,
            exp_vlc,
            hgain_vlc,
            windows,
            lsp_cos_table,
            lsp_pow_e_table,
            lsp_pow_m_table1,
            lsp_pow_m_table2,
        })
    }

    /// `x^-0.25` through the exponent table and an interpolated mantissa table.
    fn pow_m1_4(&self, x: f32) -> f32 {
        let u = x.to_bits();
        let e = (u >> 23) as usize & 0xff;
        let m = ((u >> (23 - LSP_POW_BITS)) & ((1 << LSP_POW_BITS) - 1)) as usize;
        let t = f32::from_bits(((u << LSP_POW_BITS) & ((1 << 23) - 1)) | (127 << 23));
        let a = self.lsp_pow_m_table1[m];
        let b = self.lsp_pow_m_table2[m];
        self.lsp_pow_e_table[e] * (a + b * t)
    }
}

/// The stream layout the decoder derives from its parameters. Exposed only for the test
/// bitstream writer, which must lay out frames the same way.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct Layout {
    pub version: u32,
    pub channels: usize,
    pub frame_len_bits: u32,
    pub nb_block_sizes: usize,
    pub use_exp_vlc: bool,
    pub use_bit_reservoir: bool,
    pub use_variable_block_len: bool,
    pub use_noise_coding: bool,
    pub byte_offset_bits: u32,
    pub coefs_start: usize,
    pub coefs_end: Vec<usize>,
    pub exponent_bands: Vec<Vec<u16>>,
    pub exponent_high_bands: Vec<Vec<usize>>,
    /// Index of the coefficient table pair in [`tables::COEF_TABLES`] (`2 * n`, `2 * n + 1`).
    pub coef_table: usize,
}

#[doc(hidden)]
pub fn layout(stream: &StreamInfo, coding: AudioCoding) -> Result<Layout> {
    let version = match &stream.codec {
        Codec::Other(name) if name == "wmav1" => 1,
        _ => 2,
    };
    let p = Params::new(version, stream, coding)?;
    let sizes = 0..p.nb_block_sizes;
    Ok(Layout {
        version,
        channels: p.channels,
        frame_len_bits: p.frame_len_bits,
        nb_block_sizes: p.nb_block_sizes,
        use_exp_vlc: p.use_exp_vlc,
        use_bit_reservoir: p.use_bit_reservoir,
        use_variable_block_len: p.use_variable_block_len,
        use_noise_coding: p.use_noise_coding,
        byte_offset_bits: p.byte_offset_bits,
        coefs_start: p.coefs_start,
        coefs_end: p.coefs_end[sizes.clone()].to_vec(),
        exponent_bands: p.exponent_bands[sizes.clone()]
            .iter()
            .map(|row| row.to_vec())
            .collect(),
        exponent_high_bands: sizes
            .map(|k| p.exponent_high_bands[k][..p.exponent_high_sizes[k]].to_vec())
            .collect(),
        coef_table: p.coef_table,
    })
}

fn total_gain_to_bits(total_gain: i32) -> u32 {
    match total_gain {
        ..15 => 13,
        15..32 => 12,
        32..40 => 11,
        40..45 => 10,
        _ => 9,
    }
}

/// Decoder state that persists across blocks, frames and superframes.
struct State {
    reset_block_lengths: bool,
    block_len_bits: u32,
    next_block_len_bits: u32,
    prev_block_len_bits: u32,
    block_len: usize,
    block_pos: usize,
    ms_stereo: bool,
    channel_coded: [bool; MAX_CHANNELS],
    exponents_bsize: [usize; MAX_CHANNELS],
    exponents_initialized: [bool; MAX_CHANNELS],
    exponents: [Vec<f32>; MAX_CHANNELS],
    max_exponent: [f32; MAX_CHANNELS],
    coefs1: [Vec<f32>; MAX_CHANNELS],
    coefs: [Vec<f32>; MAX_CHANNELS],
    scaled: Vec<f32>,
    output: Vec<f32>,
    frame_out: [Vec<f32>; MAX_CHANNELS],
    high_band_coded: [[bool; HIGH_BAND_MAX_SIZE]; MAX_CHANNELS],
    high_band_values: [[i32; HIGH_BAND_MAX_SIZE]; MAX_CHANNELS],
    noise_index: usize,
    last_superframe: Vec<u8>,
    last_bitoffset: usize,
    eof_done: bool,
    imdct: Vec<Imdct>,
}

impl State {
    fn new(p: &Params) -> Result<Self> {
        let imdct = (0..p.nb_block_sizes)
            .map(|k| Imdct::new(2 * (p.frame_len >> k)))
            .collect::<Result<_>>()?;
        let buffer = |len: usize| [vec![0f32; len], vec![0f32; len]];
        Ok(Self {
            reset_block_lengths: true,
            block_len_bits: p.frame_len_bits,
            next_block_len_bits: p.frame_len_bits,
            prev_block_len_bits: p.frame_len_bits,
            block_len: p.frame_len,
            block_pos: 0,
            ms_stereo: false,
            channel_coded: [false; MAX_CHANNELS],
            exponents_bsize: [0; MAX_CHANNELS],
            exponents_initialized: [false; MAX_CHANNELS],
            exponents: buffer(BLOCK_MAX_SIZE),
            max_exponent: [1.0; MAX_CHANNELS],
            coefs1: buffer(BLOCK_MAX_SIZE),
            coefs: buffer(BLOCK_MAX_SIZE),
            scaled: vec![0.0; BLOCK_MAX_SIZE],
            output: vec![0.0; BLOCK_MAX_SIZE * 2],
            frame_out: buffer(BLOCK_MAX_SIZE * 2),
            high_band_coded: [[false; HIGH_BAND_MAX_SIZE]; MAX_CHANNELS],
            high_band_values: [[0; HIGH_BAND_MAX_SIZE]; MAX_CHANNELS],
            noise_index: 0,
            last_superframe: Vec::new(),
            last_bitoffset: 0,
            eof_done: false,
            imdct,
        })
    }

    fn next_noise(&mut self, p: &Params) -> f32 {
        let noise = p.noise_table[self.noise_index];
        self.noise_index = (self.noise_index + 1) & (NOISE_TAB_SIZE - 1);
        noise
    }

    fn decode_exp_lsp(&mut self, p: &Params, bits: &mut Bits, ch: usize) -> Result<()> {
        let mut lsp = [0f32; NB_LSP_COEFS];
        for (i, value) in lsp.iter_mut().enumerate() {
            let width = if i == 0 || i >= 8 { 3 } else { 4 };
            *value = LSP_CODEBOOK[i][bits.read(width)? as usize];
        }
        let mut val_max = 0f32;
        for i in 0..self.block_len {
            let w = p.lsp_cos_table[i];
            let (mut p_, mut q) = (0.5f32, 0.5f32);
            for j in (1..NB_LSP_COEFS).step_by(2) {
                q *= w - lsp[j - 1];
                p_ *= w - lsp[j];
            }
            let (p2, q2) = (p_ * (2.0 - w), q * (2.0 + w));
            p_ *= p2;
            q *= q2;
            let v = p.pow_m1_4(p_ + q);
            if v > val_max {
                val_max = v;
            }
            self.exponents[ch][i] = v;
        }
        self.max_exponent[ch] = val_max;
        Ok(())
    }

    fn decode_exp_vlc(&mut self, p: &Params, bits: &mut Bits, ch: usize) -> Result<()> {
        let Some(vlc) = &p.exp_vlc else {
            return Err(invalid("exponent coding"));
        };
        let bands = &p.exponent_bands[(p.frame_len_bits - self.block_len_bits) as usize];
        let exponents = &mut self.exponents[ch];
        let mut band = 0;
        let mut q = 0usize;
        let mut max_scale = 0f32;
        // A band of width zero still stores four values, as the reference's unrolled loop.
        let mut fill = |q: &mut usize, band: &mut usize, value: f32| -> Result<()> {
            let width = *bands.get(*band).ok_or_else(|| invalid("exponent bands"))?;
            *band += 1;
            let count = if width == 0 { 4 } else { usize::from(width) };
            let slot = exponents
                .get_mut(*q..*q + count)
                .ok_or_else(|| invalid("exponent bands"))?;
            slot.fill(value);
            *q += count;
            Ok(())
        };
        let mut last_exp = if p.version == 1 {
            let last_exp = bits.read(5)? as i32 + 10;
            let v = POW_TAB[(last_exp + 60) as usize];
            max_scale = v;
            fill(&mut q, &mut band, v)?;
            last_exp
        } else {
            36
        };
        while q < self.block_len {
            let code = vlc.decode(bits)? as i32;
            last_exp += code - 60;
            let Some(&v) = usize::try_from(last_exp + 60)
                .ok()
                .and_then(|index| POW_TAB.get(index))
            else {
                return Err(invalid("exponent out of range"));
            };
            if v > max_scale {
                max_scale = v;
            }
            fill(&mut q, &mut band, v)?;
        }
        self.max_exponent[ch] = max_scale;
        Ok(())
    }

    /// Run/level decoding of one channel's spectral values into `coefs1`.
    fn decode_run_level(
        &mut self,
        p: &Params,
        bits: &mut Bits,
        ch: usize,
        table: usize,
        num_coefs: isize,
        coef_nb_bits: u32,
    ) -> Result<()> {
        let vlc = &p.coef_vlc[table];
        let out = &mut self.coefs1[ch][..self.block_len];
        out.fill(0.0);
        let mask = self.block_len - 1;
        let mut offset = 0isize;
        while offset < num_coefs {
            let code = vlc.vlc.decode(bits)? as usize;
            if code > 1 {
                offset += vlc.run[code] as isize;
                let level = vlc.level[code];
                out[offset as usize & mask] = if bits.bit()? == 1 { level } else { -level };
            } else if code == 1 {
                break;
            } else {
                let level = bits.read(coef_nb_bits)? as i32;
                offset += bits.read(p.frame_len_bits)? as isize;
                let level = if bits.bit()? == 1 { level } else { -level };
                out[offset as usize & mask] = level as f32;
            }
            offset += 1;
        }
        if offset > num_coefs {
            return Err(invalid("spectral run overflow"));
        }
        Ok(())
    }

    /// Scales the decoded values by the exponents into `coefs` (with noise substitution).
    fn compute_coefs(
        &mut self,
        p: &Params,
        ch: usize,
        bsize: usize,
        total_gain: i32,
        mdct_norm: f32,
        nb_coefs: isize,
    ) -> Result<()> {
        let esize = self.exponents_bsize[ch];
        let at = |index: isize| (index << bsize) >> esize;
        let exp = |exponents: &[f32], index: isize| -> Result<f32> {
            usize::try_from(index)
                .ok()
                .and_then(|index| exponents.get(index).copied())
                .ok_or_else(|| invalid("exponent index"))
        };
        let mut mult =
            (10f64.powf(f64::from(total_gain) * 0.05) / f64::from(self.max_exponent[ch])) as f32;
        mult *= mdct_norm;
        let mut write = 0usize;
        let mut coefs = std::mem::take(&mut self.coefs[ch]);
        let exponents = std::mem::take(&mut self.exponents[ch]);
        let mut push = |write: &mut usize, value: f32| -> Result<()> {
            *coefs
                .get_mut(*write)
                .ok_or_else(|| invalid("coefficient layout"))? = value;
            *write += 1;
            Ok(())
        };
        let result = (|| -> Result<()> {
            if p.use_noise_coding {
                for i in 0..p.coefs_start as isize {
                    let noise = self.next_noise(p);
                    push(&mut write, noise * exp(&exponents, at(i))? * mult)?;
                }
                let n1 = p.exponent_high_sizes[bsize];
                let mut exp_power = [0f32; HIGH_BAND_MAX_SIZE];
                let mut last_high_band = 0;
                let mut base = at(p.high_band_start[bsize] as isize);
                for j in 0..n1 {
                    let n = p.exponent_high_bands[bsize][j] as isize;
                    if self.high_band_coded[ch][j] {
                        let mut e2 = 0f32;
                        for i in 0..n {
                            let v = exp(&exponents, base + at(i))?;
                            e2 += v * v;
                        }
                        exp_power[j] = e2 / n as f32;
                        last_high_band = j;
                    }
                    base += at(n);
                }
                base = at(p.coefs_start as isize);
                let mut coded = 0usize;
                for j in -1..n1 as isize {
                    let n = if j < 0 {
                        p.high_band_start[bsize] as isize - p.coefs_start as isize
                    } else {
                        p.exponent_high_bands[bsize][j as usize] as isize
                    };
                    if j >= 0 && self.high_band_coded[ch][j as usize] {
                        let j = j as usize;
                        let mut mult1 =
                            f64::from(exp_power[j] / exp_power[last_high_band]).sqrt() as f32;
                        mult1 = (f64::from(mult1)
                            * 10f64.powf(f64::from(self.high_band_values[ch][j]) * 0.05))
                            as f32;
                        mult1 /= self.max_exponent[ch] * p.noise_mult;
                        mult1 *= mdct_norm;
                        for i in 0..n {
                            let noise = self.next_noise(p);
                            push(&mut write, noise * exp(&exponents, base + at(i))? * mult1)?;
                        }
                    } else {
                        for i in 0..n {
                            let noise = self.next_noise(p);
                            let value = *self.coefs1[ch]
                                .get(coded)
                                .ok_or_else(|| invalid("coefficient layout"))?;
                            coded += 1;
                            push(
                                &mut write,
                                (value + noise) * exp(&exponents, base + at(i))? * mult,
                            )?;
                        }
                    }
                    base += at(n);
                }
                let n = self.block_len as isize - p.coefs_end[bsize] as isize;
                let mult1 = mult * exp(&exponents, base + ((-(1isize << bsize)) >> esize))?;
                for _ in 0..n {
                    let noise = self.next_noise(p);
                    push(&mut write, noise * mult1)?;
                }
            } else {
                for _ in 0..p.coefs_start {
                    push(&mut write, 0.0)?;
                }
                for i in 0..nb_coefs {
                    let value = self.coefs1[ch][i as usize];
                    push(&mut write, value * exp(&exponents, at(i))? * mult)?;
                }
                for _ in p.coefs_end[bsize]..self.block_len {
                    push(&mut write, 0.0)?;
                }
            }
            Ok(())
        })();
        self.coefs[ch] = coefs;
        self.exponents[ch] = exponents;
        result
    }

    /// Decodes one MDCT block; `Ok(true)` when it completes the frame.
    fn decode_block(&mut self, p: &Params, bits: &mut Bits) -> Result<bool> {
        let channels = p.channels;
        if p.use_variable_block_len {
            let n = log2(p.nb_block_sizes as u32 - 1) + 1;
            let read_bits = |bits: &mut Bits| -> Result<u32> {
                let v = bits.read(n)?;
                if v as usize >= p.nb_block_sizes {
                    return Err(invalid("block length out of range"));
                }
                Ok(p.frame_len_bits - v)
            };
            if self.reset_block_lengths {
                self.reset_block_lengths = false;
                self.prev_block_len_bits = read_bits(bits)?;
                self.block_len_bits = read_bits(bits)?;
            } else {
                self.prev_block_len_bits = self.block_len_bits;
                self.block_len_bits = self.next_block_len_bits;
            }
            self.next_block_len_bits = read_bits(bits)?;
        } else {
            self.next_block_len_bits = p.frame_len_bits;
            self.prev_block_len_bits = p.frame_len_bits;
            self.block_len_bits = p.frame_len_bits;
        }
        let bsize = (p.frame_len_bits - self.block_len_bits) as usize;
        if bsize >= p.nb_block_sizes {
            return Err(invalid("block length"));
        }
        self.block_len = 1 << self.block_len_bits;
        if self.block_pos + self.block_len > p.frame_len {
            return Err(invalid("frame length overflow"));
        }
        if channels == 2 {
            self.ms_stereo = bits.bit()? == 1;
        }
        let mut any = false;
        for ch in 0..channels {
            self.channel_coded[ch] = bits.bit()? == 1;
            any |= self.channel_coded[ch];
        }
        if any {
            self.decode_spectrum(p, bits, bsize)?;
        }

        for ch in 0..channels {
            let n4 = self.block_len / 2;
            let len = 2 * self.block_len;
            if self.channel_coded[ch] {
                for (scaled, &coef) in self.scaled[..self.block_len]
                    .iter_mut()
                    .zip(&self.coefs[ch][..self.block_len])
                {
                    *scaled = coef * (-1.0 / 32768.0);
                }
                self.imdct[bsize].imdct(&self.scaled[..self.block_len], &mut self.output[..len]);
            } else if !(self.ms_stereo && ch == 1) {
                self.output.fill(0.0);
            }
            let index = p.frame_len / 2 + self.block_pos - n4;
            self.window(p, ch, index);
        }
        self.block_pos += self.block_len;
        Ok(self.block_pos >= p.frame_len)
    }

    fn decode_spectrum(&mut self, p: &Params, bits: &mut Bits, bsize: usize) -> Result<()> {
        let channels = p.channels;
        let mut total_gain = 1i32;
        loop {
            if bits.left() < 7 {
                return Err(invalid("total gain overread"));
            }
            let a = bits.read(7)? as i32;
            total_gain = total_gain.saturating_add(a);
            if a != 127 {
                break;
            }
        }
        let coef_nb_bits = total_gain_to_bits(total_gain);
        let n = p.coefs_end[bsize] as isize - p.coefs_start as isize;
        let mut nb_coefs = [n; MAX_CHANNELS];

        if p.use_noise_coding {
            let high = p.exponent_high_sizes[bsize];
            for ch in 0..channels {
                if self.channel_coded[ch] {
                    for i in 0..high {
                        let coded = bits.bit()? == 1;
                        self.high_band_coded[ch][i] = coded;
                        if coded {
                            nb_coefs[ch] -= p.exponent_high_bands[bsize][i] as isize;
                        }
                    }
                }
            }
            let Some(hgain) = &p.hgain_vlc else {
                return Err(invalid("noise coding"));
            };
            for ch in 0..channels {
                if self.channel_coded[ch] {
                    let mut val: Option<i32> = None;
                    for i in 0..high {
                        if self.high_band_coded[ch][i] {
                            let next = match val {
                                None => bits.read(7)? as i32 - 19,
                                Some(val) => val + hgain.decode(bits)? as i32 - 18,
                            };
                            val = Some(next);
                            self.high_band_values[ch][i] = next;
                        }
                    }
                }
            }
        }

        if self.block_len_bits == p.frame_len_bits || bits.bit()? == 1 {
            for ch in 0..channels {
                if self.channel_coded[ch] {
                    if p.use_exp_vlc {
                        self.decode_exp_vlc(p, bits, ch)?;
                    } else {
                        self.decode_exp_lsp(p, bits, ch)?;
                    }
                    self.exponents_bsize[ch] = bsize;
                    self.exponents_initialized[ch] = true;
                }
            }
        }
        for ch in 0..channels {
            if self.channel_coded[ch] && !self.exponents_initialized[ch] {
                return Err(invalid("block without exponents"));
            }
        }

        for ch in 0..channels {
            if self.channel_coded[ch] {
                let table = usize::from(ch == 1 && self.ms_stereo);
                self.decode_run_level(p, bits, ch, table, nb_coefs[ch], coef_nb_bits)?;
            }
            if p.version == 1 && channels >= 2 {
                bits.align();
            }
        }

        let n4 = self.block_len / 2;
        let mut mdct_norm = (1.0 / f64::from(n4 as f32)) as f32;
        if p.version == 1 {
            mdct_norm = (f64::from(mdct_norm) * (n4 as f64).sqrt()) as f32;
        }
        for ch in 0..channels {
            if self.channel_coded[ch] {
                self.compute_coefs(p, ch, bsize, total_gain, mdct_norm, nb_coefs[ch])?;
            }
        }

        if self.ms_stereo && self.channel_coded[1] {
            if !self.channel_coded[0] {
                self.coefs[0][..self.block_len].fill(0.0);
                self.channel_coded[0] = true;
            }
            let [mid, side] = &mut self.coefs;
            for (m, s) in mid[..self.block_len]
                .iter_mut()
                .zip(&mut side[..self.block_len])
            {
                let difference = *m - *s;
                *m += *s;
                *s = difference;
            }
        }
        Ok(())
    }

    /// Windows the inverse MDCT output and overlap-adds it into the frame buffer.
    fn window(&mut self, p: &Params, ch: usize, index: usize) {
        let block_len = self.block_len;
        let out = &mut self.frame_out[ch][index..];
        let input = &self.output;
        if self.block_len_bits <= self.prev_block_len_bits {
            let window = &p.windows[(p.frame_len_bits - self.block_len_bits) as usize];
            for i in 0..block_len {
                out[i] += input[i] * window[i];
            }
        } else {
            let len = 1usize << self.prev_block_len_bits;
            let n = (block_len - len) / 2;
            let window = &p.windows[(p.frame_len_bits - self.prev_block_len_bits) as usize];
            for i in 0..len {
                out[n + i] += input[n + i] * window[i];
            }
            out[n + len..n + len + n].copy_from_slice(&input[n + len..n + len + n]);
        }
        let out = &mut out[block_len..];
        let input = &input[block_len..];
        if self.block_len_bits <= self.next_block_len_bits {
            let window = &p.windows[(p.frame_len_bits - self.block_len_bits) as usize];
            for i in 0..block_len {
                out[i] = input[i] * window[block_len - 1 - i];
            }
        } else {
            let len = 1usize << self.next_block_len_bits;
            let n = (block_len - len) / 2;
            let window = &p.windows[(p.frame_len_bits - self.next_block_len_bits) as usize];
            out[..n].copy_from_slice(&input[..n]);
            for i in 0..len {
                out[n + i] = input[n + i] * window[len - 1 - i];
            }
            out[n + len..n + len + n].fill(0.0);
        }
    }

    /// Decodes one frame and appends `frame_len` samples per channel to `planar`.
    fn decode_frame(&mut self, p: &Params, bits: &mut Bits, planar: &mut [Vec<f32>]) -> Result<()> {
        self.block_pos = 0;
        while !self.decode_block(p, bits)? {}
        for (ch, out) in planar.iter_mut().enumerate().take(p.channels) {
            let frame = &mut self.frame_out[ch];
            out.extend_from_slice(&frame[..p.frame_len]);
            frame.copy_within(p.frame_len..2 * p.frame_len, 0);
        }
        Ok(())
    }

    fn decode_superframe(&mut self, p: &Params, buf: &[u8], planar: &mut [Vec<f32>]) -> Result<()> {
        let buf_size = buf.len();
        let mut bits = Bits::new(buf, buf_size * 8);
        if !p.use_bit_reservoir {
            return self.decode_frame(p, &mut bits, planar);
        }
        bits.skip(4)?;
        let nb_frames = bits.read(4)? as i32 - i32::from(self.last_superframe.is_empty());
        if nb_frames <= 0 {
            // The whole superframe continues one frame.
            if nb_frames < 0 || bits.left() <= 8 {
                return Err(invalid("superframe without frames"));
            }
            if self.last_superframe.len() + buf_size - 1 > MAX_CODED_SUPERFRAME_SIZE {
                return Err(invalid("superframe overflow"));
            }
            self.last_superframe.extend_from_slice(&buf[1..]);
            return Ok(());
        }
        let mut nb_frames = nb_frames;
        let bit_offset = bits.read(p.byte_offset_bits + 3)? as usize;
        if bit_offset > bits.left() {
            return Err(invalid("last frame bit offset"));
        }
        if !self.last_superframe.is_empty() {
            if self.last_superframe.len() + bit_offset.div_ceil(8) > MAX_CODED_SUPERFRAME_SIZE {
                return Err(invalid("superframe overflow"));
            }
            let mut previous = std::mem::take(&mut self.last_superframe);
            let total = previous.len() * 8 + bit_offset;
            let mut len = bit_offset;
            while len > 7 {
                previous.push(bits.read(8)? as u8);
                len -= 8;
            }
            if len > 0 {
                previous.push((bits.read(len as u32)? << (8 - len)) as u8);
            }
            let mut continued = Bits::new(&previous, total);
            continued.skip(self.last_bitoffset)?;
            self.decode_frame(p, &mut continued, planar)?;
            nb_frames -= 1;
        }
        let header = bit_offset + 4 + 4 + p.byte_offset_bits as usize + 3;
        if header >= MAX_CODED_SUPERFRAME_SIZE * 8 || header > buf_size * 8 {
            return Err(invalid("superframe header"));
        }
        let start = header >> 3;
        let mut bits = Bits::new(&buf[start..], (buf_size - start) * 8);
        bits.skip(header & 7)?;
        self.reset_block_lengths = true;
        for _ in 0..nb_frames {
            self.decode_frame(p, &mut bits, planar)?;
        }
        let pos = bits.pos + (header & !7);
        self.last_bitoffset = pos & 7;
        let pos = pos >> 3;
        if pos > buf_size || buf_size - pos > MAX_CODED_SUPERFRAME_SIZE {
            return Err(invalid("superframe remainder"));
        }
        self.last_superframe = buf[pos..].to_vec();
        Ok(())
    }
}

/// Streaming WMA v1/v2 decoder; one interleaved [`AudioFrame`] per packet.
pub struct Decoder {
    params: Params,
    state: State,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
    /// Samples per channel still to discard: the reference drops its two frame delay.
    skip: usize,
}

impl Decoder {
    /// Builds a decoder for a `wmav1` or `wmav2` stream. `coding` carries the container's
    /// block alignment and bit rate, both required; without them, and for the variants the
    /// module documentation lists, this returns [`Error::Unsupported`].
    pub fn new(stream: &StreamInfo, coding: AudioCoding) -> Result<Self> {
        let version = match &stream.codec {
            Codec::Other(name) if name == "wmav1" => 1,
            Codec::Other(name) if name == "wmav2" => 2,
            codec => {
                return Err(Error::Unsupported(format!(
                    "codec {codec:?} is not WMA v1/v2"
                )));
            }
        };
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(invalid("time base"));
        }
        let params = Params::new(version, stream, coding)?;
        let state = State::new(&params)?;
        Ok(Self {
            state,
            time_base: stream.time_base,
            next_pts: None,
            pending: VecDeque::new(),
            skip: 2 * params.frame_len,
            params,
        })
    }

    pub fn channels(&self) -> usize {
        self.params.channels
    }

    pub fn sample_rate(&self) -> u32 {
        self.params.sample_rate
    }

    /// Samples per channel in one frame.
    pub fn frame_len(&self) -> usize {
        self.params.frame_len
    }

    /// Decodes one packet (one or more whole superframes of `block_align` bytes) into
    /// interleaved samples. A packet that only continues a frame yields no samples, and the
    /// first `2 * frame_len` samples per channel of the stream are discarded, as FFmpeg does.
    pub fn decode_packet(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        Ok(self.decode_skipping(data)?.0)
    }

    /// [`Decoder::decode_packet`] plus the number of samples per channel it discarded.
    fn decode_skipping(&mut self, data: &[u8]) -> Result<(Vec<f32>, usize)> {
        let samples = self.decode_superframes(data)?;
        Ok(self.apply_skip(samples))
    }

    fn apply_skip(&mut self, mut samples: Vec<f32>) -> (Vec<f32>, usize) {
        let channels = self.params.channels;
        let skipped = self.skip.min(samples.len() / channels);
        self.skip -= skipped;
        samples.drain(..skipped * channels);
        (samples, skipped)
    }

    fn decode_superframes(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        let p = &self.params;
        if data.len() < p.block_align {
            // Rejected before any state changes, as the reference does.
            return Err(invalid("packet shorter than its block alignment"));
        }
        // Each whole `block_align` run is one superframe; like FFmpeg, a shorter tail after
        // them is not decodable and is dropped.
        let mut planar = [Vec::new(), Vec::new()];
        let result = data
            .chunks_exact(p.block_align)
            .try_for_each(|superframe| self.state.decode_superframe(p, superframe, &mut planar))
            .and_then(|()| interleave(&planar, p.channels));
        if result.is_err() {
            // Drop the reservoir, and any overflow a corrupt gain left in the buffers that
            // later blocks overlap or reuse.
            let state = &mut self.state;
            state.last_superframe.clear();
            state.last_bitoffset = 0;
            let buffers = state
                .frame_out
                .iter_mut()
                .chain(&mut state.coefs)
                .chain(std::iter::once(&mut state.output));
            for buffer in buffers {
                if buffer.iter().any(|sample| !sample.is_finite()) {
                    buffer.fill(0.0);
                }
            }
        }
        result
    }

    /// The end-of-stream output: the overlap tail of the last frame, `frame_len` samples
    /// per channel, once.
    pub fn drain(&mut self) -> Vec<f32> {
        if self.state.eof_done {
            return Vec::new();
        }
        self.state.eof_done = true;
        let p = &self.params;
        let planar: Vec<Vec<f32>> = self.state.frame_out[..p.channels]
            .iter()
            .map(|frame| frame[..p.frame_len].to_vec())
            .collect();
        let samples = interleave(&planar, p.channels).unwrap_or_default();
        self.apply_skip(samples).0
    }

    /// Queues the end-of-stream frame produced by [`Decoder::drain`].
    pub fn finish(&mut self) {
        let samples = self.drain();
        if !samples.is_empty() {
            self.push(None, samples);
        }
    }

    fn duration(&self, samples: usize) -> i64 {
        let ticks = samples as i128 * i128::from(self.time_base.den)
            / (i128::from(self.time_base.num) * i128::from(self.params.sample_rate));
        ticks.clamp(0, i128::from(i64::MAX)) as i64
    }

    fn push(&mut self, pts: Option<i64>, samples: Vec<f32>) {
        let pts = pts.or(self.next_pts).unwrap_or(0);
        let channels = self.params.channels;
        self.next_pts = Some(pts.saturating_add(self.duration(samples.len() / channels)));
        self.pending.push_back(AudioFrame {
            pts,
            sample_rate: self.params.sample_rate,
            channels: channels as u16,
            samples,
        });
    }
}

fn interleave(planar: &[Vec<f32>], channels: usize) -> Result<Vec<f32>> {
    let len = planar[0].len();
    let mut out = Vec::with_capacity(len * channels);
    for i in 0..len {
        for plane in &planar[..channels] {
            let sample = plane[i];
            if !sample.is_finite() {
                return Err(invalid("non-finite output"));
            }
            out.push(sample);
        }
    }
    Ok(out)
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let (samples, skipped) = self.decode_skipping(&packet.data)?;
        if !samples.is_empty() {
            let pts = packet
                .pts
                .map(|pts| pts.saturating_add(self.duration(skipped)));
            self.push(pts, samples);
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.next_pts = None;
        self.state.last_superframe.clear();
        self.state.last_bitoffset = 0;
        self.state.eof_done = false;
        self.skip = 2 * self.params.frame_len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_table_is_prefix_free_and_decodes_each_symbol() {
        let check = |codes: Vec<(u32, u8, u32)>| {
            let vlc = Vlc::new(codes.clone());
            for (code, len, symbol) in codes {
                if len == 0 {
                    continue;
                }
                let bytes = (u64::from(code) << (64 - u32::from(len))).to_be_bytes();
                let mut bits = Bits::new(&bytes, usize::from(len));
                assert_eq!(vlc.decode(&mut bits).unwrap(), symbol);
                assert_eq!(bits.left(), 0);
            }
        };
        for table in &COEF_TABLES {
            check(
                table
                    .codes
                    .iter()
                    .zip(table.bits)
                    .enumerate()
                    .map(|(s, (&c, &l))| (c, l, s as u32))
                    .collect(),
            );
            let total: usize = table.levels.iter().map(|&l| usize::from(l)).sum();
            assert_eq!(total + 2, table.bits.len());
        }
        check(
            SCALE_CODES
                .iter()
                .zip(SCALE_BITS)
                .enumerate()
                .map(|(s, (&c, l))| (c, l, s as u32))
                .collect(),
        );
        let mut code = 0u64;
        check(
            HGAIN_HUFFTAB
                .iter()
                .map(|&(symbol, len)| {
                    let value = (code >> (32 - len)) as u32;
                    code += 1 << (32 - len);
                    (value, len, u32::from(symbol))
                })
                .collect(),
        );
        assert_eq!(code, 1 << 32, "the gain code is complete");
    }

    #[test]
    fn bit_reader_reads_msb_first_and_stops_at_its_limit() {
        let mut bits = Bits::new(&[0b1010_0110, 0xff], 12);
        assert_eq!(bits.read(3).unwrap(), 0b101);
        assert_eq!(bits.read(7).unwrap(), 0b001_1011);
        assert_eq!(bits.left(), 2);
        assert!(matches!(bits.read(3), Err(Error::Invalid(_))));
        assert_eq!(bits.read(2).unwrap(), 0b11);
        assert!(bits.bit().is_err());
    }

    #[test]
    fn pow_m1_4_approximates_the_inverse_fourth_root() {
        let info = StreamInfo {
            index: 0,
            kind: rpv_core::StreamKind::Audio,
            codec: Codec::Other("wmav2".into()),
            time_base: Rational { num: 1, den: 44100 },
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: vec![0, 0, 0, 0, 0x0e, 0, 0, 0],
            width: 0,
            height: 0,
            sample_rate: 44100,
            channels: 2,
        };
        let coding = AudioCoding {
            block_align: 1000,
            bit_rate: 64000,
            ..AudioCoding::default()
        };
        let p = Params::new(2, &info, coding).unwrap();
        for x in [1e-6f32, 0.01, 0.5, 1.0, 3.7, 1234.5, 1e7] {
            let exact = x.powf(-0.25);
            assert!(((p.pow_m1_4(x) - exact) / exact).abs() < 1e-4, "{x}");
        }
    }
}
