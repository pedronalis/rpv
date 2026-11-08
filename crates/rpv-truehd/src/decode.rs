//! MLP and TrueHD access-unit decoder.
//!
//! The stream is a sequence of access units. A major sync unit carries the stream parameters,
//! then every substream has a header (length, presence flags) and a sequence of blocks. Each
//! block may repeat the restart header (channel assignment, noise seed, checksum) and the
//! decoding parameters (block size, matrices, output shifts, quantisation, filters, Huffman
//! coding). Residuals are Huffman/LSB coded, prediction filters restore the PCM values, the
//! primitive matrices remix channels, and the pack stage writes interleaved integer samples.
//!
//! Arithmetic is deliberately fixed point and matches the reference implementation operation by
//! operation: FIR/IIR accumulators are 64 bit before the shift, matrices use 2.14 coefficients,
//! and the output shift/mask happen in the same order. That is what makes the output bit exact.

use crate::bits::{BitReader, sign_extend};
use crate::crc::{checksum8, checksum16, parity, restart_checksum};
use crate::huff;
use crate::tables::*;
use rpv_core::{Error, Result};

pub const MAX_CHANNELS: usize = 8;
pub const MAX_MATRICES: usize = 8;
pub const MAX_SUBSTREAMS: usize = 4;
pub const MAX_FIR_ORDER: usize = 8;
pub const MAX_IIR_ORDER: usize = 4;
pub const MAX_BLOCKSIZE: usize = 160;
pub const MAX_BLOCKSIZE_POW2: usize = 256;

const SYNC_MLP: u8 = 0xbb;
const SYNC_TRUEHD: u8 = 0xba;

const PARAM_BLOCKSIZE: u8 = 1 << 7;
const PARAM_MATRIX: u8 = 1 << 6;
const PARAM_OUTSHIFT: u8 = 1 << 5;
const PARAM_QUANTSTEP: u8 = 1 << 4;
const PARAM_FIR: u8 = 1 << 3;
const PARAM_IIR: u8 = 1 << 2;
const PARAM_HUFFOFFSET: u8 = 1 << 1;
const PARAM_PRESENCE: u8 = 1 << 0;

const FIR: usize = 0;
const IIR: usize = 1;

/// Data table of the noise generator used by 0x31eb restart headers.
const NOISE_TABLE: [i8; 256] = [
    30, 51, 22, 54, 3, 7, -4, 38, 14, 55, 46, 81, 22, 58, -3, 2, 52, 31, -7, 51, 15, 44, 74, 30,
    85, -17, 10, 33, 18, 80, 28, 62, 10, 32, 23, 69, 72, 26, 35, 17, 73, 60, 8, 56, 2, 6, -2, -5,
    51, 4, 11, 50, 66, 76, 21, 44, 33, 47, 1, 26, 64, 48, 57, 40, 38, 16, -10, -28, 92, 22, -18,
    29, -10, 5, -13, 49, 19, 24, 70, 34, 61, 48, 30, 14, -6, 25, 58, 33, 42, 60, 67, 17, 54, 17,
    22, 30, 67, 44, -9, 50, -11, 43, 40, 32, 59, 82, 13, 49, -14, 55, 60, 36, 48, 49, 31, 47, 15,
    12, 4, 65, 1, 23, 29, 39, 45, -2, 84, 69, 0, 72, 37, 57, 27, 41, -15, -16, 35, 31, 14, 61, 24,
    0, 27, 24, 16, 41, 55, 34, 53, 9, 56, 12, 25, 29, 53, 5, 20, -20, -8, 20, 13, 28, -3, 78, 38,
    16, 11, 62, 46, 29, 21, 24, 46, 65, 43, -23, 89, 18, 74, 21, 38, -12, 19, 12, -19, 8, 15, 33,
    4, 57, 9, -8, 36, 35, 26, 28, 7, 83, 63, 79, 75, 11, 3, 87, 37, 47, 34, 40, 39, 19, 20, 42, 27,
    34, 39, 77, 13, 42, 59, 64, 45, -1, 32, 37, 45, -5, 53, -6, 7, 36, 50, 23, 6, 32, 9, -21, 18,
    71, 27, 52, -25, 31, 35, 42, -1, 68, 63, 52, 26, 43, 66, 37, 41, 25, 40, 70,
];

#[derive(Clone, Copy, Debug, Default)]
struct FilterParams {
    order: u8,
    shift: u8,
    state: [i32; MAX_FIR_ORDER],
}

#[derive(Clone, Copy, Debug)]
struct ChannelParams {
    filter: [FilterParams; 2],
    coeff: [[i32; MAX_FIR_ORDER]; 2],
    huff_offset: i16,
    sign_huff_offset: i32,
    codebook: u8,
    huff_lsbs: u8,
}

impl Default for ChannelParams {
    fn default() -> Self {
        Self {
            filter: [FilterParams::default(); 2],
            coeff: [[0; MAX_FIR_ORDER]; 2],
            huff_offset: 0,
            sign_huff_offset: -(1 << 23),
            codebook: 0,
            huff_lsbs: 24,
        }
    }
}

#[derive(Clone, Debug)]
struct SubStream {
    restart_seen: bool,
    end_of_stream: bool,

    noise_type: u16,
    min_channel: u8,
    max_channel: u8,
    coded_channels: u64,
    max_matrix_channel: u8,
    ch_assign: [u8; MAX_CHANNELS],
    mask: u64,
    channel_params: [ChannelParams; MAX_CHANNELS],

    noise_shift: u8,
    noisegen_seed: u32,
    data_check_present: bool,
    param_presence_flags: u8,

    num_primitive_matrices: u8,
    matrix_out_ch: [u8; MAX_MATRICES],
    lsb_bypass: [bool; MAX_MATRICES],
    matrix_coeff: [[i32; MAX_CHANNELS]; MAX_MATRICES],
    matrix_noise_shift: [u8; MAX_MATRICES],

    quant_step_size: [u8; MAX_CHANNELS],
    blocksize: u16,
    blockpos: u16,
    output_shift: [i8; MAX_CHANNELS],
    lossless_check_data: i32,

    /// Integrity-check counters for this substream (valid streams keep every counter at zero).
    pub restart_checksum_failures: u64,
    pub lossless_check_failures: u64,
    pub parity_failures: u64,
    pub checksum_failures: u64,

    // These two change counters only cover the current access unit; FFmpeg resets them per
    // substream before the block loop, so keeping them here is equivalent.
    matrix_changed: u16,
    filter_changed: [[u16; 2]; MAX_CHANNELS],
}

impl Default for SubStream {
    fn default() -> Self {
        Self {
            restart_seen: false,
            end_of_stream: false,
            noise_type: 0,
            min_channel: 0,
            max_channel: 0,
            coded_channels: 0,
            max_matrix_channel: 0,
            ch_assign: [0; MAX_CHANNELS],
            mask: 0,
            channel_params: [ChannelParams::default(); MAX_CHANNELS],
            noise_shift: 0,
            noisegen_seed: 0,
            data_check_present: false,
            param_presence_flags: 0,
            num_primitive_matrices: 0,
            matrix_out_ch: [0; MAX_MATRICES],
            lsb_bypass: [false; MAX_MATRICES],
            matrix_coeff: [[0; MAX_CHANNELS]; MAX_MATRICES],
            matrix_noise_shift: [0; MAX_MATRICES],
            quant_step_size: [0; MAX_CHANNELS],
            blocksize: 0,
            blockpos: 0,
            output_shift: [0; MAX_CHANNELS],
            lossless_check_data: -1i32,
            restart_checksum_failures: 0,
            lossless_check_failures: 0,
            parity_failures: 0,
            checksum_failures: 0,
            matrix_changed: 0,
            filter_changed: [[0; 2]; MAX_CHANNELS],
        }
    }
}

/// One decoded access unit, in the native integer sample scale of the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedFrame {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u32,
    /// Interleaved samples in FFmpeg's integer output scale: 24 bit (s32) for streams wider than
    /// 16 bits, 16 bit (s16) otherwise.
    pub samples: Vec<i32>,
}

struct MajorInfo {
    group1_bits: u8,
    group2_bits: u8,
    group1_samplerate: u32,
    group2_samplerate: u32,
    ratebits: u32,
    channel_arrangement: u32,
    layout_mlp: u64,
    channels_thd_stream1: u8,
    channels_thd_stream2: u8,
    layout_thd_stream1: u64,
    layout_thd_stream2: u64,
}

/// Stateful MLP/TrueHD decoder. One instance decodes one substream stream.
pub struct Decoder {
    is_truehd: bool,
    params_valid: bool,
    major_sync_header_size: usize,
    is_major_sync_unit: bool,
    num_substreams: u8,
    max_decoded_substream: u8,
    access_unit_size: usize,
    access_unit_size_pow2: usize,
    needs_reordering: bool,
    substream_info: u8,
    sample_rate: u32,
    bits_per_sample: u32,

    substream: [SubStream; MAX_SUBSTREAMS],
    noise_buffer: [i8; MAX_BLOCKSIZE_POW2],
    bypassed_lsbs: [[u8; MAX_CHANNELS]; MAX_BLOCKSIZE],
    sample_buffer: [[i32; MAX_CHANNELS]; MAX_BLOCKSIZE],
}

impl Decoder {
    pub fn new(is_truehd: bool) -> Self {
        Self {
            is_truehd,
            params_valid: false,
            major_sync_header_size: 0,
            is_major_sync_unit: false,
            num_substreams: 0,
            max_decoded_substream: 0,
            access_unit_size: 0,
            access_unit_size_pow2: 0,
            needs_reordering: false,
            substream_info: 0,
            sample_rate: 0,
            bits_per_sample: 0,
            substream: std::array::from_fn(|_| SubStream::default()),
            noise_buffer: [0; MAX_BLOCKSIZE_POW2],
            bypassed_lsbs: [[0; MAX_CHANNELS]; MAX_BLOCKSIZE],
            sample_buffer: [[0; MAX_CHANNELS]; MAX_BLOCKSIZE],
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channel_mask(&self) -> u64 {
        // An EOS access unit still returns valid PCM, then invalidates stream
        // parameters. Preserve its layout for the frame just returned.
        self.substream[self.max_decoded_substream as usize].mask
    }

    pub fn channels(&self) -> usize {
        if !self.params_valid {
            return 0;
        }
        mask_count(self.substream[self.max_decoded_substream as usize].mask)
    }

    /// Number of CRC, parity and lossless checks that failed since construction.
    pub fn integrity_failures(&self) -> u64 {
        self.substream
            .iter()
            .map(|s| {
                s.restart_checksum_failures
                    + s.lossless_check_failures
                    + s.parity_failures
                    + s.checksum_failures
            })
            .sum()
    }

    pub fn flush(&mut self) {
        self.params_valid = false;
        for s in self
            .substream
            .iter_mut()
            .take(self.max_decoded_substream as usize + 1)
        {
            s.lossless_check_data = -1i32;
        }
    }

    /// Decodes one complete access unit. Returns `None` when a frame without parameters is
    /// skipped, which is the normal state after a corrupt or flushed stream.
    pub fn decode_access_unit(&mut self, data: &[u8]) -> Result<Option<DecodedFrame>> {
        if data.len() < 4 {
            return Err(Error::Invalid("short MLP access unit".into()));
        }
        let raw = u16::from_be_bytes([data[0], data[1]]);
        let length = ((raw & 0x0fff) as usize) * 2;
        if length < 4 || length > data.len() {
            return Err(Error::Invalid("bad MLP access unit length".into()));
        }

        let mut gb = BitReader::new(&data[4..length]);
        self.is_major_sync_unit = false;
        let mut header_size = 4usize;
        if gb.peek(31) == (0xf8_726fbau32 >> 1) {
            self.read_major_sync(&mut gb)?;
            self.is_major_sync_unit = true;
            header_size += self.major_sync_header_size;
            if header_size > length {
                return Err(Error::Invalid("major sync larger than packet".into()));
            }
        }

        if !self.params_valid {
            return Ok(None);
        }

        let mut substream_start = 0usize;
        let mut substr_header_size = 0usize;
        let mut parity_present = [false; MAX_SUBSTREAMS];
        let mut data_len = [0usize; MAX_SUBSTREAMS];

        for substr in 0..self.num_substreams as usize {
            let extraword_present = gb.read_bit()? != 0;
            let nonrestart_substr = gb.read_bit()? != 0;
            let checkdata_present = gb.read_bit()? != 0;
            gb.skip(1);
            let end = (gb.read(12)? as usize) * 2;
            substr_header_size += 2;

            if extraword_present {
                if !self.is_truehd {
                    return Err(Error::Invalid("extraword in MLP".into()));
                }
                gb.skip(16);
                substr_header_size += 2;
            }

            if length < header_size + substr_header_size {
                return Err(Error::Invalid("insufficient MLP headers".into()));
            }
            if nonrestart_substr == self.is_major_sync_unit {
                return Err(Error::Invalid("invalid nonrestart substream flag".into()));
            }

            let mut end = end;
            if end + header_size + substr_header_size > length {
                end = length - header_size - substr_header_size;
            }
            if end < substream_start {
                return Err(Error::Invalid("MLP substream end before start".into()));
            }
            if substr > self.max_decoded_substream as usize {
                continue;
            }
            parity_present[substr] = checkdata_present;
            data_len[substr] = end - substream_start;
            substream_start = end;
        }

        let header_parity =
            parity(&data[..4]) ^ parity(&data[header_size..header_size + substr_header_size]);
        if ((header_parity >> 4) ^ header_parity) & 0x0f != 0x0f {
            return Err(Error::Invalid("MLP header parity".into()));
        }

        let max_substr = self.max_decoded_substream as usize;
        let channels = mask_count(self.substream[max_substr].mask);
        let substream_info = self.substream_info;
        let mut offset = header_size + substr_header_size;
        for substr in 0..=max_substr {
            let len = data_len[substr];
            let Some(sub_data) = data.get(offset..offset + len) else {
                return Err(Error::Invalid("MLP substream outside packet".into()));
            };
            offset += len;
            let mut gb = BitReader::new(sub_data);
            let mut skipped = false;
            let previous_max = if substr > 0 {
                self.substream[substr - 1].max_channel
            } else {
                0
            };
            let final_coded = self.substream[max_substr].coded_channels;

            {
                let s = &mut self.substream[substr];
                s.matrix_changed = 0;
                s.filter_changed = [[0; 2]; MAX_CHANNELS];
                s.blockpos = 0;

                loop {
                    if gb.read_bit()? == 1 {
                        if gb.read_bit()? == 1 {
                            match s.read_restart_header(
                                &mut gb,
                                sub_data,
                                self.is_truehd,
                                self.needs_reordering,
                                substr,
                                self.max_decoded_substream,
                            ) {
                                Ok(()) => s.restart_seen = true,
                                Err(_) => skipped = true,
                            }
                        }
                        if !skipped
                            && (!s.restart_seen
                                || s.read_decoding_params(
                                    &mut gb,
                                    self.is_truehd,
                                    self.access_unit_size,
                                )
                                .is_err())
                        {
                            skipped = true;
                        }
                    }

                    if !skipped {
                        if !s.restart_seen
                            || overlaps_skipped(
                                s,
                                substr,
                                max_substr,
                                previous_max,
                                final_coded,
                                channels,
                                substream_info,
                            )
                        {
                            skipped = true;
                        } else {
                            read_block_data(
                                s,
                                &mut gb,
                                &mut self.bypassed_lsbs,
                                &mut self.sample_buffer,
                                self.access_unit_size,
                            )?;
                            if gb.position() >= len * 8 {
                                return Err(Error::Invalid("MLP substream length mismatch".into()));
                            }
                        }
                    }

                    if skipped || gb.read_bit()? == 1 {
                        break;
                    }
                }
            }

            if !skipped {
                gb.skip_to_16();
                let remaining = len as isize * 8 - gb.position() as isize;
                if remaining >= 32 {
                    if gb.read(16)? != 0xd234 {
                        return Err(Error::Invalid("MLP end-of-stream marker".into()));
                    }
                    let shorten_by = gb.read(16)?;
                    let s = &mut self.substream[substr];
                    if self.is_truehd && shorten_by & 0x2000 != 0 {
                        let shorten = (shorten_by & 0x1fff) as u16;
                        s.blockpos -= shorten.min(s.blockpos);
                    } else if !self.is_truehd && shorten_by != 0xd234 {
                        return Err(Error::Invalid("MLP end-of-stream value".into()));
                    }
                    s.end_of_stream = true;
                }

                if parity_present[substr] {
                    if len as isize * 8 - gb.position() as isize != 16 || len < 2 {
                        return Err(Error::Invalid("MLP substream length mismatch".into()));
                    }
                    let stored_parity = parity(&sub_data[..len - 2]);
                    let stored_checksum = checksum8(&sub_data[..len - 2])
                        .ok_or_else(|| Error::Invalid("MLP checksum".into()))?;
                    let read_parity = gb.read(8)? as u8;
                    let read_checksum = gb.read(8)? as u8;
                    // These are stream-consistency checks, like the lossless check: a mismatch
                    // tells the caller the packet was damaged but does not change valid audio.
                    let s = &mut self.substream[substr];
                    if read_parity ^ stored_parity != 0xa9 {
                        s.parity_failures += 1;
                    }
                    if read_checksum != stored_checksum {
                        s.checksum_failures += 1;
                    }
                }

                if len * 8 != gb.position() {
                    return Err(Error::Invalid("MLP substream length mismatch".into()));
                }
            }
        }

        let output = {
            let s = &mut self.substream[max_substr];
            output_data(
                s,
                &mut self.sample_buffer,
                &self.bypassed_lsbs,
                &mut self.noise_buffer,
                self.access_unit_size_pow2,
                self.bits_per_sample,
                self.sample_rate,
                self.is_truehd,
            )?
        };

        for s in self.substream.iter_mut().take(max_substr + 1) {
            if s.end_of_stream {
                s.lossless_check_data = -1i32;
                s.end_of_stream = false;
                self.params_valid = false;
            }
        }

        Ok(Some(output))
    }

    fn read_major_sync(&mut self, gb: &mut BitReader) -> Result<()> {
        let data = gb.data();
        let mut header_size = 28usize;
        if data.len() >= 28
            && u32::from_be_bytes([data[0], data[1], data[2], data[3]]) == 0xf8_726fba
        {
            let has_extension = data[25] & 1 != 0;
            if has_extension {
                header_size += 2 + (data[26] >> 4) as usize * 2;
            }
        }
        if data.len() * 8 < header_size * 8 {
            return Err(Error::Invalid("short MLP major sync".into()));
        }
        let stored = u16::from_le_bytes([data[header_size - 2], data[header_size - 1]]);
        if checksum16(&data[..header_size - 2]) != Some(stored) {
            return Err(Error::Invalid("major sync checksum".into()));
        }

        if gb.read(24)? != 0xf8_726f {
            return Err(Error::Invalid("major sync words".into()));
        }
        let stream_type = gb.read(8)? as u8;
        let info = if stream_type == SYNC_MLP {
            let group1_bits = mlp_quant(gb.read(4)? as usize);
            let group2_bits = mlp_quant(gb.read(4)? as usize);
            let ratebits = gb.read(4)?;
            let group1_samplerate = mlp_samplerate(ratebits);
            let group2_samplerate = mlp_samplerate(gb.read(4)?);
            gb.skip(11);
            let channel_arrangement = gb.read(5)?;
            MajorInfo {
                group1_bits,
                group2_bits,
                group1_samplerate,
                group2_samplerate,
                ratebits,
                channel_arrangement,
                layout_mlp: MLP_LAYOUT[channel_arrangement as usize],
                channels_thd_stream1: 0,
                channels_thd_stream2: 0,
                layout_thd_stream1: 0,
                layout_thd_stream2: 0,
            }
        } else if stream_type == SYNC_TRUEHD {
            let ratebits = gb.read(4)?;
            gb.skip(4);
            let _channel_modifier_thd_stream0 = gb.read(2)?;
            let _channel_modifier_thd_stream1 = gb.read(2)?;
            let channel_arrangement = gb.read(5)?;
            let channels_thd_stream1 = truehd_channels(channel_arrangement);
            let layout_thd_stream1 = truehd_layout(channel_arrangement);
            let _channel_modifier_thd_stream2 = gb.read(2)?;
            let channel_arrangement2 = gb.read(13)?;
            MajorInfo {
                group1_bits: 24,
                group2_bits: 0,
                group1_samplerate: mlp_samplerate(ratebits),
                group2_samplerate: 0,
                ratebits,
                channel_arrangement,
                layout_mlp: 0,
                channels_thd_stream1,
                channels_thd_stream2: truehd_channels(channel_arrangement2),
                layout_thd_stream1,
                layout_thd_stream2: truehd_layout(channel_arrangement2),
            }
        } else {
            return Err(Error::Invalid("unknown MLP stream type".into()));
        };
        let MajorInfo {
            group1_bits,
            group2_bits,
            group1_samplerate,
            group2_samplerate,
            ratebits,
            channel_arrangement,
            layout_mlp,
            channels_thd_stream1,
            channels_thd_stream2,
            layout_thd_stream1,
            layout_thd_stream2,
        } = info;

        let access_unit_size = 40usize << (ratebits & 7);
        let access_unit_size_pow2 = 64usize << (ratebits & 7);
        gb.skip(48);
        let _is_vbr = gb.read_bit()?;
        let _peak_bitrate = (gb.read(15)? as u64 * group1_samplerate as u64 + 8) >> 4;
        let num_substreams = gb.read(4)? as u8;
        gb.skip(2);
        let _extended_substream_info = gb.read(2)?;
        let substream_info = gb.read(8)? as u8;
        if header_size >= 18 {
            gb.skip((header_size - 18) * 8);
        }

        if group1_bits == 0 {
            return Err(Error::Invalid("unknown MLP bits per sample".into()));
        }
        if group2_bits > group1_bits {
            return Err(Error::Invalid("MLP group 2 deeper than group 1".into()));
        }
        if group2_samplerate != 0 && group2_samplerate != group1_samplerate {
            return Err(Error::Invalid("MLP groups with different rates".into()));
        }
        if group1_samplerate == 0 {
            return Err(Error::Invalid("unknown MLP sample rate".into()));
        }
        if group1_samplerate > 192_000 {
            return Err(Error::Invalid("MLP sample rate above maximum".into()));
        }
        if access_unit_size > MAX_BLOCKSIZE {
            return Err(Error::Invalid("MLP block size above maximum".into()));
        }
        if access_unit_size_pow2 > MAX_BLOCKSIZE_POW2 {
            return Err(Error::Invalid("MLP block size power above maximum".into()));
        }
        if num_substreams == 0 {
            return Err(Error::Invalid("MLP with no substreams".into()));
        }
        if !self.is_truehd && num_substreams > 2 {
            return Err(Error::Invalid("MLP with more than two substreams".into()));
        }
        if num_substreams as usize > MAX_SUBSTREAMS {
            return Err(Error::Unsupported(format!(
                "{num_substreams} MLP substreams"
            )));
        }

        self.major_sync_header_size = header_size;
        self.access_unit_size = access_unit_size;
        self.access_unit_size_pow2 = access_unit_size_pow2;
        self.num_substreams = num_substreams;
        self.max_decoded_substream = (num_substreams - 1).min(2);
        self.sample_rate = group1_samplerate;
        self.bits_per_sample = group1_bits as u32;
        self.params_valid = true;
        for s in &mut self.substream {
            s.restart_seen = false;
        }

        if !self.is_truehd {
            if stream_type != SYNC_MLP {
                return Err(Error::Invalid("MLP major sync type".into()));
            }
            if num_substreams > 1 {
                self.substream[0].mask = CH_LAYOUT_STEREO;
                self.substream[1].mask = layout_mlp;
            } else {
                self.substream[0].mask = layout_mlp;
            }
        } else {
            if stream_type != SYNC_TRUEHD {
                return Err(Error::Invalid("TrueHD major sync type".into()));
            }
            self.substream[1].mask = layout_thd_stream1;
            if channels_thd_stream1 == 2 && channels_thd_stream2 == 2 {
                self.substream[0].mask = CH_LAYOUT_STEREO;
            }
            if num_substreams > 1 {
                self.substream[0].mask = CH_LAYOUT_STEREO;
            }
            if num_substreams == 1 && channels_thd_stream1 == 1 && channels_thd_stream2 == 1 {
                self.substream[0].mask = CH_LAYOUT_MONO;
            }
            if num_substreams > 2 {
                self.substream[2].mask = if layout_thd_stream2 != 0 {
                    layout_thd_stream2
                } else {
                    layout_thd_stream1
                };
            }
            if num_substreams == 2 {
                self.substream[1].mask = layout_thd_stream2;
            }
        }

        self.needs_reordering = (18..=20).contains(&channel_arrangement);
        self.substream_info = substream_info;
        Ok(())
    }
}

fn mlp_quant(index: usize) -> u8 {
    const QUANTS: [u8; 16] = [16, 20, 24, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    QUANTS[index & 15]
}

fn overlaps_skipped(
    s: &SubStream,
    substr: usize,
    max_decoded: usize,
    previous_max: u8,
    final_coded: u64,
    channels: usize,
    substream_info: u8,
) -> bool {
    // The 6/8-channel presentations may interleave a partial substream with the final one; the
    // reference decoder only applies the overlap rule when the substream map does not describe a
    // complete presentation.
    let incomplete_presentation = (channels == 6 && (substream_info >> 2) & 0x3 != 0x3)
        || (channels == 8 && !matches!((substream_info >> 4) & 0x7, 0x3 | 0x6 | 0x7));
    if incomplete_presentation
        && substr > 0
        && substr < max_decoded
        && s.min_channel <= previous_max
    {
        return true;
    }
    substr != max_decoded && s.coded_channels & final_coded != 0
}

impl SubStream {
    fn read_restart_header(
        &mut self,
        gb: &mut BitReader,
        buf: &[u8],
        is_truehd: bool,
        needs_reordering: bool,
        substr: usize,
        max_decoded_substream: u8,
    ) -> Result<()> {
        let start_count = gb.position();
        if gb.read(13)? != (0x31ea >> 1) {
            return Err(Error::Invalid("restart sync word".into()));
        }
        let noise_type = gb.read_bit()? as u16;
        if !is_truehd && noise_type != 0 {
            return Err(Error::Invalid("MLP restart with noise type".into()));
        }
        gb.skip(16);
        let min_channel = gb.read(4)? as u8;
        let max_channel = gb.read(4)? as u8;
        let max_matrix_channel = gb.read(4)? as u8;
        let max_matrix_allowed = if is_truehd { 7 } else { 5 };
        if max_matrix_channel > max_matrix_allowed {
            return Err(Error::Invalid("MLP matrix channel above maximum".into()));
        }
        if max_matrix_channel > 5 && noise_type == 0 {
            return Err(Error::Unsupported(format!(
                "{} MLP channels without noise",
                max_channel + 1
            )));
        }
        if max_channel as usize >= MAX_CHANNELS || (max_channel + 1) < min_channel {
            return Err(Error::Invalid("MLP channel range".into()));
        }
        self.min_channel = min_channel;
        self.max_channel = max_channel;
        let span = max_channel as i32 - min_channel as i32 + 1;
        self.coded_channels = if span <= 0 {
            0
        } else {
            ((1u64 << span as u32) - 1) << min_channel
        };
        self.max_matrix_channel = max_matrix_channel;
        self.noise_type = noise_type;

        self.noise_shift = gb.read(4)? as u8;
        self.noisegen_seed = gb.read(23)?;
        gb.skip(19);
        self.data_check_present = gb.read_bit()? != 0;
        let lossless_check = gb.read(8)? as u8;
        if substr == max_decoded_substream as usize && self.lossless_check_data != -1i32 {
            let mut value = self.lossless_check_data as u32;
            value ^= value >> 16;
            value ^= value >> 8;
            if value as u8 != lossless_check {
                self.lossless_check_failures += 1;
            }
        }
        gb.skip(16);

        self.ch_assign = [0; MAX_CHANNELS];
        for ch in 0..=self.max_matrix_channel as usize {
            let mut ch_assign = gb.read(6)? as usize;
            if is_truehd {
                let channel = extract_thd_channel(self.mask, ch_assign as u32)
                    .ok_or_else(|| Error::Unsupported("TrueHD channel assignment".into()))?;
                ch_assign = mask_index(self.mask, channel)
                    .ok_or_else(|| Error::Unsupported("TrueHD channel layout".into()))?;
            }
            if ch_assign > self.max_matrix_channel as usize {
                return Err(Error::Unsupported(format!(
                    "matrix channel {ch} assigned to output {ch_assign}"
                )));
            }
            self.ch_assign[ch_assign] = ch as u8;
        }

        let bits = gb.position() - start_count;
        if let Some(checksum) = restart_checksum(buf, bits) {
            let stored = gb.read(8)? as u8;
            if checksum != stored {
                self.restart_checksum_failures += 1;
            }
        } else {
            return Err(Error::Invalid("restart checksum bounds".into()));
        }

        self.param_presence_flags = 0xff;
        self.num_primitive_matrices = 0;
        self.blocksize = 8;
        self.lossless_check_data = 0;
        self.output_shift = [0; MAX_CHANNELS];
        self.quant_step_size = [0; MAX_CHANNELS];
        for ch in self.min_channel as usize..=self.max_channel as usize {
            let cp = &mut self.channel_params[ch];
            cp.filter[FIR].order = 0;
            cp.filter[IIR].order = 0;
            cp.filter[FIR].shift = 0;
            cp.filter[IIR].shift = 0;
            cp.huff_offset = 0;
            cp.sign_huff_offset = -(1 << 23);
            cp.codebook = 0;
            cp.huff_lsbs = 24;
        }

        if substr == max_decoded_substream as usize
            && !is_truehd
            && needs_reordering
            && mask_count(self.mask) > 0
        {
            let mask = self.mask;
            if mask == CH_LAYOUT_QUAD_LFE || mask == CH_LAYOUT_5POINT0_BACK {
                let i = self.ch_assign[4];
                self.ch_assign[4] = self.ch_assign[3];
                self.ch_assign[3] = self.ch_assign[2];
                self.ch_assign[2] = i;
            } else if mask == CH_LAYOUT_5POINT1_BACK {
                self.ch_assign.swap(2, 4);
                self.ch_assign.swap(3, 5);
            }
        }
        Ok(())
    }

    fn read_filter_params(
        &mut self,
        gb: &mut BitReader,
        channel: usize,
        filter: usize,
    ) -> Result<()> {
        let max_order = if filter == FIR {
            MAX_FIR_ORDER
        } else {
            MAX_IIR_ORDER
        };
        if self.filter_changed[channel][filter] > 1 {
            self.filter_changed[channel][filter] += 1;
            return Err(Error::Invalid("filter changed twice".into()));
        }
        self.filter_changed[channel][filter] += 1;

        let order = gb.read(4)? as usize;
        if order > max_order {
            return Err(Error::Invalid("filter order above maximum".into()));
        }
        let fp = &mut self.channel_params[channel].filter[filter];
        fp.order = order as u8;
        if order > 0 {
            fp.shift = gb.read(4)? as u8;
            let coeff_bits = gb.read(5)?;
            let coeff_shift = gb.read(3)?;
            if !(1..=16).contains(&coeff_bits) {
                return Err(Error::Invalid("filter coefficient width".into()));
            }
            if coeff_bits + coeff_shift > 16 {
                return Err(Error::Invalid("filter coefficient shift".into()));
            }
            for i in 0..order {
                let value = sign_extend(gb.read(coeff_bits)?, coeff_bits);
                self.channel_params[channel].coeff[filter][i] =
                    value.wrapping_mul(1i32 << coeff_shift);
            }
            if gb.read_bit()? != 0 {
                if filter == FIR {
                    return Err(Error::Invalid("FIR filter with state data".into()));
                }
                let state_bits = gb.read(4)?;
                let state_shift = gb.read(4)?;
                for i in 0..order {
                    fp.state[i] = if state_bits != 0 {
                        sign_extend(gb.read(state_bits)?, state_bits)
                            .wrapping_mul(1i32 << state_shift)
                    } else {
                        0
                    };
                }
            }
        }
        Ok(())
    }

    fn read_matrix_params(&mut self, gb: &mut BitReader, is_truehd: bool) -> Result<()> {
        if self.matrix_changed > 1 {
            self.matrix_changed += 1;
            return Err(Error::Invalid("matrices changed twice".into()));
        }
        self.matrix_changed += 1;

        let max_matrices = if is_truehd { 8 } else { 6 };
        let count = gb.read(4)? as u8;
        if count as usize > max_matrices {
            self.num_primitive_matrices = 0;
            self.matrix_out_ch = [0; MAX_MATRICES];
            return Err(Error::Invalid("too many matrices".into()));
        }
        self.num_primitive_matrices = count;

        for mat in 0..count as usize {
            let out_ch = gb.read(4)? as u8;
            let frac_bits = gb.read(4)?;
            let lsb_bypass = gb.read_bit()? != 0;
            self.matrix_out_ch[mat] = out_ch;
            self.lsb_bypass[mat] = lsb_bypass;
            if out_ch as usize > self.max_matrix_channel as usize {
                self.num_primitive_matrices = 0;
                self.matrix_out_ch = [0; MAX_MATRICES];
                return Err(Error::Invalid("matrix output channel".into()));
            }
            if frac_bits > 14 {
                self.num_primitive_matrices = 0;
                self.matrix_out_ch = [0; MAX_MATRICES];
                return Err(Error::Invalid("matrix fractional bits".into()));
            }
            let mut max_chan = self.max_matrix_channel as usize;
            if self.noise_type == 0 {
                max_chan += 2;
            }
            for ch in 0..=max_chan {
                let coeff = if gb.read_bit()? != 0 {
                    sign_extend(gb.read(frac_bits + 2)?, frac_bits + 2)
                } else {
                    0
                };
                self.matrix_coeff[mat][ch] = coeff.wrapping_mul(1i32 << (14 - frac_bits));
            }
            self.matrix_noise_shift[mat] = if self.noise_type != 0 {
                gb.read(4)? as u8
            } else {
                0
            };
        }
        Ok(())
    }

    fn read_channel_params(&mut self, gb: &mut BitReader, ch: usize) -> Result<()> {
        if self.param_presence_flags & PARAM_FIR != 0 && gb.read_bit()? != 0 {
            self.read_filter_params(gb, ch, FIR)?;
        }
        if self.param_presence_flags & PARAM_IIR != 0 && gb.read_bit()? != 0 {
            self.read_filter_params(gb, ch, IIR)?;
        }

        let fir = self.channel_params[ch].filter[FIR];
        let iir = self.channel_params[ch].filter[IIR];
        if fir.order as usize + iir.order as usize > 8 {
            return Err(Error::Invalid("filter orders too high".into()));
        }
        if fir.order != 0 && iir.order != 0 && fir.shift != iir.shift {
            return Err(Error::Invalid("filter precision mismatch".into()));
        }
        if fir.order == 0 && iir.order != 0 {
            self.channel_params[ch].filter[FIR].shift = iir.shift;
        }

        if self.param_presence_flags & PARAM_HUFFOFFSET != 0 && gb.read_bit()? != 0 {
            self.channel_params[ch].huff_offset = gb.read_signed(15)? as i16;
        }
        let cp = &mut self.channel_params[ch];
        cp.codebook = gb.read(2)? as u8;
        cp.huff_lsbs = gb.read(5)? as u8;
        if cp.codebook > 0 && cp.huff_lsbs > 24 {
            cp.huff_lsbs = 0;
            return Err(Error::Invalid("Huffman LSB count too large".into()));
        }
        Ok(())
    }

    fn read_decoding_params(
        &mut self,
        gb: &mut BitReader,
        is_truehd: bool,
        access_unit_size: usize,
    ) -> Result<()> {
        let mut ret: Option<Error> = None;

        if self.param_presence_flags & PARAM_PRESENCE != 0 && gb.read_bit()? != 0 {
            self.param_presence_flags = gb.read(8)? as u8;
        }
        if self.param_presence_flags & PARAM_BLOCKSIZE != 0 && gb.read_bit()? != 0 {
            let blocksize = gb.read(9)? as u16;
            if blocksize < 8 || blocksize as usize > access_unit_size {
                self.blocksize = 0;
                return Err(Error::Invalid("invalid block size".into()));
            }
            self.blocksize = blocksize;
        }
        if self.param_presence_flags & PARAM_MATRIX != 0 && gb.read_bit()? != 0 {
            self.read_matrix_params(gb, is_truehd)?;
        }
        if self.param_presence_flags & PARAM_OUTSHIFT != 0 && gb.read_bit()? != 0 {
            for ch in 0..=self.max_matrix_channel as usize {
                let shift = gb.read_signed(4)? as i8;
                self.output_shift[ch] = shift.max(0);
            }
        }
        let mut recompute = 0u32;
        if self.param_presence_flags & PARAM_QUANTSTEP != 0 && gb.read_bit()? != 0 {
            for ch in 0..=self.max_channel as usize {
                self.quant_step_size[ch] = gb.read(4)? as u8;
                recompute |= 1 << ch;
            }
        }
        for ch in self.min_channel as usize..=self.max_channel as usize {
            if gb.read_bit()? != 0 {
                recompute |= 1 << ch;
                if let Err(error) = self.read_channel_params(gb, ch) {
                    ret = Some(error);
                    break;
                }
            }
        }

        for ch in 0..=self.max_channel as usize {
            if recompute & (1 << ch) == 0 {
                continue;
            }
            let cp = &mut self.channel_params[ch];
            let mut quant = self.quant_step_size[ch];
            if cp.codebook > 0 && cp.huff_lsbs < quant {
                if ret.is_none() {
                    ret = Some(Error::Invalid("quant step larger than Huffman LSBs".into()));
                }
                quant = 0;
                self.quant_step_size[ch] = 0;
            }
            cp.sign_huff_offset =
                sign_huff_offset(cp.huff_lsbs, quant, cp.codebook, cp.huff_offset);
        }

        match ret {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn sign_huff_offset(huff_lsbs: u8, quant_step_size: u8, codebook: u8, huff_offset: i16) -> i32 {
    let lsb_bits = huff_lsbs as i32 - quant_step_size as i32;
    let sign_shift = lsb_bits
        + if codebook != 0 {
            2 - codebook as i32
        } else {
            -1
        };
    let mut offset = huff_offset as i32;
    if codebook > 0 {
        offset = offset.wrapping_sub(7i32.wrapping_shl(lsb_bits as u32));
    }
    if sign_shift >= 0 {
        offset = offset.wrapping_sub(1i32.wrapping_shl(sign_shift as u32));
    }
    offset
}

fn read_huff_channels(
    s: &SubStream,
    gb: &mut BitReader,
    bypassed: &mut [[u8; MAX_CHANNELS]; MAX_BLOCKSIZE],
    sample: &mut [[i32; MAX_CHANNELS]; MAX_BLOCKSIZE],
    pos: usize,
) -> Result<()> {
    let row = s.blockpos as usize + pos;
    for mat in 0..s.num_primitive_matrices as usize {
        if s.lsb_bypass[mat] {
            bypassed[row][mat] = gb.read_bit()?;
        }
    }
    for channel in s.min_channel as usize..=s.max_channel as usize {
        let cp = &s.channel_params[channel];
        let quant_step = s.quant_step_size[channel];
        let lsb_bits = cp.huff_lsbs as i32 - quant_step as i32;
        let mut result = 0i32;
        if cp.codebook > 0 {
            result = huff::decode(cp.codebook, gb)
                .ok_or_else(|| Error::Invalid("invalid Huffman code".into()))?;
        }
        if lsb_bits > 0 {
            let lsb = gb.read(lsb_bits as u32)? as i32;
            result = result.wrapping_shl(lsb_bits as u32).wrapping_add(lsb);
        }
        result = result.wrapping_add(cp.sign_huff_offset);
        result = result.wrapping_mul(1i32 << quant_step);
        sample[row][channel] = result;
    }
    Ok(())
}

fn push_state(state: &mut [i32; MAX_FIR_ORDER], value: i32) {
    for i in (1..MAX_FIR_ORDER).rev() {
        state[i] = state[i - 1];
    }
    state[0] = value;
}

fn filter_channel(
    s: &mut SubStream,
    channel: usize,
    sample: &mut [[i32; MAX_CHANNELS]; MAX_BLOCKSIZE],
) {
    let [fir, iir] = &mut s.channel_params[channel].filter;
    let fir_order = fir.order as usize;
    let iir_order = iir.order as usize;
    let shift = fir.shift;
    let mask = if s.quant_step_size[channel] == 0 {
        -1i32
    } else {
        -(1i32 << s.quant_step_size[channel])
    };
    let coeff = s.channel_params[channel].coeff;

    for i in 0..s.blocksize as usize {
        let row = s.blockpos as usize + i;
        let residual = sample[row][channel];
        let mut accum = 0i64;
        for order in 0..fir_order {
            accum += fir.state[order] as i64 * coeff[FIR][order] as i64;
        }
        for order in 0..iir_order {
            accum += iir.state[order] as i64 * coeff[IIR][order] as i64;
        }
        let accum = accum >> shift;
        let result = ((accum as i32).wrapping_add(residual)) & mask;
        push_state(&mut fir.state, result);
        let iir_value = (result as i64).wrapping_sub(accum) as i32;
        push_state(&mut iir.state, iir_value);
        sample[row][channel] = result;
    }
}

fn read_block_data(
    s: &mut SubStream,
    gb: &mut BitReader,
    bypassed: &mut [[u8; MAX_CHANNELS]; MAX_BLOCKSIZE],
    sample: &mut [[i32; MAX_CHANNELS]; MAX_BLOCKSIZE],
    access_unit_size: usize,
) -> Result<()> {
    let mut expected_stream_pos = 0usize;
    if s.data_check_present {
        expected_stream_pos = gb.position();
        expected_stream_pos += gb.read(16)? as usize;
    }
    if s.blockpos as usize + s.blocksize as usize > access_unit_size {
        return Err(Error::Invalid("too many samples in frame".into()));
    }
    for row in &mut bypassed[s.blockpos as usize..s.blockpos as usize + s.blocksize as usize] {
        *row = [0; MAX_CHANNELS];
    }
    for pos in 0..s.blocksize as usize {
        read_huff_channels(s, gb, bypassed, sample, pos)?;
    }
    for ch in s.min_channel as usize..=s.max_channel as usize {
        filter_channel(s, ch, sample);
    }
    s.blockpos += s.blocksize;
    if s.data_check_present {
        let _ = expected_stream_pos;
        gb.skip(8);
    }
    Ok(())
}

fn generate_2_noise_channels(s: &mut SubStream, sample: &mut [[i32; MAX_CHANNELS]; MAX_BLOCKSIZE]) {
    let mut seed = s.noisegen_seed;
    let maxchan = s.max_matrix_channel as usize;
    let shift = s.noise_shift;
    for i in 0..s.blockpos as usize {
        let seed_shr7 = (seed >> 7) as u16;
        sample[i][maxchan + 1] = ((seed >> 15) as u8 as i8 as i32) << shift;
        sample[i][maxchan + 2] = ((seed_shr7 as u8) as i8 as i32) << shift;
        seed = (seed << 16) ^ seed_shr7 as u32 ^ ((seed_shr7 as u32) << 5);
    }
    s.noisegen_seed = seed;
}

fn fill_noise_buffer(s: &mut SubStream, noise: &mut [i8; MAX_BLOCKSIZE_POW2], pow2: usize) {
    let mut seed = s.noisegen_seed;
    for slot in noise.iter_mut().take(pow2) {
        let seed_shr15 = (seed >> 15) as u8;
        *slot = NOISE_TABLE[seed_shr15 as usize];
        seed = (seed << 8) ^ seed_shr15 as u32 ^ ((seed_shr15 as u32) << 5);
    }
    s.noisegen_seed = seed;
}

fn rematrix(
    s: &SubStream,
    sample: &mut [[i32; MAX_CHANNELS]; MAX_BLOCKSIZE],
    bypassed: &[[u8; MAX_CHANNELS]; MAX_BLOCKSIZE],
    noise: &[i8; MAX_BLOCKSIZE_POW2],
    mat: usize,
    maxchan: usize,
    pow2: usize,
) {
    let dest_ch = s.matrix_out_ch[mat] as usize;
    let coeff = &s.matrix_coeff[mat];
    let mask = if s.quant_step_size[dest_ch] == 0 {
        -1i32
    } else {
        -(1i32 << s.quant_step_size[dest_ch])
    };
    let mut index = (s.num_primitive_matrices as i32) - (mat as i32);
    let index2 = 2 * index + 1;
    for i in 0..s.blockpos as usize {
        let mut accum = 0i64;
        for src in 0..=maxchan {
            accum += sample[i][src] as i64 * coeff[src] as i64;
        }
        if s.matrix_noise_shift[mat] != 0 {
            index &= pow2 as i32 - 1;
            accum += noise[index as usize] as i64 * (1i64 << (s.matrix_noise_shift[mat] + 7));
            index += index2;
        }
        sample[i][dest_ch] = (((accum >> 14) as i32) & mask).wrapping_add(bypassed[i][mat] as i32);
    }
}

fn output_data(
    s: &mut SubStream,
    sample: &mut [[i32; MAX_CHANNELS]; MAX_BLOCKSIZE],
    bypassed: &[[u8; MAX_CHANNELS]; MAX_BLOCKSIZE],
    noise: &mut [i8; MAX_BLOCKSIZE_POW2],
    pow2: usize,
    bits_per_sample: u32,
    sample_rate: u32,
    _is_truehd: bool,
) -> Result<DecodedFrame> {
    if mask_count(s.mask) != s.max_matrix_channel as usize + 1 {
        return Err(Error::Invalid("MLP channel count mismatch".into()));
    }
    if s.blockpos == 0 {
        return Err(Error::Invalid("MLP frame without samples".into()));
    }
    let mut maxchan = s.max_matrix_channel as usize;
    if s.noise_type == 0 {
        if maxchan + 2 >= MAX_CHANNELS {
            return Err(Error::Invalid("MLP noise channels out of range".into()));
        }
        generate_2_noise_channels(s, sample);
        maxchan += 2;
    } else {
        fill_noise_buffer(s, noise, pow2);
    }

    for mat in 0..s.num_primitive_matrices as usize {
        rematrix(s, sample, bypassed, noise, mat, maxchan, pow2);
    }

    let channels = mask_count(s.mask);
    let count = s.blockpos as usize;
    let mut samples = Vec::with_capacity(count * channels);
    let mut lossless = s.lossless_check_data;
    for i in 0..count {
        for out_ch in 0..=s.max_matrix_channel as usize {
            let mat_ch = s.ch_assign[out_ch] as usize;
            let sample_value =
                sample[i][mat_ch].wrapping_mul(1i32.wrapping_shl(s.output_shift[mat_ch] as u32));
            lossless ^= ((sample_value & 0x00ff_ffff) as u32).wrapping_shl(mat_ch as u32) as i32;
            if bits_per_sample > 16 {
                samples.push(sample_value);
            } else {
                samples.push((sample_value >> 8) as i16 as i32);
            }
        }
    }
    s.lossless_check_data = lossless;

    Ok(DecodedFrame {
        sample_rate,
        channels: channels as u16,
        bits_per_sample,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_offsets_match_reference_formulas() {
        // 24-bit raw PCM: no codebook and no LSBs leaves the -2^23 default.
        assert_eq!(sign_huff_offset(24, 0, 0, 0), -(1 << 23));
        // Codebook 1 and one LSB: offset -7<<1 -1<<(1+1).
        assert_eq!(sign_huff_offset(2, 1, 1, 0), -(7 << 1) - (1 << 2));
    }

    #[test]
    fn state_push_keeps_most_recent_first() {
        let mut state = [1, 2, 3, 4, 5, 6, 7, 8];
        push_state(&mut state, 9);
        assert_eq!(state, [9, 1, 2, 3, 4, 5, 6, 7]);
    }
}
