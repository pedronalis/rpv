//! WavPack decoder (PCM modes) and a minimal `.wv` block demuxer.
//!
//! A packet is one or more complete WavPack blocks, each with its 32 byte `wvpk` header,
//! that together carry every channel of the same samples: the layout of FFmpeg's `wv`
//! demuxer, which [`WvDemuxer`] reproduces and which `rpv-mkv` rebuilds from Matroska's
//! `A_WAVPACK4` blocks. Each block holds metadata sub-blocks (decorrelation terms, weights
//! and history, entropy medians, hybrid and integer/float shaping) followed by the bit packed
//! residuals, an adaptive Golomb-like code with zero runs, undone through up to sixteen
//! decorrelation passes, joint stereo and a per-block checksum this decoder verifies.
//!
//! Lossless and hybrid lossy integer audio (8 to 32 bit) and 32 bit float are decoded, mono,
//! stereo, false stereo and multichannel (several blocks per packet). Output is bit identical
//! to FFmpeg's `wavpack` decoder: 8 and 16 bit material as `s16`, 24 and 32 bit as `s32`
//! (left aligned), float as `f32`. DSD blocks (all three of FFmpeg's modes) decode to DSD
//! bytes, which [`Decoder`] converts to float PCM at an eighth of the DSD rate with
//! `rpv-dsd`'s filter, keeping its history across packets as FFmpeg does.

#![forbid(unsafe_code)]

mod dsd;
mod tables;
pub mod wv;

pub use wv::WvDemuxer;

use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use rpv_dsd::{BitOrder, Fir};
use std::collections::VecDeque;
use tables::{EXP2, LOG2};

const HEADER_LEN: usize = 32;
const MAX_TERMS: usize = 16;
/// FFmpeg's bound on samples per block.
pub const MAX_SAMPLES: u32 = 150_000;
/// Channels this decoder assembles from one packet; larger layouts are left to FFmpeg.
pub const MAX_CHANNELS: usize = 32;

const MONO: u32 = 0x4;
const HYBRID: u32 = 0x8;
const JOINT_STEREO: u32 = 0x10;
const HYBRID_BITRATE: u32 = 0x200;
const FLOAT_DATA: u32 = 0x80;
const INITIAL_BLOCK: u32 = 0x800;
const FINAL_BLOCK: u32 = 0x1000;
const FALSE_STEREO: u32 = 0x4000_0000;
const DSD_DATA: u32 = 0x8000_0000;

const FLT_SHIFT_ONES: u8 = 0x01;
const FLT_SHIFT_SAME: u8 = 0x02;
const FLT_SHIFT_SENT: u8 = 0x04;
const FLT_ZERO_SENT: u8 = 0x08;
const FLT_ZERO_SIGN: u8 = 0x10;

/// Sample rates indexed by header bits 23 to 26; index 15 means a metadata rate.
const RATES: [u32; 15] = [
    6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000,
    192000,
];

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("WavPack: {message}"))
}

fn le16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn le32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

/// Decodes WavPack's 8.8 fixed point logarithm back to a linear value.
fn exp2(value: i16) -> i32 {
    let value = i32::from(value);
    let (negative, magnitude) = if value < 0 {
        (true, (value.wrapping_neg() as i16) as i32)
    } else {
        (false, value)
    };
    let mantissa = i32::from(EXP2[(magnitude & 0xff) as usize]) | 0x100;
    let exponent = magnitude >> 8;
    if exponent as u32 > 31 {
        return i32::MIN;
    }
    let result = if exponent > 9 {
        mantissa << (exponent - 9)
    } else {
        mantissa >> (9 - exponent)
    };
    if negative { -result } else { result }
}

/// WavPack's 8.8 fixed point base two logarithm.
fn log2(value: u32) -> i32 {
    match value {
        0 => 0,
        1 => 256,
        _ => {
            let value = value.wrapping_add(value >> 9);
            let bits = 32 - value.leading_zeros() as i32;
            let index = if bits < 9 {
                (value << (9 - bits)) & 0xff
            } else {
                (value >> (bits - 9)) & 0xff
            };
            (bits << 8) + i32::from(LOG2[index as usize])
        }
    }
}

fn level_decay(level: i32) -> i32 {
    level.wrapping_add(0x80) >> 8
}

/// Least significant bit first reader. Reads past the end yield zero bits and leave
/// [`Bits::left`] negative, which the callers check, as FFmpeg's reader does.
#[derive(Clone)]
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn left(&self) -> i64 {
        self.data.len() as i64 * 8 - self.pos as i64
    }

    fn bit(&mut self) -> u32 {
        let at = self.pos;
        self.pos += 1;
        self.data
            .get(at / 8)
            .map_or(0, |&byte| u32::from(byte >> (at % 8)) & 1)
    }

    /// Up to 32 bits, first bit least significant.
    fn read(&mut self, count: u32) -> u32 {
        let mut value = 0u64;
        let mut got = 0;
        while got < count {
            let at = self.pos;
            let offset = (at % 8) as u32;
            let take = (8 - offset).min(count - got);
            let byte = self.data.get(at / 8).copied().unwrap_or(0);
            value |= (u64::from(byte >> offset) & ((1 << take) - 1)) << got;
            got += take;
            self.pos += take as usize;
        }
        value as u32
    }

    /// Counts one bits up to a zero bit (consumed), at most 33.
    fn unary(&mut self) -> u32 {
        let mut count = 0;
        while count < 33 {
            let at = self.pos;
            let offset = (at % 8) as u32;
            let Some(&byte) = self.data.get(at / 8) else {
                // Past the end every bit is zero.
                self.pos += 1;
                return count;
            };
            let ones = (!(u32::from(byte) >> offset))
                .trailing_zeros()
                .min(8 - offset);
            if count + ones >= 33 {
                self.pos += (33 - count) as usize;
                return 33;
            }
            count += ones;
            if ones < 8 - offset {
                self.pos += ones as usize + 1;
                return count;
            }
            self.pos += ones as usize;
        }
        count
    }
}

/// Golomb-like tail: `k + 1` equiprobable values in `log2(k)` or one more bit.
fn tail(bits: &mut Bits, k: u32) -> u32 {
    if k == 0 {
        return 0;
    }
    let p = 31 - k.leading_zeros();
    let e = ((1i64 << (p + 1)) - i64::from(k) - 1) as i32;
    let mut res = bits.read(p) as i32;
    if res >= e {
        res = (res as u32)
            .wrapping_mul(2)
            .wrapping_sub(e as u32)
            .wrapping_add(bits.bit()) as i32;
    }
    res as u32
}

#[derive(Clone, Copy, Default)]
struct Term {
    value: i32,
    delta: i32,
    weight_a: i32,
    weight_b: i32,
    samples_a: [i32; 8],
    samples_b: [i32; 8],
}

#[derive(Clone, Copy, Default)]
struct Entropy {
    median: [i32; 3],
    slow_level: i32,
    error_limit: i32,
    bitrate_acc: u32,
    bitrate_delta: u32,
}

impl Entropy {
    fn med(&self, n: usize) -> i32 {
        (self.median[n] >> 4) + 1
    }

    fn dec(&mut self, n: usize) {
        let divisor = 128 >> n;
        let m = self.median[n] as u32;
        let step = (m.wrapping_add(divisor as u32 - 2) as i32) / divisor;
        self.median[n] = m.wrapping_sub((step as u32).wrapping_mul(2)) as i32;
    }

    fn inc(&mut self, n: usize) {
        let divisor = 128 >> n;
        let m = self.median[n] as u32;
        let step = (m.wrapping_add(divisor as u32) as i32) / divisor;
        self.median[n] = m.wrapping_add((step as u32).wrapping_mul(5)) as i32;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format {
    S16,
    S32,
    F32,
    /// DSD bytes; FFmpeg decodes them into float planes, hence four bytes per sample.
    Dsd,
}

impl Format {
    fn bytes(self) -> i32 {
        match self {
            Self::S16 => 2,
            _ => 4,
        }
    }
}

/// Planar output of one channel.
enum Plane {
    Int(Vec<i32>),
    Float(Vec<f32>),
    Dsd(Vec<u8>),
}

/// Decoded samples of one packet, interleaved in channel (block) order.
#[derive(Clone, Debug, PartialEq)]
pub enum Samples {
    /// 8 to 16 bit material, left aligned in 16 bits.
    S16(Vec<i16>),
    /// 17 to 32 bit material, left aligned in 32 bits.
    S32(Vec<i32>),
    F32(Vec<f32>),
    /// DSD bytes, most significant bit first, one per channel per sample.
    Dsd(Vec<u8>),
}

impl Samples {
    pub fn len(&self) -> usize {
        match self {
            Self::S16(v) => v.len(),
            Self::S32(v) => v.len(),
            Self::F32(v) => v.len(),
            Self::Dsd(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// PCM scaled to `[-1, 1)` exactly as FFmpeg's resampler converts these sample formats;
    /// `None` for DSD, whose conversion needs [`Decoder`]'s filter history.
    pub fn to_f32(&self) -> Option<Vec<f32>> {
        Some(match self {
            Self::S16(v) => v.iter().map(|&s| f32::from(s) / 32768.0).collect(),
            Self::S32(v) => v.iter().map(|&s| s as f32 / 2_147_483_648.0).collect(),
            Self::F32(v) => v.clone(),
            Self::Dsd(_) => return None,
        })
    }
}

/// One decoded packet.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub channels: usize,
    pub sample_rate: u32,
    /// Coded bits per sample (8, 16, 24 or 32).
    pub bits_per_sample: u32,
    /// Channel mask of a multichannel packet, zero when the default layout applies.
    pub channel_mask: u32,
    pub samples: Samples,
}

impl Frame {
    /// Samples per channel.
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }
}

/// Per-packet assembly state: what the first block fixed for the following ones.
struct Assembly {
    samples: u32,
    /// Whether the packet's first block header says DSD (FFmpeg's modulation).
    dsd: bool,
    format: Option<Format>,
    channels: usize,
    channel_mask: u32,
    sample_rate: u32,
    bits_per_sample: u32,
    planes: Vec<Plane>,
}

/// One block's decoding state.
struct Block<'a> {
    samples: u32,
    stereo_in: bool,
    joint: bool,
    hybrid: bool,
    hybrid_bitrate: bool,
    crc: u32,
    terms: Vec<Term>,
    ch: [Entropy; 2],
    zero: bool,
    one: bool,
    zeroes: i32,
    extra_bits: u32,
    and: u32,
    or: u32,
    shift: u32,
    post_shift: u32,
    max_clip: i32,
    min_clip: i32,
    float_flag: u8,
    float_shift: u32,
    float_max_exp: i32,
    extra: Option<(Bits<'a>, u32)>,
}

impl Block<'_> {
    fn update_error_limit(&mut self) -> Result<()> {
        let channels = 1 + usize::from(self.stereo_in);
        let mut br = [0i32; 2];
        let mut sl = [0i32; 2];
        for i in 0..channels {
            let c = &mut self.ch[i];
            c.bitrate_acc = c
                .bitrate_acc
                .checked_add(c.bitrate_delta)
                .ok_or_else(|| invalid("hybrid bitrate overflow"))?;
            br[i] = (c.bitrate_acc >> 16) as i32;
            sl[i] = level_decay(c.slow_level);
        }
        if self.stereo_in && self.hybrid_bitrate {
            let balance = sl[1]
                .wrapping_sub(sl[0])
                .wrapping_add(br[1])
                .wrapping_add(1)
                >> 1;
            if balance > br[0] {
                br[1] = br[0].wrapping_mul(2);
                br[0] = 0;
            } else if balance.wrapping_neg() > br[0] {
                br[0] = br[0].wrapping_mul(2);
                br[1] = 0;
            } else {
                br[1] = br[0].wrapping_add(balance);
                br[0] = br[0].wrapping_sub(balance);
            }
        }
        for i in 0..channels {
            let limit = if self.hybrid_bitrate {
                let level = sl[i].wrapping_sub(br[i]);
                if level > -0x100 {
                    exp2(level.wrapping_add(0x100) as i16)
                } else {
                    0
                }
            } else {
                exp2(br[i] as i16)
            };
            self.ch[i].error_limit = limit;
        }
        Ok(())
    }

    /// One residual of `channel`.
    fn value(&mut self, bits: &mut Bits, channel: usize) -> Result<i32> {
        let truncated = || invalid("block data ends inside a sample");
        if (self.ch[0].median[0] as u32) < 2
            && (self.ch[1].median[0] as u32) < 2
            && !self.zero
            && !self.one
        {
            if self.zeroes != 0 {
                self.zeroes -= 1;
                if self.zeroes != 0 {
                    let c = &mut self.ch[channel];
                    c.slow_level = c.slow_level.wrapping_sub(level_decay(c.slow_level));
                    return Ok(0);
                }
            } else {
                let mut t = bits.unary();
                if t >= 2 {
                    if t >= 32 || bits.left() < i64::from(t) - 1 {
                        return Err(truncated());
                    }
                    t = bits.read(t - 1) | (1 << (t - 1));
                } else if bits.left() < 0 {
                    return Err(truncated());
                }
                self.zeroes = t as i32;
                if self.zeroes != 0 {
                    self.ch[0].median = [0; 3];
                    self.ch[1].median = [0; 3];
                    let c = &mut self.ch[channel];
                    c.slow_level = c.slow_level.wrapping_sub(level_decay(c.slow_level));
                    return Ok(0);
                }
            }
        }

        let t: i32 = if self.zero {
            self.zero = false;
            0
        } else {
            let mut t = bits.unary() as i32;
            if bits.left() < 0 {
                return Err(truncated());
            }
            if t == 16 {
                let t2 = bits.unary();
                if t2 < 2 {
                    if bits.left() < 0 {
                        return Err(truncated());
                    }
                    t += t2 as i32;
                } else {
                    if t2 >= 32 || bits.left() < i64::from(t2) - 1 {
                        return Err(truncated());
                    }
                    t = t.wrapping_add((bits.read(t2 - 1) | (1 << (t2 - 1))) as i32);
                }
            }
            let t = if self.one {
                self.one = t & 1 != 0;
                (t >> 1) + 1
            } else {
                self.one = t & 1 != 0;
                t >> 1
            };
            self.zero = !self.one;
            t
        };

        if self.hybrid && channel == 0 {
            self.update_error_limit()?;
        }

        let c = &mut self.ch[channel];
        let (base, add) = match t {
            0 => {
                let add = c.med(0) - 1;
                c.dec(0);
                (0i32, add)
            }
            1 => {
                let base = c.med(0);
                let add = c.med(1) - 1;
                c.inc(0);
                c.dec(1);
                (base, add)
            }
            2 => {
                let base = c.med(0).wrapping_add(c.med(1));
                let add = c.med(2) - 1;
                c.inc(0);
                c.inc(1);
                c.dec(2);
                (base, add)
            }
            _ => {
                let base = (c.med(0) as u32)
                    .wrapping_add(c.med(1) as u32)
                    .wrapping_add((c.med(2) as u32).wrapping_mul((t as u32).wrapping_sub(2)))
                    as i32;
                let add = c.med(2) - 1;
                c.inc(0);
                c.inc(1);
                c.inc(2);
                (base, add)
            }
        };
        let value = if c.error_limit == 0 {
            let value = (base as u32).wrapping_add(tail(bits, add as u32)) as i32;
            if bits.left() <= 0 {
                return Err(truncated());
            }
            value
        } else {
            let (mut base, mut add) = (base, add);
            let mid = |base: i32, add: i32| {
                ((base as u32)
                    .wrapping_mul(2)
                    .wrapping_add(add as u32)
                    .wrapping_add(1)
                    >> 1) as i32
            };
            let mut middle = mid(base, add);
            while add > c.error_limit {
                if bits.left() <= 0 {
                    return Err(truncated());
                }
                if bits.bit() != 0 {
                    add =
                        (add as u32).wrapping_sub((middle as u32).wrapping_sub(base as u32)) as i32;
                    base = middle;
                } else {
                    add = (middle as u32).wrapping_sub(base as u32).wrapping_sub(1) as i32;
                }
                middle = mid(base, add);
            }
            middle
        };
        let negative = bits.bit() != 0;
        if self.hybrid_bitrate {
            c.slow_level = c
                .slow_level
                .wrapping_add(log2(value as u32))
                .wrapping_sub(level_decay(c.slow_level));
        }
        Ok(if negative { !value } else { value })
    }

    fn int_sample(&mut self, crc: &mut u32, value: i32) -> i32 {
        let mut s = value as u32;
        if self.extra_bits != 0 {
            s = s.wrapping_shl(self.extra_bits);
            if let Some((extra, _)) = &mut self.extra
                && extra.left() >= i64::from(self.extra_bits)
            {
                s |= extra.read(self.extra_bits);
                *crc = crc
                    .wrapping_mul(9)
                    .wrapping_add((s & 0xffff).wrapping_mul(3))
                    .wrapping_add(s >> 16);
            }
        }
        let bit = (s & self.and) | self.or;
        let mut out = (s.wrapping_add(bit) << self.shift).wrapping_sub(bit);
        if self.hybrid {
            out = (out as i32).clamp(self.min_clip, self.max_clip) as u32;
        }
        (out << self.post_shift) as i32
    }

    fn float_sample(&mut self, crc: &mut u32, value: i32) -> f32 {
        let flag = self.float_flag;
        let mut extra = self.extra.as_mut().map(|(bits, _)| bits);
        if let Some(extra) = &extra
            && extra.left() + 8 * 64 < 33
        {
            return 0.0;
        }
        let (sign, exp, mantissa): (u32, i32, u32);
        if value != 0 {
            let mut s = (value as u32).wrapping_mul(1u32 << self.float_shift) as i32;
            let negative = s < 0;
            if negative {
                s = (s as u32).wrapping_neg() as i32;
            }
            let mut e = self.float_max_exp;
            if s as u32 >= 0x100_0000 {
                s = match &mut extra {
                    Some(extra) => {
                        if extra.bit() != 0 {
                            extra.read(23) as i32
                        } else {
                            0
                        }
                    }
                    None => 0,
                };
                e = 255;
            } else if e != 0 {
                let mut shift = 23 - (31 - (s as u32).leading_zeros() as i32);
                e = self.float_max_exp;
                if e <= shift {
                    e -= 1;
                    shift = e;
                }
                e -= shift;
                if shift != 0 {
                    s = ((s as u32) << shift) as i32;
                    let ones = flag & FLT_SHIFT_ONES != 0
                        || (flag & FLT_SHIFT_SAME != 0
                            && extra.as_mut().is_some_and(|x| x.bit() != 0));
                    if ones {
                        s |= ((1u32 << shift) - 1) as i32;
                    } else if flag & FLT_SHIFT_SENT != 0
                        && let Some(extra) = &mut extra
                    {
                        s |= extra.read(shift as u32) as i32;
                    }
                }
            } else {
                e = self.float_max_exp;
            }
            sign = u32::from(negative);
            exp = e;
            mantissa = (s & 0x7f_ffff) as u32;
        } else {
            let (mut s, mut e, mut negative) = (0u32, 0i32, 0u32);
            if flag & FLT_ZERO_SENT != 0
                && let Some(extra) = &mut extra
            {
                if extra.bit() != 0 {
                    s = extra.read(23);
                    if self.float_max_exp >= 25 {
                        e = extra.read(8) as i32;
                    }
                    negative = extra.bit();
                } else if flag & FLT_ZERO_SIGN != 0 {
                    negative = extra.bit();
                }
            }
            sign = negative;
            exp = e;
            mantissa = s;
        }
        *crc = crc
            .wrapping_mul(27)
            .wrapping_add(mantissa.wrapping_mul(9))
            .wrapping_add((exp as u32).wrapping_mul(3))
            .wrapping_add(sign);
        f32::from_bits((sign << 31) | ((exp as u32) << 23) | mantissa)
    }

    fn check(&self, crc: u32, crc_extra: u32) -> Result<()> {
        if crc != self.crc {
            return Err(invalid("block checksum mismatch"));
        }
        if let Some((_, expected)) = &self.extra
            && crc_extra != *expected
        {
            return Err(invalid("extra bits checksum mismatch"));
        }
        Ok(())
    }

    fn weighted(format: Format, weight: i32, sample: i32) -> i32 {
        if format == Format::S16 {
            ((weight as u32)
                .wrapping_mul(sample as u32)
                .wrapping_add(512) as i32)
                >> 10
        } else {
            ((i64::from(weight) * i64::from(sample) + 512) >> 10) as i32
        }
    }

    fn add(format: Format, value: i32, weight: i32, sample: i32) -> i32 {
        if format == Format::S16 {
            value.wrapping_add(Self::weighted(format, weight, sample))
        } else {
            (i64::from(value) + ((i64::from(weight) * i64::from(sample) + 512) >> 10)) as i32
        }
    }

    fn update_clipped(weight: &mut i32, delta: i32, sample: i32, input: i32) {
        if sample != 0 && input != 0 {
            if (sample ^ input) < 0 {
                *weight = weight.wrapping_sub(delta).max(-1024);
            } else {
                *weight = weight.wrapping_add(delta).min(1024);
            }
        }
    }

    fn sign_step(a: i32, b: i32, delta: i32) -> i32 {
        (((a ^ b) >> 30) & 2).wrapping_sub(1).wrapping_mul(delta)
    }

    fn unpack_stereo(&mut self, mut bits: Bits, format: Format) -> Result<(Plane, Plane)> {
        let n = self.samples as usize;
        let (mut left_int, mut right_int, mut left_float, mut right_float) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        if format == Format::F32 {
            left_float.reserve(n);
            right_float.reserve(n);
        } else {
            left_int.reserve(n);
            right_int.reserve(n);
        }
        let mut crc = 0xffff_ffffu32;
        let mut crc_extra = 0xffff_ffffu32;
        let mut pos = 0usize;
        self.one = false;
        self.zero = false;
        self.zeroes = 0;
        for _ in 0..n {
            let mut l = self.value(&mut bits, 0)?;
            let mut r = self.value(&mut bits, 1)?;
            for term in &mut self.terms {
                let t = term.value;
                if t > 0 {
                    let (a, b, j);
                    if t > 8 {
                        if t & 1 != 0 {
                            a = (term.samples_a[0] as u32)
                                .wrapping_mul(2)
                                .wrapping_sub(term.samples_a[1] as u32)
                                as i32;
                            b = (term.samples_b[0] as u32)
                                .wrapping_mul(2)
                                .wrapping_sub(term.samples_b[1] as u32)
                                as i32;
                        } else {
                            a = ((term.samples_a[0] as u32)
                                .wrapping_mul(3)
                                .wrapping_sub(term.samples_a[1] as u32)
                                as i32)
                                >> 1;
                            b = ((term.samples_b[0] as u32)
                                .wrapping_mul(3)
                                .wrapping_sub(term.samples_b[1] as u32)
                                as i32)
                                >> 1;
                        }
                        term.samples_a[1] = term.samples_a[0];
                        term.samples_b[1] = term.samples_b[0];
                        j = 0;
                    } else {
                        a = term.samples_a[pos];
                        b = term.samples_b[pos];
                        j = (pos + t as usize) & 7;
                    }
                    let l2 = Self::add(format, l, term.weight_a, a);
                    let r2 = Self::add(format, r, term.weight_b, b);
                    if a != 0 && l != 0 {
                        term.weight_a = term
                            .weight_a
                            .wrapping_sub(Self::sign_step(l, a, term.delta));
                    }
                    if b != 0 && r != 0 {
                        term.weight_b = term
                            .weight_b
                            .wrapping_sub(Self::sign_step(r, b, term.delta));
                    }
                    l = l2;
                    r = r2;
                    term.samples_a[j] = l;
                    term.samples_b[j] = r;
                } else if t == -1 {
                    let l2 = Self::add(format, l, term.weight_a, term.samples_a[0]);
                    Self::update_clipped(&mut term.weight_a, term.delta, term.samples_a[0], l);
                    l = l2;
                    let r2 = Self::add(format, r, term.weight_b, l2);
                    Self::update_clipped(&mut term.weight_b, term.delta, l2, r);
                    r = r2;
                    term.samples_a[0] = r;
                } else {
                    let mut r2 = Self::add(format, r, term.weight_b, term.samples_b[0]);
                    Self::update_clipped(&mut term.weight_b, term.delta, term.samples_b[0], r);
                    r = r2;
                    if t == -3 {
                        r2 = term.samples_a[0];
                        term.samples_a[0] = r;
                    }
                    let l2 = Self::add(format, l, term.weight_a, r2);
                    Self::update_clipped(&mut term.weight_a, term.delta, r2, l);
                    l = l2;
                    term.samples_b[0] = l;
                }
            }
            if format == Format::S16 && i64::from(l).abs() + i64::from(r).abs() > 1 << 19 {
                return Err(invalid("sample too large"));
            }
            pos = (pos + 1) & 7;
            if self.joint {
                r = r.wrapping_sub(l >> 1);
                l = l.wrapping_add(r);
            }
            crc = crc
                .wrapping_mul(3)
                .wrapping_add(l as u32)
                .wrapping_mul(3)
                .wrapping_add(r as u32);
            if format == Format::F32 {
                let left = self.float_sample(&mut crc_extra, l);
                let right = self.float_sample(&mut crc_extra, r);
                left_float.push(left);
                right_float.push(right);
            } else {
                let left = self.int_sample(&mut crc_extra, l);
                let right = self.int_sample(&mut crc_extra, r);
                left_int.push(left);
                right_int.push(right);
            }
        }
        self.check(crc, crc_extra)?;
        Ok(if format == Format::F32 {
            (Plane::Float(left_float), Plane::Float(right_float))
        } else {
            (Plane::Int(left_int), Plane::Int(right_int))
        })
    }

    fn unpack_mono(&mut self, mut bits: Bits, format: Format) -> Result<Plane> {
        let n = self.samples as usize;
        let (mut ints, mut floats) = (Vec::new(), Vec::new());
        if format == Format::F32 {
            floats.reserve(n);
        } else {
            ints.reserve(n);
        }
        let mut crc = 0xffff_ffffu32;
        let mut crc_extra = 0xffff_ffffu32;
        let mut pos = 0usize;
        self.one = false;
        self.zero = false;
        self.zeroes = 0;
        for _ in 0..n {
            let mut t_value = self.value(&mut bits, 0)?;
            // Without terms the output is zero, as in FFmpeg.
            let mut s = 0i32;
            for term in &mut self.terms {
                let t = term.value;
                let (a, j);
                if t > 8 {
                    a = if t & 1 != 0 {
                        (term.samples_a[0] as u32)
                            .wrapping_mul(2)
                            .wrapping_sub(term.samples_a[1] as u32) as i32
                    } else {
                        ((term.samples_a[0] as u32)
                            .wrapping_mul(3)
                            .wrapping_sub(term.samples_a[1] as u32) as i32)
                            >> 1
                    };
                    term.samples_a[1] = term.samples_a[0];
                    j = 0;
                } else {
                    a = term.samples_a[pos];
                    j = (pos as i32).wrapping_add(t) as usize & 7;
                }
                s = Self::add(format, t_value, term.weight_a, a);
                if a != 0 && t_value != 0 {
                    term.weight_a = term
                        .weight_a
                        .wrapping_sub(Self::sign_step(t_value, a, term.delta));
                }
                t_value = s;
                term.samples_a[j] = s;
            }
            pos = (pos + 1) & 7;
            crc = crc.wrapping_mul(3).wrapping_add(s as u32);
            if format == Format::F32 {
                let sample = self.float_sample(&mut crc_extra, s);
                floats.push(sample);
            } else {
                let sample = self.int_sample(&mut crc_extra, s);
                ints.push(sample);
            }
        }
        self.check(crc, crc_extra)?;
        Ok(if format == Format::F32 {
            Plane::Float(floats)
        } else {
            Plane::Int(ints)
        })
    }
}

/// Little cursor over one metadata sub-block; reads past its end yield zero.
struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn byte(&mut self) -> u8 {
        let value = self.data.get(self.at).copied().unwrap_or(0);
        self.at += 1;
        value
    }

    fn le16(&mut self) -> u16 {
        u16::from(self.byte()) | (u16::from(self.byte()) << 8)
    }
}

fn decode_block(assembly: &mut Assembly, body: &[u8]) -> Result<()> {
    if body.len() < 12 {
        return Err(invalid("block shorter than its header"));
    }
    let samples = le32(body, 0);
    if samples != assembly.samples {
        return Err(invalid("blocks of one packet disagree on their length"));
    }
    let flags = le32(body, 4);
    let format = if flags & DSD_DATA != 0 {
        Format::Dsd
    } else if flags & FLOAT_DATA != 0 {
        Format::F32
    } else if flags & 3 <= 1 {
        Format::S16
    } else {
        Format::S32
    };
    if let Some(first) = assembly.format
        && first != format
    {
        return Err(invalid(
            "blocks of one packet disagree on their sample format",
        ));
    }
    let orig_bits = ((flags & 3) + 1) * 8;
    let multiblock = flags & (INITIAL_BLOCK | FINAL_BLOCK) != INITIAL_BLOCK | FINAL_BLOCK;
    let stereo = flags & MONO == 0;
    let post_shift = format.bytes() * 8 - orig_bits as i32 + ((flags >> 13) & 0x1f) as i32;
    if !(0..=31).contains(&post_shift) {
        return Err(invalid("invalid sample shift"));
    }
    let mut block = Block {
        samples,
        stereo_in: flags & FALSE_STEREO == 0 && stereo,
        joint: flags & JOINT_STEREO != 0,
        hybrid: flags & HYBRID != 0,
        hybrid_bitrate: flags & HYBRID_BITRATE != 0,
        crc: le32(body, 8),
        terms: Vec::new(),
        ch: [Entropy::default(); 2],
        zero: false,
        one: false,
        zeroes: 0,
        extra_bits: 0,
        and: 0,
        or: 0,
        shift: 0,
        post_shift: post_shift as u32,
        max_clip: ((1i64 << (orig_bits - 1)) - 1) as i32,
        min_clip: (-1i64 << (orig_bits - 1)) as i32,
        float_flag: 0,
        float_shift: 0,
        float_max_exp: 0,
        extra: None,
    };
    let (mut got_terms, mut got_weights, mut got_samples, mut got_entropy) =
        (false, false, false, false);
    let (mut got_hybrid, mut got_float) = (false, false);
    let mut data = None;
    let mut dsd_data: Option<(u8, &[u8])> = None;
    let mut rate_x = 1u64;
    let mut chan = 0usize;
    let mut chmask = 0u32;
    let mut sample_rate = 0u32;

    let mut at = 12;
    while at < body.len() {
        let id = body[at];
        at += 1;
        let Some(&low) = body.get(at) else { break };
        at += 1;
        let mut size = usize::from(low);
        if id & 0x80 != 0 {
            let Some(high) = body.get(at..at + 2) else {
                return Err(invalid("metadata header out of bounds"));
            };
            size |= usize::from(le16(high, 0)) << 8;
            at += 2;
        }
        size <<= 1;
        let padded = size;
        if id & 0x40 != 0 {
            if size == 0 {
                break;
            }
            size -= 1;
        }
        if body.len() - at < padded {
            break;
        }
        let payload = &body[at..at + size];
        let mut cursor = Cursor {
            data: payload,
            at: 0,
        };
        match id & 0x3f {
            0x2 => {
                if size > MAX_TERMS {
                    return Err(invalid("too many decorrelation terms"));
                }
                block.terms = vec![Term::default(); size];
                for (i, &value) in payload.iter().enumerate() {
                    let term = &mut block.terms[size - i - 1];
                    term.value = i32::from(value & 0x1f) - 5;
                    term.delta = i32::from(value >> 5);
                }
                got_terms = true;
            }
            0x3 => {
                if !got_terms {
                    return Err(invalid("decorrelation weights before terms"));
                }
                let weights = size >> usize::from(block.stereo_in);
                if weights > block.terms.len() {
                    return Err(invalid("too many decorrelation weights"));
                }
                let restore = |byte: u8| {
                    let mut weight = i32::from(byte as i8) * 8;
                    if weight > 0 {
                        weight += (weight + 64) >> 7;
                    }
                    weight
                };
                let count = block.terms.len();
                for i in 0..weights {
                    let term = &mut block.terms[count - i - 1];
                    term.weight_a = restore(cursor.byte());
                    if block.stereo_in {
                        term.weight_b = restore(cursor.byte());
                    }
                }
                got_weights = true;
            }
            0x4 => {
                if !got_terms {
                    return Err(invalid("decorrelation samples before terms"));
                }
                let mut consumed = 0usize;
                let stereo_in = block.stereo_in;
                for term in block.terms.iter_mut().rev() {
                    if consumed >= size {
                        break;
                    }
                    let mut read = || exp2(cursor.le16() as i16);
                    if term.value > 8 {
                        term.samples_a[0] = read();
                        term.samples_a[1] = read();
                        if stereo_in {
                            term.samples_b[0] = read();
                            term.samples_b[1] = read();
                            consumed += 4;
                        }
                        consumed += 4;
                    } else if term.value < 0 {
                        term.samples_a[0] = read();
                        term.samples_b[0] = read();
                        consumed += 4;
                    } else {
                        for j in 0..term.value as usize {
                            term.samples_a[j] = read();
                            if stereo_in {
                                term.samples_b[j] = read();
                            }
                        }
                        consumed += term.value as usize * 2 * (usize::from(stereo_in) + 1);
                    }
                }
                got_samples = true;
            }
            0x5 => {
                let channels = usize::from(block.stereo_in) + 1;
                if size != 6 * channels {
                    return Err(invalid("entropy variables of the wrong size"));
                }
                for ch in &mut block.ch[..channels] {
                    for median in &mut ch.median {
                        *median = exp2(cursor.le16() as i16);
                    }
                }
                got_entropy = true;
            }
            0x6 => {
                let channels = usize::from(block.stereo_in) + 1;
                let mut left = size as i64;
                if block.hybrid_bitrate {
                    for ch in &mut block.ch[..channels] {
                        ch.slow_level = exp2(cursor.le16() as i16);
                        left -= 2;
                    }
                }
                for ch in &mut block.ch[..channels] {
                    ch.bitrate_acc = u32::from(cursor.le16()) << 16;
                    left -= 2;
                }
                for ch in &mut block.ch[..channels] {
                    ch.bitrate_delta = if left > 0 {
                        exp2(cursor.le16() as i16) as u32
                    } else {
                        0
                    };
                }
                got_hybrid = true;
            }
            0x8 => {
                if size != 4 || payload[1] > 31 {
                    return Err(invalid("invalid float information"));
                }
                block.float_flag = payload[0];
                block.float_shift = u32::from(payload[1]);
                block.float_max_exp = i32::from(payload[2]);
                got_float = true;
            }
            0x9 => {
                if size != 4 || payload[0] > 30 {
                    return Err(invalid("invalid integer information"));
                }
                block.extra_bits = u32::from(payload[0]);
                if payload[1] != 0 {
                    block.shift = u32::from(payload[1]);
                }
                if payload[2] != 0 {
                    block.and = 1;
                    block.or = 1;
                    block.shift = u32::from(payload[2]);
                }
                if payload[3] != 0 {
                    block.and = 1;
                    block.shift = u32::from(payload[3]);
                }
                if block.shift > 31 {
                    return Err(invalid("invalid integer shift"));
                }
                // Lossy 32 bit audio clips as 24 bit, like the reference decoder.
                if block.hybrid && format.bytes() == 4 && block.post_shift < 8 && block.shift > 8 {
                    block.post_shift += 8;
                    block.shift -= 8;
                    block.max_clip >>= 8;
                    block.min_clip >>= 8;
                }
            }
            0xa => data = Some(Bits::new(payload)),
            0xc => {
                if size <= 4 {
                    return Err(invalid("extra bits too short"));
                }
                let mut bits = Bits::new(payload);
                let crc = bits.read(32);
                block.extra = Some((bits, crc));
            }
            0xd => {
                if size <= 1 {
                    return Err(invalid("insufficient channel information"));
                }
                chan = usize::from(payload[0]);
                let wide = |p: &[u8], n: usize| {
                    p.iter()
                        .take(n)
                        .enumerate()
                        .fold(0u32, |mask, (i, &b)| mask | u32::from(b) << (8 * i))
                };
                match size - 2 {
                    n @ 0..=3 => chmask = wide(&payload[1..], n + 1),
                    n @ (4 | 5) => {
                        chan |= usize::from(payload[2] & 0xf) << 8;
                        chan += 1;
                        chmask = wide(&payload[3..], n - 1);
                    }
                    _ => (),
                }
            }
            // FFmpeg skips a DSD block too short for its rate and mode bytes.
            0xe if size >= 2 => {
                if payload[0] > 30 {
                    return Err(invalid("invalid DSD rate multiplier"));
                }
                rate_x = 1 << payload[0];
                let mode = payload[1];
                if ![0, 1, 3].contains(&mode) {
                    return Err(invalid("invalid DSD encoding mode"));
                }
                dsd_data = Some((mode, &payload[2..]));
            }
            0x27 => {
                if size != 3 {
                    return Err(invalid("invalid custom sample rate"));
                }
                sample_rate = u32::from(payload[0])
                    | u32::from(payload[1]) << 8
                    | u32::from(payload[2]) << 16;
            }
            _ => (),
        }
        at += padded;
    }

    if data.is_some() {
        if !(got_terms && got_weights && got_samples && got_entropy) {
            return Err(invalid("decorrelation or entropy information missing"));
        }
        if block.hybrid && !got_hybrid {
            return Err(invalid("hybrid configuration missing"));
        }
        if matches!(format, Format::F32 | Format::Dsd) && !got_float {
            return Err(invalid("float information missing"));
        }
        if !matches!(format, Format::F32 | Format::Dsd)
            && let Some((extra, _)) = &block.extra
        {
            let wanted =
                (i64::from(samples) * i64::from(block.extra_bits)) << u32::from(block.stereo_in);
            if extra.left() < wanted {
                block.extra = None;
            }
        }
    }
    if data.is_none() && dsd_data.is_none() {
        return Err(invalid("packed samples not found"));
    }
    if (data.is_some() && assembly.dsd) || (dsd_data.is_some() && !assembly.dsd) {
        return Err(invalid("PCM and DSD blocks mixed in a packet"));
    }

    if assembly.format.is_none() {
        let index = (flags >> 23) & 0xf;
        let rate = if index == 0xf {
            if sample_rate == 0 {
                return Err(invalid("custom sample rate missing"));
            }
            sample_rate
        } else {
            RATES[index as usize]
        };
        if u64::from(rate) * rate_x > i32::MAX as u64 {
            return Err(invalid("sample rate out of range"));
        }
        let rate = rate * rate_x as u32;
        let channels = if multiblock {
            if chmask != 0 {
                let count = chmask.count_ones() as usize;
                if chan != 0 && count != chan {
                    return Err(invalid("channel mask does not match the channel count"));
                }
                count
            } else {
                chan
            }
        } else {
            usize::from(stereo) + 1
        };
        if channels > MAX_CHANNELS {
            return Err(Error::Unsupported(format!("{channels} channel WavPack")));
        }
        assembly.format = Some(format);
        assembly.channels = channels;
        assembly.channel_mask = if multiblock { chmask } else { 0 };
        assembly.sample_rate = rate;
        assembly.bits_per_sample = orig_bits;
    }

    let offset = assembly.planes.len();
    if offset + usize::from(stereo) >= assembly.channels {
        if offset == 0 {
            return Err(invalid("more channels coded than declared"));
        }
        // FFmpeg ignores surplus blocks after the first.
        return Ok(());
    }
    if let Some((mode, payload)) = dsd_data {
        let (left, right, checksum) =
            dsd::unpack(mode, payload, samples as usize, block.stereo_in)?;
        block.check(checksum, 0)?;
        let right = right.unwrap_or_else(|| left.clone());
        assembly.planes.push(Plane::Dsd(left));
        if stereo {
            assembly.planes.push(Plane::Dsd(right));
        }
        return Ok(());
    }
    let Some(bits) = data else {
        return Err(invalid("packed samples not found"));
    };
    if block.stereo_in {
        let (left, right) = block.unpack_stereo(bits, format)?;
        assembly.planes.push(left);
        assembly.planes.push(right);
    } else {
        let plane = block.unpack_mono(bits, format)?;
        if stereo {
            let copy = match &plane {
                Plane::Int(v) => Plane::Int(v.clone()),
                Plane::Float(v) => Plane::Float(v.clone()),
                Plane::Dsd(v) => Plane::Dsd(v.clone()),
            };
            assembly.planes.push(plane);
            assembly.planes.push(copy);
        } else {
            assembly.planes.push(plane);
        }
    }
    Ok(())
}

/// Decodes one packet (all blocks of one sample range) without any decoder state: WavPack
/// blocks are independent.
pub fn decode_packet(data: &[u8]) -> Result<Frame> {
    if data.len() <= HEADER_LEN {
        return Err(invalid("packet shorter than a block header"));
    }
    let samples = le32(data, 20);
    if samples == 0 || samples > MAX_SAMPLES {
        return Err(invalid("invalid number of samples"));
    }
    let mut assembly = Assembly {
        samples,
        dsd: le32(data, 24) & DSD_DATA != 0,
        format: None,
        channels: 0,
        channel_mask: 0,
        sample_rate: 0,
        bits_per_sample: 0,
        planes: Vec::new(),
    };
    let mut rest = data;
    while rest.len() > HEADER_LEN {
        if &rest[..4] != b"wvpk" {
            return Err(invalid("missing block signature"));
        }
        let size = i64::from(le32(rest, 4)) - 12;
        let body_end = 20 + size;
        if size <= 0 || body_end > rest.len() as i64 {
            return Err(invalid("block size out of bounds"));
        }
        decode_block(&mut assembly, &rest[20..body_end as usize])?;
        rest = &rest[body_end as usize..];
    }
    if assembly.planes.len() != assembly.channels {
        return Err(invalid("not enough channels coded in a packet"));
    }
    let frames = samples as usize;
    let channels = assembly.channels;
    let format = assembly.format.unwrap_or(Format::S16);
    let samples = match format {
        Format::F32 => {
            let mut out = vec![0f32; frames * channels];
            for (c, plane) in assembly.planes.iter().enumerate() {
                if let Plane::Float(v) = plane {
                    for (i, &s) in v.iter().enumerate() {
                        out[i * channels + c] = s;
                    }
                }
            }
            Samples::F32(out)
        }
        Format::Dsd => {
            let mut out = vec![0u8; frames * channels];
            for (c, plane) in assembly.planes.iter().enumerate() {
                if let Plane::Dsd(v) = plane {
                    for (i, &s) in v.iter().enumerate() {
                        out[i * channels + c] = s;
                    }
                }
            }
            Samples::Dsd(out)
        }
        Format::S16 | Format::S32 => {
            let mut out = vec![0i32; frames * channels];
            for (c, plane) in assembly.planes.iter().enumerate() {
                if let Plane::Int(v) = plane {
                    for (i, &s) in v.iter().enumerate() {
                        out[i * channels + c] = s;
                    }
                }
            }
            if format == Format::S16 {
                Samples::S16(out.into_iter().map(|s| s as i16).collect())
            } else {
                Samples::S32(out)
            }
        }
    };
    Ok(Frame {
        channels,
        sample_rate: assembly.sample_rate,
        bits_per_sample: assembly.bits_per_sample,
        channel_mask: assembly.channel_mask,
        samples,
    })
}

/// DSD conversion state: FFmpeg keeps it while the channel count, layout and rate stay.
struct DsdState {
    channels: usize,
    channel_mask: u32,
    sample_rate: u32,
    filters: Vec<Fir>,
}

/// Streaming WavPack decoder; one [`AudioFrame`] per packet.
pub struct Decoder {
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
    dsd: Option<DsdState>,
}

impl Decoder {
    /// Accepts any `wavpack` stream; PCM and DSD are told apart per packet.
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        if stream.codec != Codec::Other("wavpack".into()) {
            return Err(Error::Unsupported(format!(
                "codec {:?} is not WavPack",
                stream.codec
            )));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(invalid("invalid time base"));
        }
        Ok(Self {
            time_base: stream.time_base,
            next_pts: None,
            pending: VecDeque::new(),
            dsd: None,
        })
    }

    /// Decodes one packet without touching the DSD filter history (DSD stays as bytes).
    pub fn decode_packet(&self, data: &[u8]) -> Result<Frame> {
        decode_packet(data)
    }

    /// Decodes one packet to interleaved float samples, converting DSD with the filter
    /// history of the previous DSD packets.
    pub fn decode_f32(&mut self, data: &[u8]) -> Result<(Frame, Vec<f32>)> {
        let frame = decode_packet(data)?;
        let Samples::Dsd(bytes) = &frame.samples else {
            self.dsd = None;
            let samples = frame.samples.to_f32().unwrap_or_default();
            return Ok((frame, samples));
        };
        let channels = frame.channels;
        if !self.dsd.as_ref().is_some_and(|state| {
            state.channels == channels
                && state.channel_mask == frame.channel_mask
                && state.sample_rate == frame.sample_rate
        }) {
            self.dsd = Some(DsdState {
                channels,
                channel_mask: frame.channel_mask,
                sample_rate: frame.sample_rate,
                filters: vec![Fir::filled(0x69); channels],
            });
        }
        let state = self.dsd.as_mut().unwrap();
        let mut samples = vec![0f32; bytes.len()];
        for (c, filter) in state.filters.iter_mut().enumerate() {
            filter.translate(
                BitOrder::Msbf,
                &bytes[c..],
                channels,
                &mut samples[c..],
                channels,
            );
        }
        Ok((frame, samples))
    }

    fn duration(&self, frames: usize, rate: u32) -> i64 {
        let numerator = frames as i128 * i128::from(self.time_base.den);
        let denominator = i128::from(rate) * i128::from(self.time_base.num);
        (numerator / denominator.max(1)) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let (frame, samples) = self.decode_f32(&packet.data)?;
        let pts = packet.pts.or(self.next_pts).unwrap_or(0);
        self.next_pts = Some(pts.saturating_add(self.duration(frame.frames(), frame.sample_rate)));
        self.pending.push_back(AudioFrame {
            pts,
            sample_rate: frame.sample_rate,
            channels: frame.channels as u16,
            samples,
        });
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    /// Also drops the DSD filter history, as FFmpeg's flush does.
    fn flush(&mut self) {
        self.pending.clear();
        self.next_pts = None;
        self.dsd = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_follow_their_formulas() {
        for i in 0..256 {
            let x = i as f64 / 256.0;
            assert_eq!(
                EXP2[i],
                ((x.exp2() - 1.0) * 256.0).round() as u8,
                "exp2 {i}"
            );
            assert_eq!(
                LOG2[i],
                ((1.0 + x).log2() * 256.0).round() as u8,
                "log2 {i}"
            );
        }
    }

    #[test]
    fn exp2_and_log2_edges() {
        assert_eq!(exp2(0), 0);
        assert_eq!(exp2(256 * 9), 256);
        assert_eq!(exp2(-256 * 9), -256);
        assert_eq!(exp2(i16::MIN), i32::MIN);
        assert_eq!(exp2(32 << 8), i32::MIN);
        assert_eq!(log2(0), 0);
        assert_eq!(log2(1), 256);
        // The pre-scaling wraps, as in the reference.
        assert_eq!(log2(u32::MAX), (23 << 8) + 0xff);
    }

    #[test]
    fn unary_stops_at_33() {
        let ones = [0xffu8; 8];
        let mut bits = Bits::new(&ones);
        assert_eq!(bits.unary(), 33);
        assert_eq!(bits.pos, 33);
        let mut bits = Bits::new(&[0b0000_0111, 0]);
        assert_eq!(bits.unary(), 3);
        assert_eq!(bits.pos, 4);
        let mut bits = Bits::new(&[0xff, 0b01]);
        assert_eq!(bits.unary(), 9);
        assert_eq!(bits.pos, 10);
    }
}
