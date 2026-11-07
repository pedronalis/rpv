//! ALAC (Apple Lossless Audio Codec) decoder.
//!
//! The decoder consumes the `alac` magic cookie stored by MP4 (`alac` atom) and Matroska
//! (`A_ALAC` CodecPrivate), reads the element headers of a frame, undoes the adaptive Rice
//! coding, runs the adaptive FIR predictor, reverses the stereo decorrelation and returns the
//! original 16, 20, 24 or 32 bit samples. It is bit exact against FFmpeg's `alac` decoder.
//!
//! Samples are returned right aligned in `i32`, in the source bit depth. [`AudioFrame`] scales
//! them to `f32` in `-1.0..=1.0`, as required by `rpv-core`.

#![forbid(unsafe_code)]

use rpv_core::StreamInfo as CoreStreamInfo;
use rpv_core::{AudioDecoder, AudioFrame, Error, Packet, Rational, Result};
use std::collections::VecDeque;

mod bits;

pub use bits::sign_extend;

use bits::BitReader;

const TYPE_SCE: u32 = 0;
const TYPE_CPE: u32 = 1;
const TYPE_LFE: u32 = 3;
const TYPE_END: u32 = 7;
const MAX_CHANNELS: usize = 8;

/// Parsed ALAC magic cookie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    /// Samples per frame; also the frame size when a frame does not carry its own size.
    pub frame_length: u32,
    pub compatible_version: u8,
    pub bit_depth: u8,
    pub rice_history_mult: u8,
    pub rice_initial_history: u8,
    pub rice_limit: u8,
    pub channels: u8,
    pub max_run: u16,
    pub max_frame_bytes: u32,
    pub avg_bit_rate: u32,
    pub sample_rate: u32,
}

impl StreamInfo {
    /// Parses the 24-byte cookie, the 36-byte QuickTime atom (`size`, `alac`, version, cookie)
    /// or the bare cookie Matroska stores.
    pub fn parse(extradata: &[u8]) -> Result<Self> {
        let body = if extradata.len() >= 12 && &extradata[4..8] == b"alac" {
            &extradata[12..]
        } else {
            extradata
        };
        if body.len() < 24 {
            return Err(Error::Invalid("short ALAC magic cookie".into()));
        }
        let frame_length = be32(body, 0);
        // Apple ships 4096; anything larger only serves to make a hostile cookie allocate
        // hundreds of megabytes, so keep a generous but bounded ceiling.
        if frame_length == 0 || frame_length > 1_048_576 {
            return Err(Error::Invalid("invalid ALAC frame length".into()));
        }
        let bit_depth = body[5];
        if !matches!(bit_depth, 16 | 20 | 24 | 32) {
            return Err(Error::Unsupported(format!("ALAC bit depth {bit_depth}")));
        }
        let channels = body[9];
        if channels == 0 || channels as usize > MAX_CHANNELS {
            return Err(Error::Unsupported(format!("ALAC with {channels} channels")));
        }
        let sample_rate = be32(body, 20);
        if sample_rate == 0 {
            return Err(Error::Invalid("ALAC without sample rate".into()));
        }
        Ok(Self {
            frame_length,
            compatible_version: body[4],
            bit_depth,
            rice_history_mult: body[6],
            rice_initial_history: body[7],
            rice_limit: body[8],
            channels,
            max_run: be16(body, 10),
            max_frame_bytes: be32(body, 12),
            avg_bit_rate: be32(body, 16),
            sample_rate,
        })
    }
}

/// One decoded ALAC frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedFrame {
    pub pts: i64,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u32,
    /// Interleaved samples, right aligned in the source bit depth.
    pub samples: Vec<i32>,
}

/// Streaming ALAC decoder.
pub struct Decoder {
    info: StreamInfo,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// Builds a decoder from the track's CodecPrivate.
    pub fn new(stream: &CoreStreamInfo) -> Result<Self> {
        Self::from_streaminfo(StreamInfo::parse(&stream.extradata)?, stream.time_base)
    }

    pub fn from_streaminfo(info: StreamInfo, time_base: Rational) -> Result<Self> {
        if time_base.num <= 0 || time_base.den <= 0 {
            return Err(Error::Invalid("invalid ALAC time base".into()));
        }
        Ok(Self {
            info,
            time_base,
            next_pts: None,
            pending: VecDeque::new(),
        })
    }

    pub fn streaminfo(&self) -> &StreamInfo {
        &self.info
    }

    /// Decodes one packet (one ALAC frame).
    pub fn decode_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<DecodedFrame> {
        let current_pts = pts.or(self.next_pts).unwrap_or(0);
        let frame = self.decode_frame(data, current_pts)?;
        let count = frame.samples.len() / frame.channels as usize;
        self.next_pts = Some(current_pts.saturating_add(self.duration(count)));
        Ok(frame)
    }

    fn duration(&self, samples: usize) -> i64 {
        let numerator = samples as i128 * self.time_base.den as i128;
        let denominator = self.info.sample_rate as i128 * self.time_base.num as i128;
        (numerator / denominator) as i64
    }

    fn decode_frame(&self, data: &[u8], pts: i64) -> Result<DecodedFrame> {
        let mut gb = BitReader::new(data);
        let total = self.info.channels as usize;
        let offsets = &OFFSETS[total - 1];
        let mut output: Vec<i32> = Vec::new();
        let mut nb_samples = 0usize;
        let mut channels = 0usize;
        let mut got_end = false;

        while gb.left() >= 3 {
            let element = gb.read(3)?;
            if element == TYPE_END {
                got_end = true;
                break;
            }
            let element_channels = match element {
                TYPE_SCE | TYPE_LFE => 1,
                TYPE_CPE => 2,
                other => {
                    return Err(Error::Unsupported(format!("ALAC syntax element {other}")));
                }
            };
            if channels + element_channels > total {
                return Err(Error::Invalid("ALAC element channel count".into()));
            }
            let destination = offsets[channels] as usize;
            if destination + element_channels > total {
                return Err(Error::Invalid("ALAC element channel map".into()));
            }
            let (samples, element_samples) = self.decode_element(&mut gb, element_channels)?;
            if nb_samples == 0 {
                nb_samples = samples;
                output = vec![0; nb_samples * total];
            } else if samples != nb_samples {
                return Err(Error::Invalid("ALAC sample count mismatch".into()));
            }
            for (local, values) in element_samples.iter().enumerate() {
                let target = destination + local;
                for (index, value) in values.iter().enumerate() {
                    output[index * total + target] = *value;
                }
            }
            channels += element_channels;
        }

        if !got_end || channels != total || nb_samples == 0 {
            return Err(Error::Invalid("incomplete ALAC packet".into()));
        }
        Ok(DecodedFrame {
            pts,
            sample_rate: self.info.sample_rate,
            channels: total as u16,
            bits_per_sample: self.info.bit_depth as u32,
            samples: output,
        })
    }

    /// Decodes one element and returns `(sample count, per-element channels)`.
    fn decode_element(
        &self,
        gb: &mut BitReader,
        channels: usize,
    ) -> Result<(usize, Vec<Vec<i32>>)> {
        gb.skip(4)?; // element instance tag
        gb.skip(12)?; // unused header bits
        let has_size = gb.read(1)? != 0;
        let extra_bits = gb.read(2)? << 3;
        let bps = self.info.bit_depth as i32 - extra_bits as i32 + channels as i32 - 1;
        if !(1..=32).contains(&bps) {
            return Err(Error::Invalid("ALAC element bit depth".into()));
        }
        let bps = bps as u32;
        let compressed = gb.read(1)? == 0;
        let output_samples = if has_size {
            gb.read(32)?
        } else {
            self.info.frame_length
        };
        if output_samples == 0 || output_samples > self.info.frame_length {
            return Err(Error::Invalid("invalid ALAC frame sample count".into()));
        }
        let count = output_samples as usize;

        let mut output: Vec<Vec<i32>> = (0..channels).map(|_| vec![0; count]).collect();
        if !compressed {
            let sample_size = self.info.bit_depth as u32;
            let needed = count as u64 * channels as u64 * sample_size as u64;
            if (gb.left() as u64) < needed {
                return Err(Error::Eof);
            }
            for index in 0..count {
                for channel in output.iter_mut() {
                    channel[index] = gb.read_signed(sample_size)?;
                }
            }
            truncate(&mut output, self.info.bit_depth as u32);
            return Ok((count, output));
        }

        if self.info.rice_limit == 0 {
            return Err(Error::Unsupported("ALAC with rice limit 0".into()));
        }
        if gb.left() < 16 {
            return Err(Error::Eof);
        }
        let decorr_shift = gb.read(8)?;
        let decorr_left_weight = gb.read(8)?;
        if channels == 2 && decorr_left_weight != 0 && decorr_shift > 31 {
            return Err(Error::Invalid("ALAC stereo decorrelation shift".into()));
        }

        let mut prediction_type = [0u32; 2];
        let mut lpc_quant = [0u32; 2];
        let mut rice_history_mult = [0u32; 2];
        let mut lpc_order = [0usize; 2];
        let mut coefs: [Vec<i16>; 2] = [Vec::new(), Vec::new()];
        for channel in 0..channels {
            if gb.left() < 16 {
                return Err(Error::Eof);
            }
            prediction_type[channel] = gb.read(4)?;
            lpc_quant[channel] = gb.read(4)?;
            rice_history_mult[channel] = gb.read(3)?;
            lpc_order[channel] = gb.read(5)? as usize;
            if lpc_order[channel] >= self.info.frame_length as usize || lpc_quant[channel] == 0 {
                return Err(Error::Invalid("invalid ALAC predictor".into()));
            }
            let order = lpc_order[channel];
            if gb.left() < order * 16 {
                return Err(Error::Eof);
            }
            coefs[channel] = vec![0; order];
            for index in (0..order).rev() {
                coefs[channel][index] = gb.read_signed(16)? as i16;
            }
        }

        let extra: Vec<Vec<i32>> = if extra_bits > 0 {
            let needed = count as u64 * channels as u64 * extra_bits as u64;
            if (gb.left() as u64) < needed {
                return Err(Error::Eof);
            }
            let mut values: Vec<Vec<i32>> = (0..channels).map(|_| vec![0; count]).collect();
            for index in 0..count {
                for channel in values.iter_mut() {
                    channel[index] = gb.read(extra_bits)? as i32;
                }
            }
            values
        } else {
            Vec::new()
        };

        for channel in 0..channels {
            let history = rice_history_mult[channel] * self.info.rice_history_mult as u32 / 4;
            let residual = rice_decompress(
                gb,
                count,
                bps,
                history,
                self.info.rice_initial_history,
                self.info.rice_limit,
            )?;
            let predicted = if prediction_type[channel] == 15 {
                let first = lpc_prediction(&residual, count, bps, &[], 31, 0);
                lpc_prediction(
                    &first,
                    count,
                    bps,
                    &coefs[channel],
                    lpc_order[channel],
                    lpc_quant[channel],
                )
            } else {
                lpc_prediction(
                    &residual,
                    count,
                    bps,
                    &coefs[channel],
                    lpc_order[channel],
                    lpc_quant[channel],
                )
            };
            output[channel] = predicted;
        }

        if channels == 2 {
            if decorr_left_weight != 0 {
                decorrelate_stereo(&mut output, count, decorr_shift, decorr_left_weight);
            }
            if extra_bits > 0 {
                append_extra_bits(&mut output, &extra, extra_bits);
            }
        } else if extra_bits > 0 {
            append_extra_bits(&mut output, &extra, extra_bits);
        }
        truncate(&mut output, self.info.bit_depth as u32);
        Ok((count, output))
    }

    pub fn audio_frame(&self, frame: DecodedFrame) -> AudioFrame {
        let scale = (1u64 << (frame.bits_per_sample - 1)) as f32;
        AudioFrame {
            pts: frame.pts,
            sample_rate: frame.sample_rate,
            channels: frame.channels,
            samples: frame
                .samples
                .iter()
                .map(|sample| *sample as f32 / scale)
                .collect(),
        }
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let frame = self.decode_packet(&packet.data, packet.pts)?;
        self.pending.push_back(self.audio_frame(frame));
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.next_pts = None;
    }
}

fn be16(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([data[at], data[at + 1]])
}

fn be32(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn log2(value: u32) -> u32 {
    if value == 0 {
        0
    } else {
        31 - value.leading_zeros()
    }
}

fn decode_scalar(gb: &mut BitReader, k: u32, bps: u32) -> Result<u32> {
    let mut value = gb.unary_ones(9)?;
    if value > 8 {
        value = gb.read(bps)?;
    } else if k != 1 {
        if k == 0 {
            return Err(Error::Invalid("ALAC rice parameter 0".into()));
        }
        let extra = gb.show(k)?;
        value = (value << k).wrapping_sub(value);
        if extra > 1 {
            value = value.wrapping_add(extra - 1);
            gb.skip(k)?;
        } else {
            gb.skip(k - 1)?;
        }
    }
    Ok(value)
}

fn rice_decompress(
    gb: &mut BitReader,
    count: usize,
    bps: u32,
    history_mult: u32,
    initial_history: u8,
    rice_limit: u8,
) -> Result<Vec<i32>> {
    let mut out = vec![0i32; count];
    let mut history = initial_history as u32;
    let mut sign_modifier = 0u32;
    let mut index = 0usize;
    while index < count {
        if gb.left() == 0 {
            return Err(Error::Eof);
        }
        let mut k = log2((history >> 9) + 3).min(rice_limit as u32);
        let mut value = decode_scalar(gb, k, bps)?;
        value = value.wrapping_add(sign_modifier);
        sign_modifier = 0;
        out[index] = ((value >> 1) as i32) ^ -((value & 1) as i32);

        if value > 0xffff {
            history = 0xffff;
        } else {
            history = history
                .wrapping_add(value.wrapping_mul(history_mult))
                .wrapping_sub(history.wrapping_mul(history_mult) >> 9);
        }

        if history < 128 && index + 1 < count {
            k = (7 - log2(history) + ((history + 16) >> 6)).min(rice_limit as u32);
            let mut block_size = decode_scalar(gb, k, 16)? as usize;
            if block_size > 0 {
                if block_size >= count - index {
                    block_size = count - index - 1;
                }
                for slot in &mut out[index + 1..index + 1 + block_size] {
                    *slot = 0;
                }
                index += block_size;
            }
            if block_size <= 0xffff {
                sign_modifier = 1;
            }
            history = 0;
        }
        index += 1;
    }
    Ok(out)
}

fn sign_only(value: i32) -> i32 {
    value.signum()
}

fn lpc_prediction(
    error: &[i32],
    count: usize,
    bps: u32,
    coefs: &[i16],
    order: usize,
    quant: u32,
) -> Vec<i32> {
    let mut out = vec![0i32; count];
    if count == 0 {
        return out;
    }
    out[0] = error[0];
    if count <= 1 {
        return out;
    }
    if order == 0 {
        out[1..].copy_from_slice(&error[1..count]);
        return out;
    }
    if order == 31 {
        for index in 1..count {
            out[index] = sign_extend(out[index - 1].wrapping_add(error[index]), bps);
        }
        return out;
    }

    let mut index = 1usize;
    while index <= order && index < count {
        out[index] = sign_extend(out[index - 1].wrapping_add(error[index]), bps);
        index += 1;
    }
    let mut coefs = coefs.to_vec();
    while index < count {
        let d = out[index - order - 1];
        let mut value = 0i32;
        for (tap, coef) in coefs.iter().enumerate() {
            let prediction = out[index - order + tap];
            value = value.wrapping_add(
                (prediction as i32)
                    .wrapping_sub(d)
                    .wrapping_mul(*coef as i32),
            );
        }
        let rounded = ((value as i64 + (1i64 << (quant - 1))) >> quant) as u32;
        let combined = rounded.wrapping_add((d as u32).wrapping_add(error[index] as u32));
        out[index] = sign_extend(combined as i32, bps);

        let mut error_value = error[index] as u32;
        let error_sign = sign_only(error[index]);
        if error_sign != 0 {
            let mut tap = 0usize;
            while tap < order && (error_value as i32).wrapping_mul(error_sign) > 0 {
                let difference = d.wrapping_sub(out[index - order + tap]);
                let sign = sign_only(difference).wrapping_mul(error_sign);
                coefs[tap] = (coefs[tap] as i32).wrapping_sub(sign) as i16;
                let scaled = (difference as u32).wrapping_mul(sign as u32) as i32;
                error_value = error_value
                    .wrapping_sub(((scaled >> quant) as u32).wrapping_mul(tap as u32 + 1));
                tap += 1;
            }
        }
        index += 1;
    }
    out
}

#[allow(clippy::needless_range_loop)]
fn decorrelate_stereo(channels: &mut [Vec<i32>], count: usize, shift: u32, weight: u32) {
    for index in 0..count {
        let mut a = channels[0][index] as u32;
        let b = channels[1][index] as u32;
        let correction = (b.wrapping_mul(weight) as i32) >> shift;
        a = a.wrapping_sub(correction as u32);
        channels[0][index] = b.wrapping_add(a) as i32;
        channels[1][index] = a as i32;
    }
}

fn append_extra_bits(channels: &mut [Vec<i32>], extra: &[Vec<i32>], extra_bits: u32) {
    for (channel, values) in channels.iter_mut().enumerate() {
        for (index, value) in values.iter_mut().enumerate() {
            *value =
                ((*value as u32).wrapping_shl(extra_bits) | extra[channel][index] as u32) as i32;
        }
    }
}

fn truncate(channels: &mut [Vec<i32>], bits: u32) {
    if bits >= 32 {
        return;
    }
    for values in channels.iter_mut() {
        for value in values.iter_mut() {
            *value = sign_extend(*value, bits);
        }
    }
}

/// Channel destination offsets for the standard ALAC layouts, indexed by element channel.
const OFFSETS: [[u8; MAX_CHANNELS]; MAX_CHANNELS] = [
    [0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 0, 0, 0, 0, 0, 0],
    [2, 0, 1, 0, 0, 0, 0, 0],
    [2, 0, 1, 3, 0, 0, 0, 0],
    [2, 0, 1, 3, 4, 0, 0, 0],
    [2, 0, 1, 4, 5, 3, 0, 0],
    [2, 0, 1, 4, 5, 6, 3, 0],
    [2, 6, 7, 0, 1, 4, 5, 3],
];
