//! TTA (The Lossless True Audio) decoder, format 1 (unencrypted), 8, 16 and 24 bit.
//!
//! The codec extradata is the 22 byte `TTA1` header (signature, format, channels, bits per
//! sample, sample rate, total samples, header CRC). Every packet is one frame: adaptive Rice
//! coded residuals read least significant bit first, an eight tap sign-sign LMS filter, a fixed
//! first order predictor and, for more than one channel, a mid/side style decorrelation; the
//! frame ends with a CRC-32 that this decoder verifies.
//!
//! Output is bit identical to FFmpeg's `tta` decoder. Samples are right aligned in `i32`
//! (8 bit samples are signed, centred on zero) through [`Decoder::decode_packet`]; the
//! [`AudioDecoder`] implementation scales them to `f32`.

#![forbid(unsafe_code)]
mod demux;
pub use demux::TtaDemuxer;

use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;

const HEADER_LEN: usize = 22;
const MAX_CHANNELS: usize = 16;
/// Per-channel filter shift by bytes per sample (1 to 3).
const FILTER_SHIFT: [u32; 3] = [10, 9, 10];

/// Powers of two with the saturating tail the reference tables use.
fn shift_1(index: u32) -> u32 {
    match index {
        0..=31 => 1 << index,
        32..=39 => 0x8000_0000,
        _ => 0xffff_ffff,
    }
}

fn shift_16(index: u32) -> u32 {
    shift_1(index + 4)
}

/// The fields of the `TTA1` header this decoder needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub channels: usize,
    pub bits_per_sample: u32,
    pub sample_rate: u32,
    /// Total samples per channel in the stream.
    pub samples: u32,
}

impl Header {
    pub fn parse(extradata: &[u8]) -> Result<Self> {
        if extradata.len() < HEADER_LEN {
            return Err(Error::Invalid(
                "TTA extradata shorter than its header".into(),
            ));
        }
        if &extradata[..4] != b"TTA1" {
            return Err(Error::Invalid("missing TTA1 signature".into()));
        }
        let u16le = |at: usize| u16::from_le_bytes([extradata[at], extradata[at + 1]]);
        let u32le = |at: usize| {
            u32::from_le_bytes([
                extradata[at],
                extradata[at + 1],
                extradata[at + 2],
                extradata[at + 3],
            ])
        };
        let format = u16le(4);
        if format == 2 {
            return Err(Error::Unsupported("encrypted TTA".into()));
        }
        if format != 1 {
            return Err(Error::Invalid("unknown TTA format".into()));
        }
        let channels = usize::from(u16le(6));
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(Error::Invalid("invalid TTA channel count".into()));
        }
        let bits_per_sample = u32::from(u16le(8));
        let sample_rate = u32le(10);
        if sample_rate == 0 || sample_rate > 0x7f_ffff {
            return Err(Error::Invalid("invalid TTA sample rate".into()));
        }
        Ok(Self {
            channels,
            bits_per_sample,
            sample_rate,
            samples: u32le(14),
        })
    }

    fn bytes(&self) -> usize {
        (self.bits_per_sample as usize).div_ceil(8)
    }
}

/// Streaming TTA decoder; one [`AudioFrame`] per packet.
pub struct Decoder {
    header: Header,
    bytes: usize,
    frame_length: usize,
    last_frame_length: usize,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// Builds a decoder from the stream's `TTA1` extradata. Encrypted streams and sample sizes
    /// other than 8, 16 and 24 bits are [`Error::Unsupported`].
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        if stream.codec != Codec::Other("tta".into()) {
            return Err(Error::Unsupported(format!(
                "codec {:?} is not TTA",
                stream.codec
            )));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(Error::Invalid("invalid TTA time base".into()));
        }
        let header = Header::parse(&stream.extradata)?;
        let bytes = header.bytes();
        if !(1..=3).contains(&bytes) {
            return Err(Error::Unsupported(format!(
                "{} bit TTA",
                header.bits_per_sample
            )));
        }
        let frame_length = (256 * u64::from(header.sample_rate) / 245) as usize;
        Ok(Self {
            header,
            bytes,
            frame_length,
            last_frame_length: header.samples as usize % frame_length,
            time_base: stream.time_base,
            next_pts: None,
            pending: VecDeque::new(),
        })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Bits of each output sample: 8, 16 or 24.
    pub fn bits_per_sample(&self) -> u32 {
        self.bytes as u32 * 8
    }

    /// Decodes one frame into interleaved samples right aligned in `i32`.
    pub fn decode_packet(&self, data: &[u8]) -> Result<Vec<i32>> {
        if data.len() < 4 {
            return Err(Error::Invalid("TTA frame shorter than its CRC".into()));
        }
        let (body, tail) = data.split_at(data.len() - 4);
        if crc32(body) != u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) {
            return Err(Error::Invalid("TTA frame CRC mismatch".into()));
        }
        let channels = self.header.channels;
        let mut state: Vec<Channel> = (0..channels)
            .map(|_| Channel::new(FILTER_SHIFT[self.bytes - 1]))
            .collect();
        let mut bits = Bits { data: body, pos: 0 };
        let mut out = vec![0i32; self.frame_length * channels];
        let mut frames = self.frame_length;
        let mut index = 0;
        while index < self.frame_length {
            let base = index * channels;
            for (c, channel) in state.iter_mut().enumerate() {
                out[base + c] = channel.decode(&mut bits, self.bytes)?;
            }
            if channels > 1 {
                let row = &mut out[base..base + channels];
                row[channels - 1] = row[channels - 1].wrapping_add(row[channels - 2] / 2);
                for c in (0..channels - 1).rev() {
                    row[c] = row[c + 1].wrapping_sub(row[c]);
                }
            }
            index += 1;
            // A short final frame ends with the data padded to a byte, then the CRC.
            if index == self.last_frame_length && bits.left() < 8 {
                frames = index;
                break;
            }
        }
        out.truncate(frames * channels);
        for sample in &mut out {
            *sample = match self.bytes {
                1 => i32::from(*sample as i8),
                2 => i32::from(*sample as i16),
                _ => (*sample << 8) >> 8,
            };
        }
        Ok(out)
    }

    fn duration(&self, frames: usize) -> i64 {
        let numerator = frames as i128 * i128::from(self.time_base.den);
        let denominator = i128::from(self.header.sample_rate) * i128::from(self.time_base.num);
        (numerator / denominator) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let samples = self.decode_packet(&packet.data)?;
        let pts = packet.pts.or(self.next_pts).unwrap_or(0);
        let channels = self.header.channels;
        self.next_pts = Some(pts.saturating_add(self.duration(samples.len() / channels)));
        let scale = (1u32 << (self.bits_per_sample() - 1)) as f32;
        self.pending.push_back(AudioFrame {
            pts,
            sample_rate: self.header.sample_rate,
            channels: channels as u16,
            samples: samples.iter().map(|&s| s as f32 / scale).collect(),
        });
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

/// Least-significant-bit-first reader over one frame.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn left(&self) -> usize {
        self.data.len() * 8 - self.pos
    }

    /// Counts one bits up to the next zero bit, which is consumed.
    fn unary(&mut self) -> Result<u32> {
        let mut count = 0u32;
        loop {
            let Some(&byte) = self.data.get(self.pos / 8) else {
                return Err(Error::Invalid("TTA frame ends inside a code".into()));
            };
            let offset = (self.pos % 8) as u32;
            // Bits above the byte are zero, so the run never extends past it.
            let ones = (!(u32::from(byte) >> offset)).trailing_zeros();
            count = count.saturating_add(ones);
            if ones < 8 - offset {
                self.pos += ones as usize + 1;
                return Ok(count);
            }
            self.pos += (8 - offset) as usize;
        }
    }

    fn read(&mut self, count: u32) -> Result<u32> {
        if self.left() < count as usize {
            return Err(Error::Invalid("TTA frame ends inside a code".into()));
        }
        let mut value = 0u64;
        for bit in 0..count {
            let at = self.pos + bit as usize;
            value |= u64::from((self.data[at / 8] >> (at % 8)) & 1) << bit;
        }
        self.pos += count as usize;
        Ok(value as u32)
    }
}

struct Channel {
    k0: u32,
    k1: u32,
    sum0: u32,
    sum1: u32,
    predictor: i32,
    filter: Filter,
}

impl Channel {
    fn new(shift: u32) -> Self {
        Self {
            k0: 10,
            k1: 10,
            sum0: shift_16(10),
            sum1: shift_16(10),
            predictor: 0,
            filter: Filter::new(shift),
        }
    }

    fn decode(&mut self, bits: &mut Bits, bytes: usize) -> Result<i32> {
        let mut unary = bits.unary()?;
        let (depth, k) = if unary == 0 {
            (0, self.k0)
        } else {
            unary -= 1;
            (1, self.k1)
        };
        if k > 31 {
            return Err(Error::Invalid("TTA Rice parameter out of range".into()));
        }
        let mut value = if k == 0 {
            if unary > i32::MAX as u32 {
                return Err(Error::Invalid("TTA code out of range".into()));
            }
            unary as i32
        } else {
            if unary > i32::MAX as u32 >> k {
                return Err(Error::Invalid("TTA code out of range".into()));
            }
            ((unary << k) + bits.read(k)?) as i32
        };
        if depth == 1 {
            self.sum1 = self
                .sum1
                .wrapping_add((value as u32).wrapping_sub(self.sum1 >> 4));
            if self.k1 > 0 && self.sum1 < shift_16(self.k1) {
                self.k1 -= 1;
            } else if self.sum1 > shift_16(self.k1 + 1) {
                self.k1 += 1;
            }
            value = value.wrapping_add(shift_1(self.k0) as i32);
        }
        self.sum0 = self
            .sum0
            .wrapping_add((value as u32).wrapping_sub(self.sum0 >> 4));
        if self.k0 > 0 && self.sum0 < shift_16(self.k0) {
            self.k0 -= 1;
        } else if self.sum0 > shift_16(self.k0 + 1) {
            self.k0 += 1;
        }
        // Undo the sign interleaving of the residual.
        let residual = 1i32.wrapping_add((value >> 1) ^ ((value & 1) - 1));
        let mut value = self.filter.process(residual);
        let predicted = |k: u32| {
            let x = self.predictor as i64 as u64;
            (((x << k).wrapping_sub(x)) >> k) as u32 as i32
        };
        value = value.wrapping_add(match bytes {
            1 => predicted(4),
            _ => predicted(5),
        });
        self.predictor = value;
        Ok(value)
    }
}

/// Eight tap adaptive filter with sign-sign coefficient updates.
struct Filter {
    shift: u32,
    round: i32,
    error: i32,
    qm: [u32; 8],
    dx: [i32; 8],
    dl: [i32; 8],
}

impl Filter {
    fn new(shift: u32) -> Self {
        Self {
            shift,
            round: shift_1(shift - 1) as i32,
            error: 0,
            qm: [0; 8],
            dx: [0; 8],
            dl: [0; 8],
        }
    }

    fn process(&mut self, input: i32) -> i32 {
        let Self {
            qm, dx, dl, error, ..
        } = self;
        if *error < 0 {
            for i in 0..8 {
                qm[i] = qm[i].wrapping_sub(dx[i] as u32);
            }
        } else if *error > 0 {
            for i in 0..8 {
                qm[i] = qm[i].wrapping_add(dx[i] as u32);
            }
        }
        let mut sum = self.round as u32;
        for i in 0..8 {
            sum = sum.wrapping_add((dl[i] as u32).wrapping_mul(qm[i]));
        }
        let round = sum as i32;

        dx.copy_within(1..5, 0);
        dl.copy_within(1..5, 0);
        dx[4] = (dl[4] >> 30) | 1;
        dx[5] = ((dl[5] >> 30) | 2) & !1;
        dx[6] = ((dl[6] >> 30) | 2) & !1;
        dx[7] = ((dl[7] >> 30) | 4) & !3;

        *error = input;
        let output = input.wrapping_add(round >> self.shift);

        dl[4] = 0i32.wrapping_sub(dl[5]);
        dl[5] = 0i32.wrapping_sub(dl[6]);
        dl[6] = output.wrapping_sub(dl[7]);
        dl[7] = output;
        dl[5] = dl[5].wrapping_add(dl[6]);
        dl[4] = dl[4].wrapping_add(dl[5]);
        output
    }
}

/// CRC-32 (IEEE, reflected, initial and final xor `0xffffffff`).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}
