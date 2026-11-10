//! Windows Media Audio 9 Lossless decoder (`wmalossless`).
//!
//! The container gives the sample rate, the channel count and the block alignment; the
//! 18-byte extradata holds the bit depth (16 or 24), the channel mask and the decode flags.
//! Packets carry blocks of `block_align` bytes whose frames cross block boundaries through
//! a bit reservoir, as in WMA Pro.
//!
//! A frame holds `samples_per_frame` samples per channel in tiles. A seekable tile resets
//! the predictors and states the filter set: per channel a cascade of up to eight
//! sign-sign LMS filters, an optional multichannel LMS stage, mid/side decorrelation of a
//! stereo pair and a short fixed "AC" filter, all in integer arithmetic. Residues are coded
//! with an adaptive Golomb-like code. Raw PCM tiles bypass the predictors.
//!
//! The output equals FFmpeg's `wmalossless` decoder bit for bit: every operation wraps as
//! the reference's integer types do, the trailing frames still in the reservoir at the end
//! of the stream come out of [`Decoder::finish`], and corrupt input yields
//! [`Error::Invalid`] with the decoder continuing at the next block. Arithmetic coded tiles,
//! which the reference does not decode either, end their frame like a broken tile; the LPC
//! tool of version 3 streams is parsed and ignored, as the reference does. A frame cut
//! short at the end of the stream is read on into the bytes after it, as the reference's
//! checked bit reader does, so even that frame matches.

use crate::pro::{Reservoir, frame_len_bits};
use crate::{Bits, log2};
use rpv_core::{
    AudioCoding, AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo,
};
use std::collections::VecDeque;

const MAX_CHANNELS: usize = 8;
const MAX_SUBFRAMES: usize = 32;
const MAX_FRAMESIZE: usize = 32768;
const MAX_ORDER: usize = 256;
const BLOCK_MAX_SIZE: usize = 1 << 14;
/// The reference pads its coefficient buffers by 16 bytes of 16-bit values for SIMD.
const COEF_PAD: usize = 8;
const MAX_CDLMS: usize = 9;
/// Decoder calls per packet; each consumes input or reservoir bits, so valid streams need
/// a few per block.
const MAX_CALLS_PER_PACKET: usize = 1 << 16;
/// Output per packet (all channels), far above a valid packet's: bounds memory on corrupt
/// input that codes many tiny frames.
const MAX_SAMPLES_PER_PACKET: usize = 1 << 23;

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("WMA Lossless {what}"))
}

/// Whether `codec` is WMA Lossless.
pub fn is_wma_lossless(codec: &Codec) -> bool {
    matches!(codec, Codec::Other(name) if name == "wmalossless")
}

fn sign(value: i32) -> i32 {
    (value > 0) as i32 - (value < 0) as i32
}

/// `av_ceil_log2` on the reference's unsigned arithmetic.
fn ceil_log2(value: u32) -> u32 {
    log2(value.wrapping_sub(1).wrapping_shl(1))
}

/// Bits needed to code values up to `value` (the reference's `cbits` rounding).
fn coded_bits(value: u32) -> u32 {
    let bits = log2(value);
    if 1u32 << bits < value { bits + 1 } else { bits }
}

fn sbits(gb: &mut Bits, bits: u32) -> Result<i32> {
    let value = gb.read(bits)?;
    Ok(if bits == 0 {
        0
    } else {
        ((value << (32 - bits)) as i32) >> (32 - bits)
    })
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
    v3_rtm: bool,
    samples_per_frame: usize,
    max_num_subframes: usize,
    min_samples_per_subframe: usize,
    max_frame_size: usize,
}

impl Params {
    fn new(stream: &StreamInfo, coding: AudioCoding) -> Result<Self> {
        let edata = &stream.extradata;
        if coding.block_align == 0 {
            return Err(Error::Unsupported(
                "WMA Lossless stream without block alignment".into(),
            ));
        }
        if coding.block_align > 1 << 21 {
            return Err(invalid("block alignment"));
        }
        if edata.len() < 18 {
            return Err(Error::Unsupported(
                "WMA Lossless extradata shorter than 18 bytes".into(),
            ));
        }
        if stream.sample_rate == 0 {
            return Err(invalid("sample rate"));
        }
        let decode_flags = u32::from(u16::from_le_bytes([edata[14], edata[15]]));
        let channel_mask = u32::from_le_bytes([edata[2], edata[3], edata[4], edata[5]]);
        let bits_per_sample = u32::from(u16::from_le_bytes([edata[0], edata[1]]));
        if bits_per_sample != 16 && bits_per_sample != 24 {
            return Err(invalid("bit depth"));
        }
        let channels = if channel_mask != 0 {
            channel_mask.count_ones() as usize
        } else {
            usize::from(stream.channels)
        };
        if channels > MAX_CHANNELS {
            return Err(Error::Unsupported(
                "WMA Lossless with more than 8 channels".into(),
            ));
        }
        if channels == 0 {
            return Err(invalid("channel count"));
        }
        let samples_per_frame = 1usize << frame_len_bits(stream.sample_rate, decode_flags);
        let max_num_subframes = 1usize << ((decode_flags & 0x38) >> 3);
        if max_num_subframes > MAX_SUBFRAMES {
            return Err(invalid("subframe count"));
        }
        Ok(Self {
            channels,
            sample_rate: stream.sample_rate,
            block_align: coding.block_align as usize,
            bits_per_sample,
            channel_mask,
            log2_frame_size: log2(coding.block_align) + 4,
            len_prefix: decode_flags & 0x40 != 0,
            dynamic_range_compression: decode_flags & 0x80 != 0,
            v3_rtm: decode_flags & 0x100 != 0,
            samples_per_frame,
            max_num_subframes,
            min_samples_per_subframe: samples_per_frame / max_num_subframes,
            max_frame_size: MAX_FRAMESIZE * channels,
        })
    }
}

/// One sign-sign LMS filter of a channel's cascade.
#[derive(Clone)]
struct Cdlms {
    order: usize,
    scaling: u32,
    coefs: [i16; MAX_ORDER + COEF_PAD],
    /// History, twice the order so the window can slide without wrapping. 16-bit streams
    /// keep 16-bit values here, as the reference's 16-bit view of the same buffer.
    prev: [i32; 2 * MAX_ORDER + COEF_PAD],
    updates: [i16; 2 * MAX_ORDER + COEF_PAD],
    recent: usize,
}

impl Default for Cdlms {
    fn default() -> Self {
        Self {
            order: 0,
            scaling: 0,
            coefs: [0; MAX_ORDER + COEF_PAD],
            prev: [0; 2 * MAX_ORDER + COEF_PAD],
            updates: [0; 2 * MAX_ORDER + COEF_PAD],
            recent: 0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Channel {
    num_subframes: usize,
    subframe_len: [usize; MAX_SUBFRAMES],
    cur_subframe: usize,
    decoded_samples: usize,
    transient_counter: usize,
}

/// The frame being decoded: planar samples in the reference's sample format (16-bit values
/// for 16-bit streams, 24-bit values shifted to the top of 32 bits otherwise).
struct Frame {
    planes: Vec<Vec<i32>>,
    nb_samples: i64,
    written: [usize; MAX_CHANNELS],
}

/// Decoder state that changes while decoding.
struct State {
    reservoir: Reservoir,
    packet_sequence_number: u32,
    packet_loss: bool,
    packet_done: bool,
    /// Bits of the next byte the last call used; the reference's `packet_offset`.
    packet_offset: usize,
    /// Bytes after the current block in the packet being decoded.
    next_packet_start: usize,
    frame: Option<Frame>,
    channels: Vec<Channel>,
    parsed_all_subframes: bool,
    channels_for_cur_subframe: usize,
    channel_indexes: [usize; MAX_CHANNELS],

    seekable_tile: bool,
    do_ac_filter: bool,
    do_inter_ch_decorr: bool,
    do_mclms: bool,

    acfilter_order: usize,
    acfilter_scaling: u32,
    acfilter_coeffs: [i16; 16],
    acfilter_prevvalues: [[i32; 16]; MAX_CHANNELS],

    mclms_order: usize,
    mclms_scaling: u32,
    mclms_coeffs: Vec<i16>,
    mclms_coeffs_cur: [i16; MAX_CHANNELS * MAX_CHANNELS],
    mclms_prevvalues: Vec<i32>,
    mclms_updates: Vec<i32>,
    mclms_recent: usize,

    movave_scaling: u32,
    quant_stepsize: u32,
    cdlms: Vec<Vec<Cdlms>>,
    cdlms_ttl: [usize; MAX_CHANNELS],
    is_channel_coded: [bool; MAX_CHANNELS],
    update_speed: [i32; MAX_CHANNELS],
    ave_sum: [u32; MAX_CHANNELS],
    residues: Vec<Vec<i32>>,
}

impl State {
    fn new(p: &Params) -> Self {
        Self {
            reservoir: Reservoir {
                data: vec![0; p.max_frame_size + 64],
                put_bits: 0,
                num_saved_bits: 0,
                frame_offset: 0,
                pos: 0,
            },
            packet_sequence_number: 0,
            packet_loss: true,
            packet_done: false,
            packet_offset: 0,
            next_packet_start: 0,
            frame: None,
            channels: vec![Channel::default(); p.channels],
            parsed_all_subframes: false,
            channels_for_cur_subframe: 0,
            channel_indexes: [0; MAX_CHANNELS],
            seekable_tile: false,
            do_ac_filter: false,
            do_inter_ch_decorr: false,
            do_mclms: false,
            acfilter_order: 0,
            acfilter_scaling: 0,
            acfilter_coeffs: [0; 16],
            acfilter_prevvalues: [[0; 16]; MAX_CHANNELS],
            mclms_order: 0,
            mclms_scaling: 0,
            mclms_coeffs: vec![0; MAX_CHANNELS * MAX_CHANNELS * 32],
            mclms_coeffs_cur: [0; MAX_CHANNELS * MAX_CHANNELS],
            mclms_prevvalues: vec![0; MAX_CHANNELS * 2 * 32],
            mclms_updates: vec![0; MAX_CHANNELS * 2 * 32],
            mclms_recent: 0,
            movave_scaling: 0,
            quant_stepsize: 0,
            cdlms: vec![vec![Cdlms::default(); MAX_CDLMS]; MAX_CHANNELS],
            cdlms_ttl: [0; MAX_CHANNELS],
            is_channel_coded: [false; MAX_CHANNELS],
            update_speed: [0; MAX_CHANNELS],
            ave_sum: [0; MAX_CHANNELS],
            residues: vec![vec![0; BLOCK_MAX_SIZE]; MAX_CHANNELS],
        }
    }

    fn save_bits(&mut self, p: &Params, pgb: &mut Bits, len: usize, append: bool) -> Result<()> {
        let r = &mut self.reservoir;
        if !append {
            r.frame_offset = pgb.pos & 7;
            r.num_saved_bits = r.frame_offset;
            r.put_bits = 0;
        }
        let buflen = (r.num_saved_bits + len + 8) >> 3;
        if len == 0 || buflen > p.max_frame_size {
            self.packet_loss = true;
            r.num_saved_bits = 0;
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

    fn decode_tilehdr(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        let mut num_samples = [0usize; MAX_CHANNELS];
        let mut contains_subframe = [false; MAX_CHANNELS];
        let mut channels_for_cur_subframe = p.channels;
        let mut min_channel_len = 0;
        for channel in &mut self.channels {
            channel.num_subframes = 0;
        }
        let tile_aligned = gb.bit()? == 1;
        let fixed_channel_layout = p.max_num_subframes == 1 || tile_aligned;
        loop {
            let mut in_use = false;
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
                in_use |= contains_subframe[c];
            }
            if !in_use {
                return Err(invalid("empty subframe"));
            }
            let subframe_len =
                if min_channel_len == p.samples_per_frame - p.min_samples_per_subframe {
                    p.min_samples_per_subframe
                } else {
                    let ratio = gb.read(log2(p.max_num_subframes as u32 - 1) + 1)? as usize;
                    p.min_samples_per_subframe * (ratio + 1)
                };
            if subframe_len == 0
                || subframe_len < p.min_samples_per_subframe
                || subframe_len > p.samples_per_frame
            {
                return Err(invalid("subframe length"));
            }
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

    fn decode_ac_filter(&mut self, gb: &mut Bits) -> Result<()> {
        self.acfilter_order = gb.read(4)? as usize + 1;
        self.acfilter_scaling = gb.read(4)?;
        for coeff in self.acfilter_coeffs.iter_mut().take(self.acfilter_order) {
            *coeff = (gb.read(self.acfilter_scaling)? + 1) as i16;
        }
        Ok(())
    }

    fn decode_mclms(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        self.mclms_order = (gb.read(4)? as usize + 1) * 2;
        self.mclms_scaling = gb.read(4)?;
        if gb.bit()? == 1 {
            let cbits = coded_bits(self.mclms_scaling + 1);
            let send_coef_bits = gb.read(cbits)? + 2;
            let n = p.channels;
            for i in 0..self.mclms_order * n * n {
                self.mclms_coeffs[i] = gb.read(send_coef_bits)? as i16;
            }
            for i in 0..n {
                for c in 0..i {
                    self.mclms_coeffs_cur[i * n + c] = gb.read(send_coef_bits)? as i16;
                }
            }
        }
        Ok(())
    }

    fn decode_cdlms(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        let send_coef = gb.bit()? == 1;
        for c in 0..p.channels {
            self.cdlms_ttl[c] = gb.read(3)? as usize + 1;
            for i in 0..self.cdlms_ttl[c] {
                let order = (gb.read(7)? as usize + 1) * 8;
                self.cdlms[c][i].order = order;
                if order > MAX_ORDER {
                    self.cdlms[0][0].order = 0;
                    return Err(invalid("filter order"));
                }
            }
            for i in 0..self.cdlms_ttl[c] {
                self.cdlms[c][i].scaling = gb.read(4)?;
            }
            if send_coef {
                for i in 0..self.cdlms_ttl[c] {
                    let filter = &mut self.cdlms[c][i];
                    let coefsend = gb.read(coded_bits(filter.order as u32))? as usize + 1;
                    let bitsend = gb.read(coded_bits(filter.scaling + 1))? + 2;
                    let shift_l = 32 - bitsend;
                    let shift_r = 32 - filter.scaling - 2;
                    for coef in filter.coefs.iter_mut().take(coefsend) {
                        // Unsigned shifts and a 16-bit store, as the reference.
                        *coef = ((gb.read(bitsend)? << shift_l) >> shift_r) as i16;
                    }
                }
            }
            for i in 0..self.cdlms_ttl[c] {
                let filter = &mut self.cdlms[c][i];
                filter.coefs[filter.order..filter.order + COEF_PAD].fill(0);
            }
        }
        Ok(())
    }

    fn decode_channel_residues(
        &mut self,
        p: &Params,
        gb: &mut Bits,
        ch: usize,
        tile_size: usize,
    ) -> Result<()> {
        let mut transient = gb.bit()? == 1;
        if transient {
            let position = gb.read(log2(tile_size as u32))?;
            if position != 0 {
                transient = false;
            }
            let channel = &mut self.channels[ch];
            channel.transient_counter = channel.transient_counter.max(p.samples_per_frame / 2);
        }
        // The transient flags are parsed for their bits; the reference does not use them.
        let _ = transient;
        let mut i = 0;
        if self.seekable_tile {
            let ave_mean = gb.read(p.bits_per_sample)?;
            self.ave_sum[ch] = ave_mean.wrapping_shl(self.movave_scaling + 1);
            let bits = p.bits_per_sample + u32::from(self.do_inter_ch_decorr);
            self.residues[ch][0] = sbits(gb, bits)?;
            i = 1;
        }
        let scaling = self.movave_scaling;
        while i < tile_size {
            let mut quo = 0u32;
            while gb.bit()? == 1 {
                quo = quo.wrapping_add(1);
                if gb.left() == 0 {
                    // The reference stops here and keeps the rest of the tile as it was.
                    return Ok(());
                }
            }
            if quo >= 32 {
                let bits = gb.read(5)? + 1;
                quo = quo.wrapping_add(gb.read(bits)?);
            }
            let ave_mean = self.ave_sum[ch].wrapping_add(1 << scaling) >> (scaling + 1);
            let residue = if ave_mean <= 1 {
                quo
            } else {
                let rem_bits = ceil_log2(ave_mean);
                let rem = gb.read(rem_bits)?;
                quo.wrapping_shl(rem_bits).wrapping_add(rem)
            };
            self.ave_sum[ch] = residue
                .wrapping_add(self.ave_sum[ch])
                .wrapping_sub(self.ave_sum[ch] >> scaling);
            self.residues[ch][i] = ((residue >> 1) ^ (residue & 1).wrapping_neg()) as i32;
            i += 1;
        }
        Ok(())
    }

    fn decode_lpc(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        let order = gb.read(5)? + 1;
        let scaling = gb.read(4)?;
        let intbits = gb.read(3)? + 1;
        // The coefficients are parsed only: the reference does not apply the filter.
        gb.skip(p.channels * order as usize * (scaling + intbits) as usize)
    }

    fn clear_codec_buffers(&mut self, p: &Params) {
        self.acfilter_coeffs = [0; 16];
        self.acfilter_prevvalues = [[0; 16]; MAX_CHANNELS];
        self.mclms_coeffs.fill(0);
        self.mclms_coeffs_cur = [0; MAX_CHANNELS * MAX_CHANNELS];
        self.mclms_prevvalues.fill(0);
        self.mclms_updates.fill(0);
        for ch in 0..p.channels {
            for filter in &mut self.cdlms[ch][..self.cdlms_ttl[ch]] {
                filter.coefs.fill(0);
                filter.prev.fill(0);
                filter.updates.fill(0);
            }
            self.ave_sum[ch] = 0;
        }
    }

    fn reset_codec(&mut self, p: &Params) {
        self.mclms_recent = self.mclms_order * p.channels;
        for ch in 0..p.channels {
            for filter in &mut self.cdlms[ch][..self.cdlms_ttl[ch]] {
                filter.recent = filter.order;
            }
            self.channels[ch].transient_counter = p.samples_per_frame;
        }
    }

    fn mclms_predict(&mut self, p: &Params, icoef: usize, pred: &mut [i32; MAX_CHANNELS]) {
        let n = p.channels;
        let order = self.mclms_order;
        for ich in 0..n {
            pred[ich] = 0;
            if !self.is_channel_coded[ich] {
                continue;
            }
            let mut sum = 0i32;
            for i in 0..order * n {
                sum = sum.wrapping_add(
                    self.mclms_prevvalues[i + self.mclms_recent]
                        .wrapping_mul(i32::from(self.mclms_coeffs[i + order * n * ich])),
                );
            }
            for i in 0..ich {
                sum = sum.wrapping_add(
                    self.residues[i][icoef]
                        .wrapping_mul(i32::from(self.mclms_coeffs_cur[i + n * ich])),
                );
            }
            sum = sum.wrapping_add(((1u32 << self.mclms_scaling) >> 1) as i32);
            sum >>= self.mclms_scaling;
            pred[ich] = sum;
            self.residues[ich][icoef] = self.residues[ich][icoef].wrapping_add(sum);
        }
    }

    fn mclms_update(&mut self, p: &Params, icoef: usize, pred: &[i32; MAX_CHANNELS]) -> Result<()> {
        let n = p.channels;
        let order = self.mclms_order;
        let range = 1i32 << (p.bits_per_sample - 1);
        for ich in 0..n {
            let error = self.residues[ich][icoef].wrapping_sub(pred[ich]);
            if error == 0 {
                continue;
            }
            let row = ich * order * n;
            for i in 0..order * n {
                let update = self.mclms_updates[self.mclms_recent + i];
                let coef = &mut self.mclms_coeffs[i + row];
                let value = if error > 0 {
                    i32::from(*coef).wrapping_add(update)
                } else {
                    i32::from(*coef).wrapping_sub(update)
                };
                *coef = value as i16;
            }
            for j in 0..ich {
                let step = sign(self.residues[j][icoef]);
                let coef = &mut self.mclms_coeffs_cur[ich * n + j];
                let value = if error > 0 {
                    i32::from(*coef) + step
                } else {
                    i32::from(*coef) - step
                };
                *coef = value as i16;
            }
        }
        for ich in (0..n).rev() {
            if self.mclms_recent == 0 {
                return Err(invalid("multichannel filter history"));
            }
            self.mclms_recent -= 1;
            let residue = self.residues[ich][icoef];
            self.mclms_prevvalues[self.mclms_recent] = residue.clamp(-range, range - 1);
            self.mclms_updates[self.mclms_recent] = sign(residue);
        }
        if self.mclms_recent == 0 {
            let len = order * n;
            self.mclms_prevvalues.copy_within(..len, len);
            self.mclms_updates.copy_within(..len, len);
            self.mclms_recent = len;
        }
        Ok(())
    }

    fn revert_mclms(&mut self, p: &Params, tile_size: usize) -> Result<()> {
        if self.mclms_recent + self.mclms_order * p.channels > self.mclms_prevvalues.len() {
            return Err(invalid("multichannel filter history"));
        }
        let mut pred = [0i32; MAX_CHANNELS];
        for icoef in 0..tile_size {
            self.mclms_predict(p, icoef, &mut pred);
            self.mclms_update(p, icoef, &pred)?;
        }
        Ok(())
    }

    fn use_update_speed(&mut self, p: &Params, ich: usize, speed: i32) {
        if self.update_speed[ich] != speed {
            for filter in self.cdlms[ich][..self.cdlms_ttl[ich]].iter_mut().rev() {
                let start = if p.v3_rtm { filter.recent } else { 0 };
                for update in &mut filter.updates[start..start + filter.order] {
                    *update = if speed == 16 {
                        update.wrapping_mul(2)
                    } else {
                        *update / 2
                    };
                }
            }
        }
        self.update_speed[ich] = speed;
    }

    fn lms_update(&mut self, p: &Params, ich: usize, ilms: usize, input: i32) {
        let range = 1i32 << (p.bits_per_sample - 1);
        let speed = self.update_speed[ich];
        let filter = &mut self.cdlms[ich][ilms];
        let order = filter.order;
        let mut recent = filter.recent;
        if recent > 0 {
            recent -= 1;
        } else {
            filter.prev.copy_within(..order, order);
            filter.updates.copy_within(..order, order);
            recent = order - 1;
        }
        filter.prev[recent] = input.clamp(-range, range - 1);
        filter.updates[recent] = (sign(input) * speed) as i16;
        filter.updates[recent + (order >> 4)] >>= 2;
        filter.updates[recent + (order >> 3)] >>= 1;
        filter.recent = recent;
        filter.updates[recent + order..].fill(0);
    }

    fn revert_cdlms(&mut self, p: &Params, ch: usize, tile_size: usize) -> Result<()> {
        // The 16-bit kernel works in blocks of 16 coefficients, the 32-bit one in blocks of 8;
        // the padding is zero, so the extra terms add nothing but are kept for fidelity.
        let align = if p.bits_per_sample > 16 { 8 } else { 16 };
        for ilms in (0..self.cdlms_ttl[ch]).rev() {
            let order = self.cdlms[ch][ilms].order;
            // Order 0 is a filter a broken header never set; the reference would index
            // before its history.
            if order == 0 || order > MAX_ORDER || self.cdlms[ch][ilms].recent > MAX_ORDER {
                return Err(invalid("filter state"));
            }
            let len = order.next_multiple_of(align);
            for icoef in 0..tile_size {
                let residue = self.residues[ch][icoef];
                let filter = &mut self.cdlms[ch][ilms];
                let recent = filter.recent;
                let mul = sign(residue);
                let mut sum = 0i32;
                for k in 0..len {
                    let coef = filter.coefs[k];
                    sum = sum.wrapping_add(i32::from(coef).wrapping_mul(filter.prev[recent + k]));
                    filter.coefs[k] =
                        (i32::from(coef) + mul * i32::from(filter.updates[recent + k])) as i16;
                }
                let pred = ((1u32 << filter.scaling) >> 1).wrapping_add(sum as u32);
                let input = residue.wrapping_add((pred as i32) >> filter.scaling);
                self.lms_update(p, ch, ilms, input);
                self.residues[ch][icoef] = input;
            }
        }
        Ok(())
    }

    fn revert_inter_ch_decorr(&mut self, p: &Params, tile_size: usize) {
        if p.channels != 2 || !(self.is_channel_coded[0] || self.is_channel_coded[1]) {
            return;
        }
        let [left, right] = &mut self.residues[..2] else {
            unreachable!()
        };
        for (l, r) in left[..tile_size].iter_mut().zip(&mut right[..tile_size]) {
            *l = l.wrapping_sub(*r >> 1);
            *r = r.wrapping_add(*l);
        }
    }

    fn revert_acfilter(&mut self, p: &Params, tile_size: usize) {
        let order = self.acfilter_order;
        let scaling = self.acfilter_scaling;
        let coeffs = self.acfilter_coeffs;
        for ich in 0..p.channels {
            let prev = &mut self.acfilter_prevvalues[ich];
            let residues = &mut self.residues[ich];
            for i in 0..order {
                let mut pred = 0i32;
                for j in 0..order {
                    let value = if i <= j {
                        prev[j - i]
                    } else {
                        residues[i - j - 1]
                    };
                    pred = pred.wrapping_add(i32::from(coeffs[j]).wrapping_mul(value));
                }
                residues[i] = residues[i].wrapping_add(pred >> scaling);
            }
            for i in order..tile_size {
                let mut pred = 0i32;
                for j in 0..order {
                    pred =
                        pred.wrapping_add(i32::from(coeffs[j]).wrapping_mul(residues[i - j - 1]));
                }
                residues[i] = residues[i].wrapping_add(pred >> scaling);
            }
            for j in (0..order).rev() {
                prev[j] = if tile_size <= j {
                    prev[j - tile_size]
                } else {
                    residues[tile_size - j - 1]
                };
            }
        }
    }

    fn decode_subframe(&mut self, p: &Params, gb: &mut Bits) -> Result<()> {
        let mut offset = p.samples_per_frame;
        let mut subframe_len = p.samples_per_frame;
        let mut total_samples = p.samples_per_frame * p.channels;
        for channel in &self.channels {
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
        if subframe_len == 0 || subframe_len > BLOCK_MAX_SIZE {
            return Err(invalid("subframe length"));
        }

        self.seekable_tile = gb.bit()? == 1;
        if self.seekable_tile {
            self.clear_codec_buffers(p);
            if gb.bit()? == 1 {
                return Err(Error::Unsupported("WMA Lossless arithmetic coding".into()));
            }
            self.do_ac_filter = gb.bit()? == 1;
            self.do_inter_ch_decorr = gb.bit()? == 1;
            self.do_mclms = gb.bit()? == 1;
            if self.do_ac_filter {
                self.decode_ac_filter(gb)?;
            }
            if self.do_mclms {
                self.decode_mclms(p, gb)?;
            }
            self.decode_cdlms(p, gb)?;
            self.movave_scaling = gb.read(3)?;
            self.quant_stepsize = gb.read(8)? + 1;
            self.reset_codec(p);
        }

        let rawpcm_tile = gb.bit()? == 1;
        if !rawpcm_tile && self.cdlms[0][0].order == 0 {
            // Waiting for a seekable tile: the reference drops the frame.
            self.frame = None;
            return Err(invalid("waiting for a seekable tile"));
        }
        self.is_channel_coded = [true; MAX_CHANNELS];
        if !rawpcm_tile {
            for coded in self.is_channel_coded.iter_mut().take(p.channels) {
                *coded = gb.bit()? == 1;
            }
            if p.v3_rtm && gb.bit()? == 1 {
                self.decode_lpc(p, gb)?;
            }
        }
        if gb.left() < 1 {
            return Err(invalid("tile ends early"));
        }
        let padding_zeroes = if gb.bit()? == 1 { gb.read(5)? } else { 0 };

        if rawpcm_tile {
            if p.bits_per_sample <= padding_zeroes {
                return Err(invalid("raw PCM padding"));
            }
            let bits = p.bits_per_sample - padding_zeroes;
            for ch in 0..p.channels {
                for j in 0..subframe_len {
                    self.residues[ch][j] = sbits(gb, bits)?;
                }
            }
        } else {
            if p.bits_per_sample < padding_zeroes {
                return Err(invalid("padding"));
            }
            for ch in 0..p.channels {
                if self.is_channel_coded[ch] {
                    self.decode_channel_residues(p, gb, ch, subframe_len)?;
                    let speed = if self.seekable_tile { 16 } else { 8 };
                    self.use_update_speed(p, ch, speed);
                    self.revert_cdlms(p, ch, subframe_len)?;
                } else {
                    self.residues[ch][..subframe_len].fill(0);
                }
            }
            if self.do_mclms {
                self.revert_mclms(p, subframe_len)?;
            }
            if self.do_inter_ch_decorr {
                self.revert_inter_ch_decorr(p, subframe_len);
            }
            if self.do_ac_filter {
                self.revert_acfilter(p, subframe_len);
            }
            if self.quant_stepsize != 1 {
                for residues in &mut self.residues[..p.channels] {
                    for residue in &mut residues[..subframe_len] {
                        *residue = residue.wrapping_mul(self.quant_stepsize as i32);
                    }
                }
            }
        }

        if let Some(frame) = &mut self.frame {
            for i in 0..self.channels_for_cur_subframe {
                let c = self.channel_indexes[i];
                let channel = &self.channels[c];
                let len = channel.subframe_len[channel.cur_subframe.min(MAX_SUBFRAMES - 1)];
                let at = frame.written[c];
                if at + len > frame.planes[c].len() {
                    return Err(invalid("tile beyond the frame"));
                }
                for (out, &residue) in frame.planes[c][at..at + len]
                    .iter_mut()
                    .zip(&self.residues[c][..len])
                {
                    *out = if p.bits_per_sample == 16 {
                        i32::from(
                            i32::from(residue as i16)
                                .wrapping_mul(1i32.wrapping_shl(padding_zeroes))
                                as i16,
                        )
                    } else {
                        residue.wrapping_mul(256u32.wrapping_shl(padding_zeroes) as i32)
                    };
                }
                frame.written[c] = at + len;
            }
        }

        for i in 0..self.channels_for_cur_subframe {
            let channel = &mut self.channels[self.channel_indexes[i]];
            if channel.cur_subframe >= channel.num_subframes {
                return Err(invalid("subframe beyond the tiling"));
            }
            channel.cur_subframe += 1;
        }
        Ok(())
    }

    /// Decodes one frame from the reservoir into `self.frame`. Returns the reference's
    /// value: 1 when more frames follow, 0 at the last one (or after an error inside the
    /// tiles), negative for errors before them.
    fn decode_frame(&mut self, p: &Params) -> i32 {
        self.frame = Some(Frame {
            planes: vec![vec![0; p.samples_per_frame]; p.channels],
            nb_samples: p.samples_per_frame as i64,
            written: [0; MAX_CHANNELS],
        });
        let reservoir = std::mem::take(&mut self.reservoir.data);
        // The reference reads a frame cut short at the end of the reservoir on into the
        // bytes after it; the last frame of a stream can be such a frame.
        let mut gb = Bits::lenient(&reservoir, self.reservoir.num_saved_bits);
        gb.pos = self.reservoir.pos;
        let result = self.decode_frame_bits(p, &mut gb);
        self.reservoir.pos = gb.pos;
        self.reservoir.data = reservoir;
        result
    }

    fn decode_frame_bits(&mut self, p: &Params, gb: &mut Bits) -> i32 {
        // Errors before the tiles: the frame is dropped.
        let header = (|| -> Result<usize> {
            let len = if p.len_prefix {
                gb.read(p.log2_frame_size)? as usize
            } else {
                0
            };
            self.decode_tilehdr(p, gb)?;
            Ok(len)
        })();
        let len = match header {
            Ok(len) => len,
            Err(_) => {
                self.packet_loss = true;
                self.frame = None;
                return -1;
            }
        };
        let skips = (|| -> Result<bool> {
            if p.dynamic_range_compression {
                gb.read(8)?;
            }
            if gb.bit()? == 1 {
                let bits = log2(2 * p.samples_per_frame as u32);
                if gb.bit()? == 1 {
                    // The start skip is parsed and, as in the reference, not applied.
                    gb.read(bits)?;
                }
                if gb.bit()? == 1 {
                    let skip = gb.read(bits)?;
                    if let Some(frame) = &mut self.frame {
                        frame.nb_samples -= i64::from(skip);
                        if frame.nb_samples <= 0 {
                            return Ok(false);
                        }
                    }
                }
            }
            Ok(true)
        })();
        match skips {
            Ok(true) => {}
            Ok(false) => return -1,
            Err(_) => {
                self.packet_loss = true;
                self.frame = None;
                return -1;
            }
        }

        self.parsed_all_subframes = false;
        for channel in &mut self.channels {
            channel.decoded_samples = 0;
            channel.cur_subframe = 0;
        }
        while !self.parsed_all_subframes {
            let decoded = self.channels[0].decoded_samples;
            if self.decode_subframe(p, gb).is_err() {
                self.packet_loss = true;
                if let Some(frame) = &mut self.frame
                    && frame.nb_samples != 0
                {
                    frame.nb_samples = decoded as i64;
                }
                return 0;
            }
        }

        if p.len_prefix {
            let consumed = gb.pos - self.reservoir.frame_offset;
            if len != consumed + 2 || gb.skip(len - consumed - 1).is_err() {
                self.packet_loss = true;
                return 0;
            }
        }
        // A trailer past the reservoir reads as "no more frames".
        i32::from(matches!(gb.bit(), Ok(1)))
    }

    /// The decoded frame, if it holds samples.
    fn take_frame(&mut self) -> Option<Vec<Vec<i32>>> {
        let frame = self.frame.take()?;
        let len = usize::try_from(frame.nb_samples)
            .ok()
            .filter(|&len| len > 0)?;
        Some(
            frame
                .planes
                .into_iter()
                .map(|mut plane| {
                    plane.truncate(len);
                    plane
                })
                .collect(),
        )
    }

    /// One call of the reference's packet decoder on the unconsumed rest of a packet.
    /// Returns the frame it produced and the whole bytes it consumed; the bits it used of
    /// the next byte carry over to the next call.
    fn decode_call(&mut self, p: &Params, buf: &[u8]) -> (Option<Vec<Vec<i32>>>, Result<usize>) {
        self.frame = None;
        // A call starts a block when the previous one finished or broke, as in the
        // reference; otherwise it continues the block where the last call stopped.
        let first = self.packet_done || self.packet_loss;
        let mut pgb;
        let result = if first {
            let size = p.block_align.min(buf.len());
            self.next_packet_start = buf.len() - size;
            pgb = Bits::new(buf, size * 8);
            self.decode_call_bits(p, &mut pgb, true)
        } else {
            let size = buf.len().saturating_sub(self.next_packet_start);
            pgb = Bits::new(buf, size * 8);
            pgb.skip(self.packet_offset)
                .and_then(|()| self.decode_call_bits(p, &mut pgb, false))
        };
        if result.is_err() {
            self.packet_loss = true;
        }
        let frame = self.take_frame();
        self.packet_offset = pgb.pos & 7;
        if self.packet_loss {
            return (frame, Err(invalid("packet loss")));
        }
        (frame, Ok(pgb.pos >> 3))
    }

    fn decode_call_bits(&mut self, p: &Params, pgb: &mut Bits, first: bool) -> Result<()> {
        if first {
            self.packet_done = false;
            let sequence = pgb.read(4)?;
            // Seekable frame in packet, spliced packet: unused.
            pgb.skip(2)?;
            let mut num_bits_prev_frame = pgb.read(p.log2_frame_size)? as usize;
            if !self.packet_loss && (self.packet_sequence_number + 1) & 0xf != sequence {
                self.packet_loss = true;
            }
            self.packet_sequence_number = sequence;
            if num_bits_prev_frame > 0 {
                let remaining = pgb.left();
                let complete = num_bits_prev_frame < remaining;
                if !complete {
                    num_bits_prev_frame = remaining;
                    self.packet_done = true;
                }
                self.save_bits(p, pgb, num_bits_prev_frame, true)?;
                if complete && !self.packet_loss {
                    self.decode_frame(p);
                }
            }
            if self.packet_loss {
                self.reservoir.num_saved_bits = 0;
                self.reservoir.put_bits = 0;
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
                self.save_bits(p, pgb, frame_size, false)?;
                if !self.packet_loss {
                    self.packet_done = self.decode_frame(p) == 0;
                }
            } else if !p.len_prefix && self.reservoir.num_saved_bits > self.reservoir.pos {
                self.packet_done = self.decode_frame(p) == 0;
            } else {
                self.packet_done = true;
            }
        }
        let remaining = pgb.left();
        if self.packet_done && !self.packet_loss && remaining > 0 {
            self.save_bits(p, pgb, remaining, false)?;
        }
        Ok(())
    }

    /// Decodes a packet into planar frames, calling the block decoder until the packet is
    /// consumed. On error the frames decoded before it (and a frame the failing call still
    /// produced) are kept, and the rest of the packet is dropped. Returns whether the first
    /// frame came from the packet's first call.
    fn decode_packet(
        &mut self,
        p: &Params,
        data: &[u8],
        frames: &mut Vec<Vec<Vec<i32>>>,
    ) -> (bool, Result<()>) {
        let mut timed = false;
        let mut consumed = 0;
        let mut calls = 0;
        let mut samples = 0;
        while consumed < data.len() {
            let (frame, result) = self.decode_call(p, &data[consumed..]);
            if let Some(frame) = frame {
                timed |= calls == 0;
                samples += frame.len() * frame[0].len();
                frames.push(frame);
            }
            match result {
                Ok(bytes) => consumed += bytes,
                Err(error) => return (timed, Err(error)),
            }
            calls += 1;
            if calls > MAX_CALLS_PER_PACKET || samples > MAX_SAMPLES_PER_PACKET {
                self.packet_loss = true;
                return (timed, Err(invalid("packet does not advance")));
            }
        }
        (timed, Ok(()))
    }

    /// The end of stream calls: frames still complete in the reservoir.
    fn drain(&mut self, p: &Params, frames: &mut Vec<Vec<Vec<i32>>>) -> Result<()> {
        let mut samples = 0;
        loop {
            self.frame = None;
            self.packet_done = false;
            if self.reservoir.num_saved_bits <= self.reservoir.pos {
                return Ok(());
            }
            if self.decode_frame(p) == 0 {
                self.reservoir.num_saved_bits = 0;
            }
            let Some(frame) = self.take_frame() else {
                return Ok(());
            };
            samples += frame.len() * frame[0].len();
            frames.push(frame);
            if self.packet_loss {
                return Err(invalid("packet loss"));
            }
            if samples > MAX_SAMPLES_PER_PACKET {
                return Err(invalid("reservoir does not drain"));
            }
        }
    }

    fn flush(&mut self) {
        self.packet_loss = true;
        self.packet_done = false;
        self.reservoir.num_saved_bits = 0;
        self.reservoir.frame_offset = 0;
        self.reservoir.put_bits = 0;
        self.next_packet_start = 0;
        self.cdlms[0][0].order = 0;
        self.frame = None;
    }
}

/// Streaming WMA Lossless decoder; one interleaved [`AudioFrame`] per packet.
pub struct Decoder {
    params: Params,
    state: State,
    time_base: Rational,
    /// The last timestamp taken from a packet and the samples per channel output since.
    timeline: Option<(i64, usize)>,
    pending: VecDeque<AudioFrame>,
    drained: bool,
}

impl Decoder {
    /// Builds a decoder for a `wmalossless` stream. `coding` carries the container's block
    /// alignment, which is required.
    pub fn new(stream: &StreamInfo, coding: AudioCoding) -> Result<Self> {
        if !is_wma_lossless(&stream.codec) {
            return Err(Error::Unsupported(format!(
                "codec {:?} is not WMA Lossless",
                stream.codec
            )));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(invalid("time base"));
        }
        let params = Params::new(stream, coding)?;
        let state = State::new(&params);
        Ok(Self {
            params,
            state,
            time_base: stream.time_base,
            timeline: None,
            pending: VecDeque::new(),
            drained: false,
        })
    }

    pub fn channels(&self) -> usize {
        self.params.channels
    }

    pub fn sample_rate(&self) -> u32 {
        self.params.sample_rate
    }

    /// 16 or 24.
    pub fn bits_per_sample(&self) -> u32 {
        self.params.bits_per_sample
    }

    /// The speaker mask of the extradata (zero when the stream states none).
    pub fn channel_mask(&self) -> u32 {
        self.params.channel_mask
    }

    fn interleave(&self, frames: &[Vec<Vec<i32>>]) -> Vec<i32> {
        let total: usize = frames.iter().map(|frame| frame[0].len()).sum();
        let mut out = Vec::with_capacity(total * self.params.channels);
        for frame in frames {
            for i in 0..frame[0].len() {
                out.extend(frame.iter().map(|plane| plane[i]));
            }
        }
        out
    }

    /// Decodes one packet, appending interleaved integer samples to `out` in the reference's
    /// sample format: 16-bit values for 16-bit streams, 24-bit values in the top bits of an
    /// `i32` for 24-bit streams. On error the frames decoded before it are still appended,
    /// as the reference outputs them, and the rest of the packet is dropped.
    pub fn decode_packet_raw(&mut self, data: &[u8], out: &mut Vec<i32>) -> Result<()> {
        let mut frames = Vec::new();
        let (_, result) = self.state.decode_packet(&self.params, data, &mut frames);
        out.extend(self.interleave(&frames));
        result
    }

    /// The frames left in the reservoir at the end of the stream, as
    /// [`Decoder::decode_packet_raw`]; empty after the first call.
    pub fn drain_raw(&mut self) -> Vec<i32> {
        if std::mem::replace(&mut self.drained, true) {
            return Vec::new();
        }
        let mut frames = Vec::new();
        let _ = self.state.drain(&self.params, &mut frames);
        self.interleave(&frames)
    }

    fn to_float(&self, samples: &[i32]) -> Vec<f32> {
        let scale = if self.params.bits_per_sample == 16 {
            1.0 / 32768.0
        } else {
            1.0 / 2_147_483_648.0
        };
        samples
            .iter()
            .map(|&sample| sample as f32 * scale)
            .collect()
    }

    fn push(&mut self, pts: Option<i64>, timed: bool, samples: Vec<f32>) {
        if samples.is_empty() {
            return;
        }
        let channels = self.params.channels;
        let (base, done) = match (self.timeline, pts) {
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

    /// Queues the frames left in the reservoir at the end of the stream, once.
    pub fn finish(&mut self) {
        let samples = self.drain_raw();
        let samples = self.to_float(&samples);
        self.push(None, false, samples);
    }

    fn duration(&self, samples: usize) -> i64 {
        let ticks = samples as i128 * i128::from(self.time_base.den)
            / (i128::from(self.time_base.num) * i128::from(self.params.sample_rate));
        ticks.clamp(0, i128::from(i64::MAX)) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let mut frames = Vec::new();
        let (timed, result) = self
            .state
            .decode_packet(&self.params, &packet.data, &mut frames);
        let samples = self.interleave(&frames);
        let samples = self.to_float(&samples);
        self.push(packet.pts, timed, samples);
        result
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.timeline = None;
        self.drained = false;
        self.state.flush();
    }
}
