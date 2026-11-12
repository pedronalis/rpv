//! Windows Media Audio 9 Professional decoder (`wmapro`).
//!
//! The container gives the sample rate, the channel count and the block alignment; the
//! 18-byte extradata holds the coded bit depth, the channel mask and the decode flags (frame
//! size, subframe count, length prefix, dynamic range data). Each packet carries one or more
//! blocks of `block_align` bytes. A block starts with a sequence number and the bit count
//! that completes the frame begun in the previous block; frames cross block boundaries
//! through a bit reservoir.
//!
//! A frame holds `samples_per_frame` samples per channel, split per channel into subframes
//! of 64 to 8192 coefficients. Each subframe codes channel groups with a decorrelation matrix
//! (mid/side, a default or an explicit rotation matrix), vector and run/level coded spectral
//! values, DPCM or run/level coded scale factors, then an inverse MDCT and sine window
//! overlap-add.
//!
//! The output follows FFmpeg's `wmapro` decoder: the first frame after the start (or a
//! flush) is discarded, frame trims coded in the bitstream are applied, and there is no end
//! of stream tail. Corrupt input yields [`Error::Invalid`] and the decoder recovers at the
//! next block as the reference does. The inverse MDCT is the only operation that rounds
//! differently from the reference; the difference stays at a few ULPs of full scale (see
//! `tests/pro.rs`).

use crate::pro_tables::{
    COEF0_LENS, COEF0_LEVEL, COEF0_RUN, COEF0_SYMS, COEF1_LEVEL, COEF1_RUN, COEF1_TABLE,
    CRITICAL_FREQ, DEFAULT_DECORRELATION, SCALE_RL_LEVEL, SCALE_RL_RUN, SCALE_RL_TABLE,
    SCALE_TABLE, VEC1_TABLE, VEC2_TABLE, VEC4_LENS, VEC4_SYMS,
};
use crate::{Bits, Vlc, log2};
use rpv_core::{
    AudioCoding, AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo,
};
use rpv_dsp::Imdct;
use std::collections::VecDeque;
use std::sync::OnceLock;

const BLOCK_MIN_BITS: u32 = 6;
const BLOCK_MAX_BITS: u32 = 13;
const BLOCK_MAX_SIZE: usize = 1 << BLOCK_MAX_BITS;
const BLOCK_SIZES: usize = (BLOCK_MAX_BITS - BLOCK_MIN_BITS + 1) as usize;
const MAX_CHANNELS: usize = 8;
const MAX_SUBFRAMES: usize = 32;
const MAX_BANDS: usize = 29;
const MAX_FRAMESIZE: usize = 32768;
/// The last vector symbol escapes to an explicit value.
const VEC1_ESCAPE: u32 = VEC1_TABLE.len() as u32 - 1;
/// Calls into one block without finishing it; far above any valid stream's frame count.
const MAX_CALLS_PER_BLOCK: usize = 1 << 20;

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("WMA Pro {what}"))
}

fn unsupported(what: &str) -> Error {
    Error::Unsupported(format!("WMA Pro {what}"))
}

/// Whether `codec` is WMA Pro.
pub fn is_wma_pro(codec: &Codec) -> bool {
    matches!(codec, Codec::Other(name) if name == "wmapro")
}

/// The Huffman codes, shared by every decoder.
struct Codes {
    scale: Vlc,
    scale_rl: Vlc,
    coef: [Vlc; 2],
    vec4: Vlc,
    vec2: Vlc,
    vec1: Vlc,
    /// `sin(i * pi / 64)` for the decorrelation rotations.
    sin64: [f32; 33],
}

fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| Codes {
        scale: Vlc::from_lengths(SCALE_TABLE.iter().map(|&(_, len)| len)),
        scale_rl: Vlc::from_lengths(SCALE_RL_TABLE.iter().map(|&(_, len)| len)),
        coef: [
            Vlc::from_lengths(COEF0_LENS),
            Vlc::from_lengths(COEF1_TABLE.iter().map(|&(_, len)| len)),
        ],
        vec4: Vlc::from_lengths(VEC4_LENS),
        vec2: Vlc::from_lengths(VEC2_TABLE.iter().map(|&(_, len)| len)),
        vec1: Vlc::from_lengths(VEC1_TABLE.iter().map(|&(_, len)| len)),
        sin64: std::array::from_fn(|i| (i as f64 * std::f64::consts::PI / 64.0).sin() as f32),
    })
}

/// `log2` of the frame length (`ff_wma_get_frame_len_bits` for version 3).
pub(crate) fn frame_len_bits(sample_rate: u32, decode_flags: u32) -> u32 {
    let bits: u32 = match sample_rate {
        0..=16000 => 9,
        16001..=22050 => 10,
        22051..=48000 => 11,
        48001..=96000 => 12,
        _ => 13,
    };
    match decode_flags & 6 {
        2 => bits + 1,
        4 => bits - 1,
        6 => bits - 2,
        _ => bits,
    }
}

/// Stream parameters fixed at initialisation.
struct Params {
    channels: usize,
    sample_rate: u32,
    block_align: usize,
    bits_per_sample: u32,
    channel_mask: u32,
    log2_frame_size: u32,
    len_prefix: bool,
    dynamic_range_compression: bool,
    samples_per_frame: usize,
    max_num_subframes: usize,
    max_subframe_len_bit: bool,
    subframe_len_bits: u32,
    min_samples_per_subframe: usize,
    num_sfb: [usize; BLOCK_SIZES],
    sfb_offsets: [[usize; MAX_BANDS]; BLOCK_SIZES],
    /// For a band of the current block size, the band of another size whose scale factor
    /// it reuses.
    sf_offsets: [[[usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES],
    /// Sine windows by `log2(length) - BLOCK_MIN_BITS`.
    windows: Vec<Vec<f32>>,
}

impl Params {
    fn new(stream: &StreamInfo, coding: AudioCoding) -> Result<Self> {
        let edata = &stream.extradata;
        if edata.len() < 18 {
            return Err(unsupported("extradata shorter than 18 bytes"));
        }
        if coding.block_align == 0 {
            return Err(unsupported("stream without block alignment"));
        }
        if stream.sample_rate == 0 || stream.channels == 0 {
            return Err(invalid("stream parameters"));
        }
        let bits_per_sample = u32::from(u16::from_le_bytes([edata[0], edata[1]]));
        let channel_mask = u32::from_le_bytes([edata[2], edata[3], edata[4], edata[5]]);
        let decode_flags = u32::from(u16::from_le_bytes([edata[14], edata[15]]));
        let channels = if channel_mask != 0 {
            channel_mask.count_ones() as usize
        } else {
            usize::from(stream.channels)
        };
        if !(1..=32).contains(&bits_per_sample) {
            return Err(unsupported("bit depth"));
        }
        let block_align = coding.block_align as usize;
        let log2_frame_size = log2(coding.block_align) + 4;
        if log2_frame_size > 25 {
            return Err(unsupported("block alignment"));
        }
        let bits = frame_len_bits(stream.sample_rate, decode_flags);
        if bits > BLOCK_MAX_BITS {
            return Err(unsupported("14-bit block sizes"));
        }
        let samples_per_frame = 1usize << bits;
        let log2_max_num_subframes = (decode_flags & 0x38) >> 3;
        let max_num_subframes = 1usize << log2_max_num_subframes;
        let max_subframe_len_bit = max_num_subframes == 16 || max_num_subframes == 4;
        let subframe_len_bits = log2(log2_max_num_subframes) + 1;
        let num_possible_block_sizes = log2_max_num_subframes as usize + 1;
        let min_samples_per_subframe = samples_per_frame / max_num_subframes;
        if max_num_subframes > MAX_SUBFRAMES {
            return Err(invalid("subframe count"));
        }
        if min_samples_per_subframe < 1 << BLOCK_MIN_BITS {
            return Err(invalid("minimum subframe length"));
        }
        if channels > MAX_CHANNELS || channels > usize::from(stream.channels) {
            return Err(unsupported("channel count"));
        }

        let mut num_sfb = [0usize; BLOCK_SIZES];
        let mut sfb_offsets = [[0usize; MAX_BANDS]; BLOCK_SIZES];
        let rate = i64::from(stream.sample_rate);
        for i in 0..num_possible_block_sizes {
            let subframe_len = samples_per_frame >> i;
            let offsets = &mut sfb_offsets[i];
            let mut band = 1;
            for &freq in CRITICAL_FREQ.iter().take(MAX_BANDS - 1) {
                if offsets[band - 1] >= subframe_len {
                    break;
                }
                let offset =
                    (((subframe_len as i64 * 2 * i64::from(freq)) / rate + 2) & !3) as usize;
                if offset > offsets[band - 1] {
                    offsets[band] = offset;
                    band += 1;
                }
                if offset >= subframe_len {
                    break;
                }
            }
            offsets[band - 1] = subframe_len;
            num_sfb[i] = band - 1;
            if num_sfb[i] == 0 {
                return Err(invalid("scale factor band count"));
            }
        }

        let mut sf_offsets = [[[0usize; MAX_BANDS]; BLOCK_SIZES]; BLOCK_SIZES];
        for i in 0..num_possible_block_sizes {
            for b in 0..num_sfb[i] {
                let offset = ((sfb_offsets[i][b] + sfb_offsets[i][b + 1] - 1) << i) >> 1;
                for x in 0..num_possible_block_sizes {
                    let mut v = 0;
                    while sfb_offsets[x][v + 1] << x < offset {
                        v += 1;
                        if v + 1 >= MAX_BANDS {
                            return Err(invalid("scale factor band layout"));
                        }
                    }
                    sf_offsets[i][x][b] = v;
                }
            }
        }

        let windows = (BLOCK_MIN_BITS..=BLOCK_MAX_BITS)
            .map(|bits| {
                let n = 1usize << bits;
                (0..n)
                    .map(|i| {
                        let angle = (i as f64 + 0.5) * (std::f64::consts::PI / (2.0 * n as f64));
                        (angle as f32).sin()
                    })
                    .collect()
            })
            .collect();

        Ok(Self {
            channels,
            sample_rate: stream.sample_rate,
            block_align,
            bits_per_sample,
            channel_mask,
            log2_frame_size,
            len_prefix: decode_flags & 0x40 != 0,
            dynamic_range_compression: decode_flags & 0x80 != 0,
            samples_per_frame,
            max_num_subframes,
            max_subframe_len_bit,
            subframe_len_bits,
            min_samples_per_subframe,
            num_sfb,
            sfb_offsets,
            sf_offsets,
            windows,
        })
    }
}

/// Per channel decoder state.
struct Channel {
    prev_block_len: usize,
    transmit_coefs: bool,
    num_subframes: usize,
    subframe_len: [usize; MAX_SUBFRAMES],
    cur_subframe: usize,
    decoded_samples: usize,
    grouped: bool,
    quant_step: i32,
    reuse_sf: bool,
    scale_factor_step: i32,
    max_scale_factor: i32,
    saved_scale_factors: [[i32; MAX_BANDS]; 2],
    scale_factor_idx: usize,
    /// Which saved set holds the scale factors of the current subframe.
    scale_factors: usize,
    table_idx: usize,
    /// Start of the current subframe's coefficients in `out`.
    coeffs: usize,
    num_vec_coeffs: usize,
    /// One and a half frames: the overlap of the previous frame and the current one.
    out: Vec<f32>,
}

impl Channel {
    fn new(samples_per_frame: usize) -> Self {
        Self {
            prev_block_len: samples_per_frame,
            transmit_coefs: false,
            num_subframes: 0,
            subframe_len: [0; MAX_SUBFRAMES],
            cur_subframe: 0,
            decoded_samples: 0,
            grouped: false,
            quant_step: 0,
            reuse_sf: false,
            scale_factor_step: 0,
            max_scale_factor: 0,
            saved_scale_factors: [[0; MAX_BANDS]; 2],
            scale_factor_idx: 0,
            scale_factors: 0,
            table_idx: 0,
            coeffs: 0,
            num_vec_coeffs: 0,
            out: vec![0.0; BLOCK_MAX_SIZE + BLOCK_MAX_SIZE / 2],
        }
    }
}

/// A channel group sharing one decorrelation transform.
#[derive(Clone)]
struct Group {
    num_channels: usize,
    transform: bool,
    transform_band: [bool; MAX_BANDS],
    matrix: [f32; MAX_CHANNELS * MAX_CHANNELS],
    channels: [usize; MAX_CHANNELS],
}

impl Default for Group {
    fn default() -> Self {
        Self {
            num_channels: 0,
            transform: false,
            transform_band: [false; MAX_BANDS],
            matrix: [0.0; MAX_CHANNELS * MAX_CHANNELS],
            channels: [0; MAX_CHANNELS],
        }
    }
}

/// The bit reservoir: one (partial) frame copied out of the packets, read from
/// `frame_offset` up to `num_saved_bits`.
pub(crate) struct Reservoir {
    pub(crate) data: Vec<u8>,
    /// Bits written since the last reset.
    pub(crate) put_bits: usize,
    pub(crate) num_saved_bits: usize,
    pub(crate) frame_offset: usize,
    /// Read position of the frame decoder.
    pub(crate) pos: usize,
}

impl Reservoir {
    pub(crate) fn put(&mut self, source: &[u8], from: usize, count: usize) {
        for at in from..from + count {
            let bit = (source[at >> 3] >> (7 - (at & 7))) & 1;
            let to = self.put_bits;
            if to >> 3 >= self.data.len() {
                return;
            }
            if to & 7 == 0 {
                self.data[to >> 3] = 0;
            }
            self.data[to >> 3] |= bit << (7 - (to & 7));
            self.put_bits += 1;
        }
    }
}

/// Decoder state that changes while decoding.
struct State {
    channels: Vec<Channel>,
    groups: Vec<Group>,
    num_groups: usize,
    reservoir: Reservoir,
    imdct: Vec<Option<Imdct>>,
    tmp: Vec<f32>,
    imdct_in: Vec<f32>,
    imdct_out: Vec<f32>,
    packet_sequence_number: u32,
    packet_loss: bool,
    packet_done: bool,
    skip_frame: bool,
    trim_start: usize,
    trim_end: usize,
    parsed_all_subframes: bool,
    // The current subframe.
    subframe_len: usize,
    channels_for_cur_subframe: usize,
    channel_indexes: [usize; MAX_CHANNELS],
    num_bands: usize,
    transmit_num_vec_coeffs: bool,
    table_idx: usize,
    esc_len: u32,
}

impl State {
    fn new(p: &Params) -> Result<Self> {
        let mut imdct = Vec::with_capacity(BLOCK_SIZES);
        for bits in BLOCK_MIN_BITS..=BLOCK_MAX_BITS {
            let len = 1usize << bits;
            imdct.push(
                if len >= p.min_samples_per_subframe && len <= p.samples_per_frame {
                    Some(Imdct::new(2 * len)?)
                } else {
                    None
                },
            );
        }
        Ok(Self {
            channels: (0..p.channels)
                .map(|_| Channel::new(p.samples_per_frame))
                .collect(),
            groups: vec![Group::default(); MAX_CHANNELS],
            num_groups: 0,
            reservoir: Reservoir {
                data: vec![0; MAX_FRAMESIZE],
                put_bits: 0,
                num_saved_bits: 0,
                frame_offset: 0,
                pos: 0,
            },
            imdct,
            tmp: vec![0.0; BLOCK_MAX_SIZE],
            imdct_in: vec![0.0; BLOCK_MAX_SIZE],
            imdct_out: vec![0.0; 2 * BLOCK_MAX_SIZE],
            packet_sequence_number: 0,
            packet_loss: true,
            packet_done: false,
            skip_frame: true,
            trim_start: 0,
            trim_end: 0,
            parsed_all_subframes: false,
            subframe_len: 0,
            channels_for_cur_subframe: 0,
            channel_indexes: [0; MAX_CHANNELS],
            num_bands: 0,
            transmit_num_vec_coeffs: false,
            table_idx: 0,
            esc_len: 0,
        })
    }

    /// Copies `len` bits of `pgb` into the reservoir, after its current content when
    /// `append`, else as a new frame (keeping the bit offset within the first byte).
    fn save_bits(&mut self, pgb: &mut Bits, len: usize, append: bool) -> Result<()> {
        let r = &mut self.reservoir;
        let buflen = if append {
            (r.put_bits + len + 7) >> 3
        } else {
            r.frame_offset = pgb.pos & 7;
            r.num_saved_bits = r.frame_offset;
            r.put_bits = 0;
            (r.num_saved_bits + len + 7) >> 3
        };
        if len == 0 || buflen > MAX_FRAMESIZE {
            self.packet_loss = true;
            return Ok(());
        }
        r.num_saved_bits += len;
        if append {
            let align = (8 - (pgb.pos & 7)).min(len);
            r.put(pgb.data, pgb.pos, align);
            pgb.skip(align)?;
            r.put(pgb.data, pgb.pos, len - align);
            pgb.skip(len - align)?;
        } else {
            let start = pgb.pos & !7;
            if start + r.num_saved_bits > pgb.end {
                return Err(invalid("frame crosses the block end"));
            }
            r.put(pgb.data, start, r.num_saved_bits);
            pgb.skip(len)?;
        }
        r.pos = r.frame_offset;
        Ok(())
    }

    /// Decodes the subframe split of every channel.
    fn decode_tilehdr(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        let mut num_samples = [0usize; MAX_CHANNELS];
        let mut contains_subframe = [false; MAX_CHANNELS];
        let mut channels_for_cur_subframe = p.channels;
        let mut min_channel_len = 0;
        for channel in &mut self.channels {
            channel.num_subframes = 0;
        }
        let fixed_channel_layout = p.max_num_subframes == 1 || gb.bit()? == 1;
        loop {
            for c in 0..p.channels {
                contains_subframe[c] = if num_samples[c] == min_channel_len {
                    if fixed_channel_layout
                        || channels_for_cur_subframe == 1
                        || min_channel_len == p.samples_per_frame - p.min_samples_per_subframe
                    {
                        true
                    } else {
                        gb.bit()? == 1
                    }
                } else {
                    false
                };
            }
            let subframe_len = decode_subframe_length(p, gb, min_channel_len)?;
            min_channel_len += subframe_len;
            for c in 0..p.channels {
                let channel = &mut self.channels[c];
                if contains_subframe[c] {
                    if channel.num_subframes >= MAX_SUBFRAMES {
                        return Err(invalid("more than 31 subframes"));
                    }
                    channel.subframe_len[channel.num_subframes] = subframe_len;
                    num_samples[c] += subframe_len;
                    channel.num_subframes += 1;
                    if num_samples[c] > p.samples_per_frame {
                        return Err(invalid("channel longer than its frame"));
                    }
                } else if num_samples[c] <= min_channel_len {
                    if num_samples[c] < min_channel_len {
                        channels_for_cur_subframe = 0;
                        min_channel_len = num_samples[c];
                    }
                    channels_for_cur_subframe += 1;
                }
            }
            if min_channel_len >= p.samples_per_frame {
                return Ok(());
            }
        }
    }

    /// Reads an explicit rotation matrix for a group of more than two channels.
    fn decode_decorrelation_matrix(&mut self, p: &Params, gb: &mut Bits, g: usize) -> Result<()> {
        let sin64 = &codes().sin64;
        let group = &mut self.groups[g];
        let n = group.num_channels;
        group.matrix[..p.channels * p.channels].fill(0.0);
        let mut rotation_offset = [0usize; MAX_CHANNELS * MAX_CHANNELS];
        for offset in rotation_offset.iter_mut().take(n * (n - 1) / 2) {
            *offset = gb.read(6)? as usize;
        }
        for i in 0..n {
            group.matrix[n * i + i] = if gb.bit()? == 1 { 1.0 } else { -1.0 };
        }
        let mut offset = 0;
        for i in 1..n {
            for x in 0..i {
                for y in 0..=i {
                    let v1 = group.matrix[x * n + y];
                    let v2 = group.matrix[i * n + y];
                    let r = rotation_offset[offset + x];
                    let (sinv, cosv) = if r < 32 {
                        (sin64[r], sin64[32 - r])
                    } else {
                        (sin64[64 - r], -sin64[r - 32])
                    };
                    group.matrix[y + x * n] = v1 * sinv - v2 * cosv;
                    group.matrix[y + i * n] = v1 * cosv + v2 * sinv;
                }
            }
            offset += i;
        }
        Ok(())
    }

    /// Reads the channel groups of the current subframe and their transforms.
    fn decode_channel_transform(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        self.num_groups = 0;
        if p.channels <= 1 {
            return Ok(());
        }
        let mut remaining = self.channels_for_cur_subframe;
        if gb.bit()? == 1 {
            return Err(unsupported("channel transform bit"));
        }
        while remaining > 0 && self.num_groups < self.channels_for_cur_subframe {
            let g = self.num_groups;
            self.groups[g].num_channels = 0;
            self.groups[g].transform = false;
            if remaining > 2 {
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    if !self.channels[c].grouped && gb.bit()? == 1 {
                        let group = &mut self.groups[g];
                        group.channels[group.num_channels] = c;
                        group.num_channels += 1;
                        self.channels[c].grouped = true;
                    }
                }
            } else {
                let group = &mut self.groups[g];
                group.num_channels = remaining;
                let mut k = 0;
                for i in 0..self.channels_for_cur_subframe {
                    let c = self.channel_indexes[i];
                    if !self.channels[c].grouped {
                        group.channels[k] = c;
                        k += 1;
                    }
                    self.channels[c].grouped = true;
                }
            }

            let n = self.groups[g].num_channels;
            if n == 2 {
                if gb.bit()? == 1 {
                    if gb.bit()? == 1 {
                        return Err(unsupported("channel transform type"));
                    }
                } else {
                    let group = &mut self.groups[g];
                    group.transform = true;
                    let (a, b) = if p.channels == 2 {
                        (1.0, -1.0)
                    } else {
                        (0.70703125, -0.70703125)
                    };
                    group.matrix[..4].copy_from_slice(&[a, b, a, a]);
                }
            } else if n > 2 && gb.bit()? == 1 {
                self.groups[g].transform = true;
                if gb.bit()? == 1 {
                    self.decode_decorrelation_matrix(p, gb, g)?;
                } else if n <= 6 {
                    // The default matrices for 3 to 6 channels; larger groups keep the
                    // previous matrix, as the reference does.
                    let start = [0, 0, 1, 5, 14, 30, 55][n];
                    self.groups[g].matrix[..n * n]
                        .copy_from_slice(&DEFAULT_DECORRELATION[start..start + n * n]);
                }
            }

            if self.groups[g].transform {
                let group = &mut self.groups[g];
                if gb.bit()? == 0 {
                    for band in group.transform_band.iter_mut().take(self.num_bands) {
                        *band = gb.bit()? == 1;
                    }
                } else {
                    group.transform_band[..self.num_bands].fill(true);
                }
            }
            remaining = remaining.saturating_sub(n);
            self.num_groups += 1;
        }
        Ok(())
    }

    /// Reads the vector and run/level coded coefficients of channel `c`.
    fn decode_coeffs(&mut self, gb: &mut Bits, c: usize) -> Result<()> {
        let codes = codes();
        let subframe_len = self.subframe_len;
        let transmit_num_vec_coeffs = self.transmit_num_vec_coeffs;
        let esc_len = self.esc_len;
        let channel = &mut self.channels[c];
        let coeffs = &mut channel.out[channel.coeffs..channel.coeffs + subframe_len];
        let table = gb.bit()? as usize;
        let mut rl_mode = false;
        let mut cur = 0usize;
        let mut num_zeros = 0usize;
        while (transmit_num_vec_coeffs || !rl_mode) && cur + 3 < channel.num_vec_coeffs {
            let mut vals = [0f32; 4];
            let symbol = i32::from(VEC4_SYMS[codes.vec4.decode(gb)? as usize]) - 1;
            if symbol < 0 {
                for pair in vals.as_chunks_mut::<2>().0 {
                    let symbol = i32::from(VEC2_TABLE[codes.vec2.decode(gb)? as usize].0) - 1;
                    if symbol < 0 {
                        for value in pair.iter_mut() {
                            let mut v = u32::from(VEC1_TABLE[codes.vec1.decode(gb)? as usize].0);
                            if v == VEC1_ESCAPE {
                                v = v.wrapping_add(large_value(gb)?);
                            }
                            *value = v as f32;
                        }
                    } else {
                        pair[0] = (symbol >> 4) as f32;
                        pair[1] = (symbol & 15) as f32;
                    }
                }
            } else {
                vals = [
                    (symbol >> 12) as f32,
                    ((symbol >> 8) & 15) as f32,
                    ((symbol >> 4) & 15) as f32,
                    (symbol & 15) as f32,
                ];
            }
            for value in vals {
                if value != 0.0 {
                    coeffs[cur] = if gb.bit()? == 1 { value } else { -value };
                    num_zeros = 0;
                } else {
                    coeffs[cur] = 0.0;
                    num_zeros += 1;
                    rl_mode |= num_zeros > subframe_len >> 8;
                }
                cur += 1;
            }
        }

        if cur < subframe_len {
            coeffs[cur..].fill(0.0);
            // The reference ignores run/level errors and keeps what was decoded.
            let (run, level): (&[u16], &[f32]) = if table == 1 {
                (&COEF1_RUN, &COEF1_LEVEL)
            } else {
                (&COEF0_RUN, &COEF0_LEVEL)
            };
            let mask = subframe_len - 1;
            let mut offset = cur;
            while offset < subframe_len {
                let index = codes.coef[table].decode(gb)? as usize;
                let code = if table == 1 {
                    usize::from(COEF1_TABLE[index].0)
                } else {
                    usize::from(COEF0_SYMS[index])
                };
                if code > 1 {
                    offset += usize::from(run[code]);
                    let positive = gb.bit()? == 1;
                    coeffs[offset & mask] = if positive { level[code] } else { -level[code] };
                } else if code == 1 {
                    break;
                } else {
                    let value = large_value(gb)? as i32;
                    if gb.bit()? == 1 {
                        if gb.bit()? == 1 {
                            if gb.bit()? == 1 {
                                return Ok(());
                            }
                            offset += gb.read(esc_len)? as usize + 4;
                        } else {
                            offset += gb.read(2)? as usize + 1;
                        }
                    }
                    let positive = gb.bit()? == 1;
                    coeffs[offset & mask] = if positive { value } else { -value } as f32;
                }
                offset += 1;
            }
        }
        Ok(())
    }

    /// Reads (or resamples) the scale factors of every channel in the subframe.
    fn decode_scale_factors(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        let codes = codes();
        let num_bands = self.num_bands;
        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            let channel = &mut self.channels[c];
            let target = 1 - channel.scale_factor_idx;
            channel.scale_factors = target;
            if channel.reuse_sf {
                let offsets = &p.sf_offsets[self.table_idx][channel.table_idx];
                for b in 0..num_bands {
                    channel.saved_scale_factors[target][b] =
                        channel.saved_scale_factors[channel.scale_factor_idx][offsets[b]];
                }
            }
            if channel.cur_subframe == 0 || gb.bit()? == 1 {
                let sf = &mut channel.saved_scale_factors[target];
                if !channel.reuse_sf {
                    channel.scale_factor_step = gb.read(2)? as i32 + 1;
                    let mut val = 45 / channel.scale_factor_step;
                    for value in sf.iter_mut().take(num_bands) {
                        val += i32::from(SCALE_TABLE[codes.scale.decode(gb)? as usize].0) - 60;
                        *value = val;
                    }
                } else {
                    let mut b = 0;
                    while b < num_bands {
                        let idx =
                            usize::from(SCALE_RL_TABLE[codes.scale_rl.decode(gb)? as usize].0);
                        let (skip, val, positive) = match idx {
                            0 => {
                                let code = gb.read(14)?;
                                ((code & 0x3f) >> 1, (code >> 6) as i32, code & 1 == 1)
                            }
                            1 => break,
                            _ => (
                                u32::from(SCALE_RL_RUN[idx]),
                                i32::from(SCALE_RL_LEVEL[idx]),
                                gb.bit()? == 1,
                            ),
                        };
                        b += skip as usize;
                        if b >= num_bands {
                            return Err(invalid("scale factor coding"));
                        }
                        sf[b] += if positive { val } else { -val };
                        b += 1;
                    }
                }
                channel.scale_factor_idx = target;
                channel.table_idx = self.table_idx;
                channel.reuse_sf = true;
            }
            let sf = &channel.saved_scale_factors[channel.scale_factors][..num_bands];
            channel.max_scale_factor = sf.iter().copied().max().unwrap_or(0);
        }
        Ok(())
    }

    /// Undoes the channel decorrelation of every transformed group.
    fn inverse_channel_transform(&mut self, p: &Params) {
        let offsets = &p.sfb_offsets[self.table_idx];
        for g in 0..self.num_groups {
            let group = &self.groups[g];
            if !group.transform {
                continue;
            }
            let n = group.num_channels;
            for band in 0..self.num_bands {
                let start = offsets[band];
                let end = offsets[band + 1].min(self.subframe_len);
                if group.transform_band[band] {
                    let mut data = [0f32; MAX_CHANNELS];
                    for y in start..end {
                        for (k, value) in data.iter_mut().enumerate().take(n) {
                            let channel = &self.channels[group.channels[k]];
                            *value = channel.out[channel.coeffs + y];
                        }
                        for k in 0..n {
                            let row = &group.matrix[k * n..k * n + n];
                            let mut sum = 0f32;
                            for (value, weight) in data[..n].iter().zip(row) {
                                sum += value * weight;
                            }
                            let channel = &mut self.channels[group.channels[k]];
                            channel.out[channel.coeffs + y] = sum;
                        }
                    }
                } else if p.channels == 2 {
                    for k in 0..2 {
                        let channel = &mut self.channels[group.channels[k]];
                        let at = channel.coeffs;
                        for value in &mut channel.out[at + start..at + end] {
                            *value *= 181.0 / 128.0;
                        }
                    }
                }
            }
        }
    }

    /// Sine window overlap-add of each channel's new subframe onto its predecessor.
    fn window(&mut self, p: &Params) {
        for i in 0..self.channels_for_cur_subframe {
            let channel = &mut self.channels[self.channel_indexes[i]];
            let mut winlen = channel.prev_block_len;
            let mut start = channel.coeffs - (winlen >> 1);
            if self.subframe_len < winlen {
                start += (winlen - self.subframe_len) >> 1;
                winlen = self.subframe_len;
            }
            let window = &p.windows[(log2(winlen as u32) - BLOCK_MIN_BITS) as usize];
            let len = winlen >> 1;
            let out = &mut channel.out[start..start + winlen];
            for k in 0..len {
                let j = winlen - 1 - k;
                let s0 = out[k];
                let s1 = out[j];
                let (wi, wj) = (window[k], window[j]);
                out[k] = s0 * wj - s1 * wi;
                out[j] = s0 * wi + s1 * wj;
            }
            channel.prev_block_len = self.subframe_len;
        }
    }

    fn decode_subframe(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        let mut offset = p.samples_per_frame;
        let mut subframe_len = p.samples_per_frame;
        let mut total_samples = p.samples_per_frame * p.channels;
        let mut transmit_coeffs = false;

        for channel in &mut self.channels {
            channel.grouped = false;
            if offset > channel.decoded_samples {
                offset = channel.decoded_samples;
                subframe_len = channel.subframe_len[channel.cur_subframe.min(MAX_SUBFRAMES - 1)];
            }
        }
        self.channels_for_cur_subframe = 0;
        for (i, channel) in self.channels.iter_mut().enumerate() {
            total_samples = total_samples.saturating_sub(channel.decoded_samples);
            let len = channel.subframe_len[channel.cur_subframe.min(MAX_SUBFRAMES - 1)];
            if offset == channel.decoded_samples && subframe_len == len {
                total_samples = total_samples.saturating_sub(len);
                channel.decoded_samples += len;
                self.channel_indexes[self.channels_for_cur_subframe] = i;
                self.channels_for_cur_subframe += 1;
            }
        }
        if total_samples == 0 {
            self.parsed_all_subframes = true;
        }
        if subframe_len < p.min_samples_per_subframe {
            return Err(invalid("subframe length"));
        }

        self.table_idx = log2((p.samples_per_frame / subframe_len) as u32) as usize;
        self.num_bands = p.num_sfb[self.table_idx];
        let offsets = &p.sfb_offsets[self.table_idx];
        let offset = offset + (p.samples_per_frame >> 1);
        for i in 0..self.channels_for_cur_subframe {
            self.channels[self.channel_indexes[i]].coeffs = offset;
        }
        self.subframe_len = subframe_len;
        self.esc_len = log2(subframe_len as u32 - 1) + 1;

        // Extended header.
        if gb.bit()? == 1 {
            let mut num_fill_bits = gb.read(2)? as usize;
            if num_fill_bits == 0 {
                let len = gb.read(4)?;
                num_fill_bits = gb.read(len)? as usize + 1;
            }
            if gb.pos + num_fill_bits > self.reservoir.num_saved_bits {
                return Err(invalid("fill bit count"));
            }
            gb.skip(num_fill_bits)?;
        }
        if gb.bit()? == 1 {
            return Err(unsupported("reserved subframe bit"));
        }

        self.decode_channel_transform(p, gb)?;

        for i in 0..self.channels_for_cur_subframe {
            let channel = &mut self.channels[self.channel_indexes[i]];
            channel.transmit_coefs = gb.bit()? == 1;
            transmit_coeffs |= channel.transmit_coefs;
        }

        if transmit_coeffs {
            let mut quant_step = (90 * p.bits_per_sample as i32) >> 4;
            self.transmit_num_vec_coeffs = gb.bit()? == 1;
            if self.transmit_num_vec_coeffs {
                let num_bits = log2(subframe_len.div_ceil(4) as u32) + 1;
                for i in 0..self.channels_for_cur_subframe {
                    let num_vec_coeffs = (gb.read(num_bits)? as usize) << 2;
                    if num_vec_coeffs > subframe_len {
                        return Err(invalid("vector coded coefficient count"));
                    }
                    self.channels[self.channel_indexes[i]].num_vec_coeffs = num_vec_coeffs;
                }
            } else {
                for i in 0..self.channels_for_cur_subframe {
                    self.channels[self.channel_indexes[i]].num_vec_coeffs = subframe_len;
                }
            }
            let raw = gb.read(6)? as i32;
            let mut step = if raw >= 32 { raw - 64 } else { raw };
            quant_step += step;
            if step == -32 || step == 31 {
                let negative = step == -32;
                let mut quant = 0i32;
                while gb.pos + 5 < self.reservoir.num_saved_bits {
                    step = gb.read(5)? as i32;
                    if step != 31 {
                        break;
                    }
                    quant += 31;
                }
                let total = quant + step;
                quant_step += if negative { -total } else { total };
            }

            if self.channels_for_cur_subframe == 1 {
                self.channels[self.channel_indexes[0]].quant_step = quant_step;
            } else {
                let modifier_len = gb.read(3)?;
                for i in 0..self.channels_for_cur_subframe {
                    let channel = &mut self.channels[self.channel_indexes[i]];
                    channel.quant_step = quant_step;
                    if gb.bit()? == 1 {
                        channel.quant_step += if modifier_len > 0 {
                            gb.read(modifier_len)? as i32 + 1
                        } else {
                            1
                        };
                    }
                }
            }
            self.decode_scale_factors(p, gb)?;
        }

        for i in 0..self.channels_for_cur_subframe {
            let c = self.channel_indexes[i];
            if self.channels[c].transmit_coefs && gb.pos < self.reservoir.num_saved_bits {
                self.decode_coeffs(gb, c)?;
            } else {
                let channel = &mut self.channels[c];
                let at = channel.coeffs;
                channel.out[at..at + subframe_len].fill(0.0);
            }
        }

        if transmit_coeffs {
            let size = (log2(subframe_len as u32) - BLOCK_MIN_BITS) as usize;
            // The scale that maps the integer spectrum to [-1, 1] with the half inverse
            // MDCT of the reference (a power of two, so it rounds nothing).
            let scale = 1.0
                / f64::from(1u32 << (BLOCK_MIN_BITS as usize + size - 1))
                / (1u64 << (p.bits_per_sample - 1)) as f64;
            let scale = -(scale as f32);
            self.inverse_channel_transform(p);
            for i in 0..self.channels_for_cur_subframe {
                let c = self.channel_indexes[i];
                let channel = &self.channels[c];
                let sf = &channel.saved_scale_factors[channel.scale_factors];
                for b in 0..self.num_bands {
                    let start = offsets[b];
                    let end = offsets[b + 1].min(subframe_len);
                    let exp = channel.quant_step
                        - (channel.max_scale_factor - sf[b]) * channel.scale_factor_step;
                    let quant = (std::f64::consts::LOG2_10 * (f64::from(exp) / 20.0)).exp2() as f32;
                    for (t, &x) in self.tmp[start..end]
                        .iter_mut()
                        .zip(&channel.out[channel.coeffs + start..channel.coeffs + end])
                    {
                        *t = x * quant;
                    }
                }
                for (input, &t) in self.imdct_in[..subframe_len]
                    .iter_mut()
                    .zip(&self.tmp[..subframe_len])
                {
                    *input = t * scale;
                }
                let imdct = self.imdct[size]
                    .as_mut()
                    .ok_or_else(|| invalid("subframe length"))?;
                imdct.imdct(
                    &self.imdct_in[..subframe_len],
                    &mut self.imdct_out[..2 * subframe_len],
                );
                let channel = &mut self.channels[c];
                let at = channel.coeffs;
                let half = subframe_len / 2;
                channel.out[at..at + subframe_len]
                    .copy_from_slice(&self.imdct_out[half..half + subframe_len]);
            }
        }

        self.window(p);

        for i in 0..self.channels_for_cur_subframe {
            let channel = &mut self.channels[self.channel_indexes[i]];
            if channel.cur_subframe >= channel.num_subframes {
                return Err(invalid("subframe beyond the tiling"));
            }
            channel.cur_subframe += 1;
        }
        Ok(())
    }

    /// Decodes one frame from the reservoir. Returns whether more frames follow, and
    /// stores the frame's samples (planar) in `frame` unless it is the skipped first frame.
    fn decode_frame(&mut self, p: &Params, frame: &mut Option<Vec<Vec<f32>>>) -> bool {
        let reservoir = std::mem::take(&mut self.reservoir.data);
        let mut gb = Bits::new(&reservoir, self.reservoir.num_saved_bits);
        gb.pos = self.reservoir.pos;
        let result = self.decode_frame_bits(p, &mut gb, frame);
        self.reservoir.pos = gb.pos;
        self.reservoir.data = reservoir;
        match result {
            Ok(more) => more,
            Err(_) => {
                self.packet_loss = true;
                false
            }
        }
    }

    fn decode_frame_bits(
        &mut self,
        p: &Params,
        gb: &mut Bits,
        frame: &mut Option<Vec<Vec<f32>>>,
    ) -> Result<bool> {
        let len = if p.len_prefix {
            gb.read(p.log2_frame_size)? as usize
        } else {
            0
        };
        self.decode_tilehdr(p, gb)?;

        // Post-processing transform.
        if p.channels > 1 && gb.bit()? == 1 && gb.bit()? == 1 {
            gb.skip(4 * p.channels * p.channels)?;
        }
        if p.dynamic_range_compression {
            gb.read(8)?;
        }
        let trim_bits = log2(2 * p.samples_per_frame as u32);
        if gb.bit()? == 1 {
            if gb.bit()? == 1 {
                self.trim_start = gb.read(trim_bits)? as usize;
            }
            if gb.bit()? == 1 {
                self.trim_end = gb.read(trim_bits)? as usize;
            }
        } else {
            self.trim_start = 0;
            self.trim_end = 0;
        }

        self.parsed_all_subframes = false;
        for channel in &mut self.channels {
            channel.decoded_samples = 0;
            channel.cur_subframe = 0;
            channel.reuse_sf = false;
        }
        while !self.parsed_all_subframes {
            self.decode_subframe(p, gb)?;
        }

        let spf = p.samples_per_frame;
        let output: Vec<Vec<f32>> = self
            .channels
            .iter()
            .map(|channel| channel.out[..spf].to_vec())
            .collect();
        for channel in &mut self.channels {
            channel.out.copy_within(spf..spf + spf / 2, 0);
        }
        if self.skip_frame {
            self.skip_frame = false;
        } else {
            *frame = Some(output);
        }

        let consumed = gb.pos - self.reservoir.frame_offset;
        if p.len_prefix {
            if len != consumed + 2 {
                return Err(invalid("frame length"));
            }
            gb.skip(len - consumed - 1)?;
        } else {
            while gb.pos < self.reservoir.num_saved_bits && gb.bit()? == 0 {}
        }
        // A trailer past the reservoir reads as "no more frames".
        Ok(gb.left() > 0 && gb.bit()? == 1)
    }

    /// One call of the reference's packet decoder on `block`, starting at bit `pos`.
    /// Returns the frame it produced, and an error that drops the rest of the packet (the
    /// reference still outputs a frame decoded before the error, untrimmed).
    fn decode_call(
        &mut self,
        p: &Params,
        block: &[u8],
        pos: &mut usize,
        first: bool,
    ) -> (Option<Vec<Vec<f32>>>, Result<()>) {
        let mut pgb = Bits::new(block, block.len() * 8);
        pgb.pos = *pos;
        let mut frame = None;
        let result = self.decode_call_bits(p, &mut pgb, first, &mut frame);
        *pos = pgb.pos;
        if result.is_err() {
            self.packet_loss = true;
        }
        if self.packet_loss {
            return (frame, Err(invalid("packet loss")));
        }
        let Some(mut frame) = frame else {
            self.trim_start = 0;
            self.trim_end = 0;
            return (None, Ok(()));
        };
        let mut len = p.samples_per_frame;
        let mut keep = true;
        if self.trim_start > 0 {
            if self.trim_start < len {
                for plane in &mut frame {
                    plane.drain(..self.trim_start);
                }
                len -= self.trim_start;
            } else {
                keep = false;
            }
            self.trim_start = 0;
        }
        if self.trim_end > 0 {
            if self.trim_end < len {
                for plane in &mut frame {
                    plane.truncate(len - self.trim_end);
                }
            } else {
                keep = false;
            }
            self.trim_end = 0;
        }
        (keep.then_some(frame), Ok(()))
    }

    fn decode_call_bits(
        &mut self,
        p: &Params,
        pgb: &mut Bits,
        first: bool,
        frame: &mut Option<Vec<Vec<f32>>>,
    ) -> Result<()> {
        if first {
            self.packet_done = false;
            let sequence = pgb.read(4)?;
            pgb.skip(2)?;
            let mut num_bits_prev_frame = pgb.read(p.log2_frame_size)? as usize;
            if !self.packet_loss && (self.packet_sequence_number + 1) & 0xf != sequence {
                self.packet_loss = true;
            }
            self.packet_sequence_number = sequence;
            if num_bits_prev_frame > 0 {
                let remaining = pgb.left();
                if num_bits_prev_frame >= remaining {
                    num_bits_prev_frame = remaining;
                    self.packet_done = true;
                }
                self.save_bits(pgb, num_bits_prev_frame, true)?;
                if !self.packet_loss {
                    self.decode_frame(p, frame);
                }
            }
            if self.packet_loss {
                self.reservoir.num_saved_bits = 0;
                self.packet_loss = false;
            }
        } else {
            let remaining = pgb.left();
            let size_bits = p.log2_frame_size as usize;
            let frame_size = if p.len_prefix && remaining > size_bits {
                let mut peek = Bits::new(pgb.data, pgb.end);
                peek.pos = pgb.pos;
                peek.read(p.log2_frame_size)? as usize
            } else {
                0
            };
            if frame_size > 0 && frame_size <= remaining {
                self.save_bits(pgb, frame_size, false)?;
                if !self.packet_loss {
                    self.packet_done = !self.decode_frame(p, frame);
                }
            } else if !p.len_prefix && self.reservoir.num_saved_bits > self.reservoir.pos {
                self.packet_done = !self.decode_frame(p, frame);
            } else {
                self.packet_done = true;
            }
        }
        let remaining = pgb.left();
        if self.packet_done && !self.packet_loss && remaining > 0 {
            self.save_bits(pgb, remaining, false)?;
        }
        Ok(())
    }

    /// Decodes a packet of whole blocks into planar frames. On error the frames decoded
    /// before it are still returned, and the rest of the packet is dropped. Returns whether
    /// the first frame came from the packet's first call, the only one that carries the
    /// packet's timestamp in the reference.
    fn decode_packet(
        &mut self,
        p: &Params,
        data: &[u8],
        frames: &mut Vec<Vec<Vec<f32>>>,
    ) -> (bool, Result<()>) {
        let mut timed = false;
        let result = self.decode_blocks(p, data, frames, &mut timed);
        (timed, result)
    }

    fn decode_blocks(
        &mut self,
        p: &Params,
        data: &[u8],
        frames: &mut Vec<Vec<Vec<f32>>>,
        timed: &mut bool,
    ) -> Result<()> {
        let mut rest = data;
        let mut packet_first_call = true;
        loop {
            if rest.len() < p.block_align {
                self.packet_loss = true;
                return Err(invalid("packet shorter than its block alignment"));
            }
            let (block, next) = rest.split_at(p.block_align);
            let mut pos = 0;
            let mut first = true;
            let mut calls = 0;
            while first || pos >> 3 < block.len() {
                let (frame, result) = self.decode_call(p, block, &mut pos, first);
                if let Some(frame) = frame {
                    *timed |= packet_first_call;
                    frames.push(frame);
                }
                result?;
                packet_first_call = false;
                first = false;
                calls += 1;
                if calls > MAX_CALLS_PER_BLOCK {
                    self.packet_loss = true;
                    return Err(invalid("block does not advance"));
                }
            }
            rest = next;
            if rest.is_empty() {
                return Ok(());
            }
        }
    }

    fn flush(&mut self, p: &Params) {
        for channel in &mut self.channels {
            channel.out[..p.samples_per_frame].fill(0.0);
        }
        self.packet_loss = true;
        self.skip_frame = true;
    }
}

/// `ff_wma_get_large_val`: an 8, 16, 24 or 31 bit value.
fn large_value(gb: &mut Bits) -> Result<u32> {
    let mut bits = 8;
    if gb.bit()? == 1 {
        bits += 8;
        if gb.bit()? == 1 {
            bits += 8;
            if gb.bit()? == 1 {
                bits += 7;
            }
        }
    }
    gb.read(bits)
}

/// Reads the length of the subframe starting at `offset`.
fn decode_subframe_length(p: &Params, gb: &mut Bits, offset: usize) -> Result<usize> {
    if offset == p.samples_per_frame - p.min_samples_per_subframe {
        return Ok(p.min_samples_per_subframe);
    }
    let shift = if p.max_subframe_len_bit {
        if gb.bit()? == 1 {
            1 + gb.read(p.subframe_len_bits - 1)?
        } else {
            0
        }
    } else {
        gb.read(p.subframe_len_bits)?
    };
    let len = p.samples_per_frame >> shift.min(31);
    if len < p.min_samples_per_subframe || len > p.samples_per_frame {
        return Err(invalid("subframe length"));
    }
    Ok(len)
}

/// Streaming WMA Pro decoder; one interleaved [`AudioFrame`] per packet.
pub struct Decoder {
    params: Params,
    state: State,
    time_base: Rational,
    /// The last timestamp taken from a packet and the samples per channel output since.
    timeline: Option<(i64, usize)>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// Builds a decoder for a `wmapro` stream. `coding` carries the container's block
    /// alignment, which is required; streams the reference does not decode either report
    /// [`Error::Unsupported`].
    pub fn new(stream: &StreamInfo, coding: AudioCoding) -> Result<Self> {
        if !is_wma_pro(&stream.codec) {
            return Err(Error::Unsupported(format!(
                "codec {:?} is not WMA Pro",
                stream.codec
            )));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(invalid("time base"));
        }
        let params = Params::new(stream, coding)?;
        let state = State::new(&params)?;
        Ok(Self {
            params,
            state,
            time_base: stream.time_base,
            timeline: None,
            pending: VecDeque::new(),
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
        self.params.samples_per_frame
    }

    /// The speaker mask of the extradata (zero when the stream states none).
    pub fn channel_mask(&self) -> u32 {
        self.params.channel_mask
    }

    /// Decodes one packet into interleaved samples. On error the samples decoded before it
    /// are returned alongside. The flag tells whether they start with the frame that takes
    /// the packet's timestamp; otherwise they continue the previous output.
    fn decode(&mut self, data: &[u8]) -> (Vec<f32>, bool, Result<()>) {
        let mut frames = Vec::new();
        let (timed, result) = self.state.decode_packet(&self.params, data, &mut frames);
        let channels = self.params.channels;
        let total: usize = frames.iter().map(|frame| frame[0].len()).sum();
        let mut out = Vec::with_capacity(total * channels);
        for frame in &frames {
            for i in 0..frame[0].len() {
                for plane in frame {
                    out.push(plane[i]);
                }
            }
        }
        if out.iter().any(|sample| !sample.is_finite()) {
            for channel in &mut self.state.channels {
                if channel.out.iter().any(|sample| !sample.is_finite()) {
                    channel.out.fill(0.0);
                }
            }
            return (Vec::new(), false, Err(invalid("non-finite output")));
        }
        (out, timed, result)
    }

    /// Decodes one packet (whole blocks of `block_align` bytes) into interleaved samples.
    pub fn decode_packet(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        let (samples, _, result) = self.decode(data);
        result.map(|()| samples)
    }

    fn duration(&self, samples: usize) -> i64 {
        let ticks = samples as i128 * i128::from(self.time_base.den)
            / (i128::from(self.time_base.num) * i128::from(self.params.sample_rate));
        ticks.clamp(0, i128::from(i64::MAX)) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let (samples, timed, result) = self.decode(&packet.data);
        if !samples.is_empty() {
            let channels = self.params.channels;
            // As in the reference, only a frame from the packet's first call takes the
            // packet's timestamp; the others continue the timeline.
            let (base, done) = match (self.timeline, packet.pts) {
                (_, Some(pts)) if timed => (pts, 0),
                (Some(timeline), _) => timeline,
                (None, pts) => (pts.unwrap_or(0), 0),
            };
            let pts = base.saturating_add(self.duration(done));
            self.timeline = Some((base, done + samples.len() / channels));
            self.pending.push_back(AudioFrame {
                pts,
                sample_rate: self.params.sample_rate,
                channels: channels as u16,
                samples,
            });
        }
        result
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.timeline = None;
        self.state.flush(&self.params);
    }
}
