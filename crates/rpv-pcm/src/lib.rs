//! PCM decoder for the sample formats the containers expose.
//!
//! Matroska writes `A_PCM/INT/LIT`, `A_PCM/INT/BIG` and `A_PCM/FLOAT/IEEE`; MP4 and QuickTime
//! use `sowt`, `twos`, `in24`, `in32`, `fl32`, `fl64` and the flagged `lpcm` sample entry; Blu-ray
//! transports `pcm_bluray` in MPEG-TS and DVD `pcm_dvd` in MPEG-PS; WAVE-based containers add
//! G.711 A-law and µ-law and 64 bit integers. This crate turns every one of those byte layouts into the
//! signed integer (or floating point) samples the rest of the player uses.
//!
//! [`AudioFrame`] carries `f32` in `-1.0..=1.0`, as required by `rpv-core`. The native API
//! ([`Decoder::decode_packet`]) keeps the samples in their source depth so callers that need bit
//! exact integer output (the oracle tests and the future audio path) do not lose the low bits of
//! 24 or 32 bit material.
//!
//! Integer samples are right aligned in `i32`: a 24 bit sample occupies the low 24 bits and its
//! sign is extended, never left shifted. Blu-ray 24 bit frames are stored the same way even
//! though FFmpeg's `s32` output keeps them left aligned.

#![forbid(unsafe_code)]

use rpv_core::StreamInfo as CoreStreamInfo;
use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result};
use std::collections::VecDeque;

mod wav;
pub use wav::{WavDemuxer, is_aiff, is_wav};

/// One of the PCM sample layouts understood by the containers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    U8,
    S8,
    U16Le,
    U16Be,
    S16Le,
    S16Be,
    U24Le,
    U24Be,
    S24Le,
    S24Be,
    U32Le,
    U32Be,
    S32Le,
    S32Be,
    F32Le,
    F32Be,
    F64Le,
    F64Be,
    /// 64 bit integers. The native API returns them as `f32` (no consumer needs 64 bit integers).
    S64Le,
    S64Be,
    /// G.711 A-law and µ-law: one byte per sample, expanded to 16 bit linear.
    ALaw,
    MuLaw,
    /// DVD LPCM: a three byte header in every packet selects 16/20/24 bit big-endian samples.
    Dvd,
    /// Blu-ray LPCM: a four byte header in every packet selects 16/24 bit big-endian samples.
    BluRay,
}

impl SampleFormat {
    /// Resolves the format from the codec name the demuxer published.
    ///
    /// `Codec::Pcm` is the historical alias for signed 16 bit little endian.
    pub fn from_codec(codec: &Codec) -> Result<Self> {
        let other = |name: &str| match name {
            "pcm_u8" => Some(Self::U8),
            "pcm_s8" => Some(Self::S8),
            "pcm_u16le" => Some(Self::U16Le),
            "pcm_u16be" => Some(Self::U16Be),
            "pcm_s16le" => Some(Self::S16Le),
            "pcm_s16be" => Some(Self::S16Be),
            "pcm_u24le" => Some(Self::U24Le),
            "pcm_u24be" => Some(Self::U24Be),
            "pcm_s24le" => Some(Self::S24Le),
            "pcm_s24be" => Some(Self::S24Be),
            "pcm_u32le" => Some(Self::U32Le),
            "pcm_u32be" => Some(Self::U32Be),
            "pcm_s32le" => Some(Self::S32Le),
            "pcm_s32be" => Some(Self::S32Be),
            "pcm_f32le" => Some(Self::F32Le),
            "pcm_f32be" => Some(Self::F32Be),
            "pcm_f64le" => Some(Self::F64Le),
            "pcm_f64be" => Some(Self::F64Be),
            "pcm_s64le" => Some(Self::S64Le),
            "pcm_s64be" => Some(Self::S64Be),
            "pcm_alaw" => Some(Self::ALaw),
            "pcm_mulaw" => Some(Self::MuLaw),
            "pcm_dvd" => Some(Self::Dvd),
            "pcm_bluray" => Some(Self::BluRay),
            _ => None,
        };
        match codec {
            Codec::Pcm => Ok(Self::S16Le),
            Codec::Other(name) => {
                other(name).ok_or_else(|| Error::Unsupported(format!("PCM sample format {name}")))
            }
            other => Err(Error::Unsupported(format!("codec {other:?} is not PCM"))),
        }
    }

    /// DVD and Blu-ray LPCM describe their geometry in every packet.
    pub fn self_describing(self) -> bool {
        matches!(self, Self::BluRay | Self::Dvd)
    }

    /// Bytes occupied by one sample, or zero for the self-describing DVD and Blu-ray streams.
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 | Self::S8 | Self::ALaw | Self::MuLaw => 1,
            Self::U16Le | Self::U16Be | Self::S16Le | Self::S16Be => 2,
            Self::U24Le | Self::U24Be | Self::S24Le | Self::S24Be => 3,
            Self::U32Le | Self::U32Be | Self::S32Le | Self::S32Be | Self::F32Le | Self::F32Be => 4,
            Self::F64Le | Self::F64Be | Self::S64Le | Self::S64Be => 8,
            Self::Dvd | Self::BluRay => 0,
        }
    }

    /// Significant bits in one decoded sample, or zero for the self-describing DVD and Blu-ray
    /// streams. G.711 expands to 16 bit.
    pub fn bits_per_sample(self) -> u32 {
        match self {
            Self::U8 | Self::S8 => 8,
            Self::U16Le | Self::U16Be | Self::S16Le | Self::S16Be | Self::ALaw | Self::MuLaw => 16,
            Self::U24Le | Self::U24Be | Self::S24Le | Self::S24Be => 24,
            Self::U32Le | Self::U32Be | Self::S32Le | Self::S32Be | Self::F32Le | Self::F32Be => 32,
            Self::F64Le | Self::F64Be | Self::S64Le | Self::S64Be => 64,
            Self::Dvd | Self::BluRay => 0,
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, Self::F32Le | Self::F32Be | Self::F64Le | Self::F64Be)
    }

    /// Name used by FFmpeg and by the demuxers for the same layout.
    pub fn name(self) -> &'static str {
        match self {
            Self::U8 => "pcm_u8",
            Self::S8 => "pcm_s8",
            Self::U16Le => "pcm_u16le",
            Self::U16Be => "pcm_u16be",
            Self::S16Le => "pcm_s16le",
            Self::S16Be => "pcm_s16be",
            Self::U24Le => "pcm_u24le",
            Self::U24Be => "pcm_u24be",
            Self::S24Le => "pcm_s24le",
            Self::S24Be => "pcm_s24be",
            Self::U32Le => "pcm_u32le",
            Self::U32Be => "pcm_u32be",
            Self::S32Le => "pcm_s32le",
            Self::S32Be => "pcm_s32be",
            Self::F32Le => "pcm_f32le",
            Self::F32Be => "pcm_f32be",
            Self::F64Le => "pcm_f64le",
            Self::F64Be => "pcm_f64be",
            Self::S64Le => "pcm_s64le",
            Self::S64Be => "pcm_s64be",
            Self::ALaw => "pcm_alaw",
            Self::MuLaw => "pcm_mulaw",
            Self::Dvd => "pcm_dvd",
            Self::BluRay => "pcm_bluray",
        }
    }
}

/// Native samples, interleaved, in the source depth.
#[derive(Clone, Debug, PartialEq)]
pub enum NativeSamples {
    /// Signed integers right aligned in `i32`. Unsigned source formats are centred on zero.
    Int(Vec<i32>),
    Float(Vec<f32>),
    Double(Vec<f64>),
}

impl NativeSamples {
    pub fn len(&self) -> usize {
        match self {
            Self::Int(values) => values.len(),
            Self::Float(values) => values.len(),
            Self::Double(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One decoded PCM packet in its native sample representation.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeFrame {
    pub pts: i64,
    pub sample_rate: u32,
    pub channels: u16,
    /// 8, 16, 20, 24, 32 or 64; 0 is never produced.
    pub bits_per_sample: u32,
    pub samples: NativeSamples,
}

/// Streaming PCM decoder.
///
/// A packet is one chunk of interleaved samples. Its PTS, when present, is the timestamp of the
/// first sample; a missing PTS continues from the previous packet, and the duration is derived
/// from the sample count and the stream time base.
pub struct Decoder {
    format: SampleFormat,
    sample_rate: u32,
    channels: u16,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
    /// DVD LPCM bytes of a 20/24 bit block that started in the previous packet.
    dvd_leftover: Vec<u8>,
    dvd_block: usize,
    /// Speaker mask of the last Blu-ray packet header.
    bluray_mask: Option<u64>,
}

impl Decoder {
    /// Builds a decoder from the codec name and the stream geometry.
    pub fn new(stream: &CoreStreamInfo) -> Result<Self> {
        let format = SampleFormat::from_codec(&stream.codec)?;
        Self::with_format(stream, format)
    }

    /// Builds a decoder with an explicit format, useful for containers that carry the flags
    /// outside the stream description.
    pub fn with_format(stream: &CoreStreamInfo, format: SampleFormat) -> Result<Self> {
        if !format.self_describing() && stream.sample_rate == 0 {
            return Err(Error::Invalid("PCM stream without sample rate".into()));
        }
        if !format.self_describing() && stream.channels == 0 {
            return Err(Error::Invalid("PCM stream without channels".into()));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(Error::Invalid("invalid PCM time base".into()));
        }
        Ok(Self {
            format,
            sample_rate: stream.sample_rate,
            channels: stream.channels,
            time_base: stream.time_base,
            next_pts: None,
            pending: VecDeque::new(),
            dvd_leftover: Vec::new(),
            dvd_block: 0,
            bluray_mask: None,
        })
    }

    pub fn format(&self) -> SampleFormat {
        self.format
    }

    /// Decodes one packet into native samples.
    pub fn decode_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<NativeFrame> {
        let current_pts = pts.or(self.next_pts).unwrap_or(0);
        let (sample_rate, channels, bits_per_sample, samples) = self.decode(data)?;
        let count = samples.len() / channels as usize;
        self.next_pts = Some(current_pts.saturating_add(self.duration(count, sample_rate)));
        Ok(NativeFrame {
            pts: current_pts,
            sample_rate,
            channels,
            bits_per_sample,
            samples,
        })
    }

    fn decode(&mut self, data: &[u8]) -> Result<(u32, u16, u32, NativeSamples)> {
        match self.format {
            SampleFormat::BluRay => {
                let (decoded, mask) = decode_bluray(data)?;
                self.bluray_mask = Some(mask);
                return Ok(decoded);
            }
            SampleFormat::Dvd => return self.decode_dvd(data),
            _ => {}
        }
        let bytes = self.format.bytes_per_sample();
        let frame_bytes = bytes * self.channels as usize;
        let samples = data.len() / frame_bytes;
        if samples == 0 {
            return Err(Error::Invalid("short PCM packet".into()));
        }
        let bits = self.format.bits_per_sample();
        let total = samples * self.channels as usize;
        if matches!(self.format, SampleFormat::S64Le | SampleFormat::S64Be) {
            // As FFmpeg's s64 to float conversion: round to f32, then scale by 2^-63 exactly.
            let scale = 1.0 / 9_223_372_036_854_775_808.0f32;
            let values = data[..total * 8]
                .as_chunks::<8>()
                .0
                .iter()
                .map(|&chunk| {
                    let value = if self.format == SampleFormat::S64Le {
                        i64::from_le_bytes(chunk)
                    } else {
                        i64::from_be_bytes(chunk)
                    };
                    value as f32 * scale
                })
                .collect();
            return Ok((
                self.sample_rate,
                self.channels,
                bits,
                NativeSamples::Float(values),
            ));
        }
        if self.format.is_float() {
            if bytes == 4 {
                let mut values = Vec::with_capacity(total);
                for chunk in data[..total * 4].as_chunks::<4>().0 {
                    values.push(read_f32(chunk, !self.little_endian()));
                }
                return Ok((
                    self.sample_rate,
                    self.channels,
                    bits,
                    NativeSamples::Float(values),
                ));
            }
            let mut values = Vec::with_capacity(total);
            for chunk in data[..total * 8].as_chunks::<8>().0 {
                values.push(read_f64(chunk, !self.little_endian()));
            }
            return Ok((
                self.sample_rate,
                self.channels,
                bits,
                NativeSamples::Double(values),
            ));
        }
        let mut values = Vec::with_capacity(total);
        for chunk in data[..total * bytes].chunks_exact(bytes) {
            values.push(read_int(chunk, self.format));
        }
        Ok((
            self.sample_rate,
            self.channels,
            bits,
            NativeSamples::Int(values),
        ))
    }

    fn little_endian(&self) -> bool {
        matches!(
            self.format,
            SampleFormat::U16Le
                | SampleFormat::S16Le
                | SampleFormat::U24Le
                | SampleFormat::S24Le
                | SampleFormat::U32Le
                | SampleFormat::S32Le
                | SampleFormat::F32Le
                | SampleFormat::F64Le
                | SampleFormat::S64Le
        )
    }

    /// DVD LPCM packet: three header bytes, then big-endian samples. 20 and 24 bit samples come
    /// in groups (the high 16 bits of each sample, then their low bits) and a block of groups
    /// may continue in the next packet, as FFmpeg's `pcm_dvd` decoder keeps it.
    fn decode_dvd(&mut self, data: &[u8]) -> Result<(u32, u16, u32, NativeSamples)> {
        if data.len() < 3 {
            return Err(Error::Invalid("short DVD PCM packet".into()));
        }
        let bits = 16 + u32::from((data[1] >> 6) & 3) * 4;
        if bits == 28 {
            return Err(Error::Invalid("reserved DVD PCM depth".into()));
        }
        let sample_rate = [48_000, 96_000, 44_100, 32_000][usize::from((data[1] >> 4) & 3)];
        let channels = 1 + usize::from(data[1] & 7);
        // Groups hold four samples (two for mono); a block covers every channel equally often.
        let (group, groups) = match channels {
            _ if bits == 16 => (channels, 1),
            1 => (2, 2),
            2 | 4 => (4, 1),
            8 => (4, 2),
            _ => (4, channels),
        };
        let group_bytes = group * 2 + group * (bits as usize - 16) / 8;
        let block = groups * group_bytes;
        if self.dvd_block != block {
            self.dvd_leftover.clear();
            self.dvd_block = block;
        }
        let mut bytes = std::mem::take(&mut self.dvd_leftover);
        bytes.extend_from_slice(&data[3..]);
        let whole = bytes.len() / block * block;
        self.dvd_leftover = bytes[whole..].to_vec();
        let mut out = Vec::with_capacity(whole / block * groups * group);
        for chunk in bytes[..whole].chunks_exact(group_bytes) {
            let (high, low) = chunk.split_at(group * 2);
            for (index, word) in high.as_chunks::<2>().0.iter().enumerate() {
                let high = i32::from(i16::from_be_bytes(*word));
                out.push(match bits {
                    16 => high,
                    20 => (high << 4) | i32::from((low[index / 2] >> (4 - 4 * (index % 2))) & 0x0f),
                    _ => (high << 8) | i32::from(low[index]),
                });
            }
        }
        Ok((sample_rate, channels as u16, bits, NativeSamples::Int(out)))
    }

    /// Converts a sample count to the stream time base, truncating like the FFmpeg bridge.
    fn duration(&self, samples: usize, sample_rate: u32) -> i64 {
        let numerator = samples as i128 * self.time_base.den as i128;
        let denominator = sample_rate as i128 * self.time_base.num as i128;
        (numerator / denominator) as i64
    }

    fn audio_frame(&self, frame: NativeFrame) -> AudioFrame {
        let scale = (1u64 << (frame.bits_per_sample - 1)) as f32;
        let samples = match frame.samples {
            NativeSamples::Int(values) => {
                values.iter().map(|value| *value as f32 / scale).collect()
            }
            NativeSamples::Float(values) => values,
            NativeSamples::Double(values) => values.iter().map(|value| *value as f32).collect(),
        };
        AudioFrame {
            pts: frame.pts,
            sample_rate: frame.sample_rate,
            channels: frame.channels,
            samples,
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
        self.dvd_leftover.clear();
    }

    fn channel_mask(&self) -> Option<u64> {
        self.bluray_mask
    }
}

fn read_int(bytes: &[u8], format: SampleFormat) -> i32 {
    match format {
        SampleFormat::U8 => bytes[0] as i32 - 128,
        SampleFormat::S8 => bytes[0] as i8 as i32,
        SampleFormat::U16Le => u16::from_le_bytes([bytes[0], bytes[1]]) as i32 - 32768,
        SampleFormat::U16Be => u16::from_be_bytes([bytes[0], bytes[1]]) as i32 - 32768,
        SampleFormat::S16Le => i16::from_le_bytes([bytes[0], bytes[1]]) as i32,
        SampleFormat::S16Be => i16::from_be_bytes([bytes[0], bytes[1]]) as i32,
        SampleFormat::U24Le => u24(bytes[0], bytes[1], bytes[2], true) - 8_388_608,
        SampleFormat::U24Be => u24(bytes[0], bytes[1], bytes[2], false) - 8_388_608,
        SampleFormat::S24Le => sign_extend(u24(bytes[0], bytes[1], bytes[2], true), 24),
        SampleFormat::S24Be => sign_extend(u24(bytes[0], bytes[1], bytes[2], false), 24),
        SampleFormat::U32Le => {
            (u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64 - 2_147_483_648)
                as i32
        }
        SampleFormat::U32Be => {
            (u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64 - 2_147_483_648)
                as i32
        }
        SampleFormat::S32Le => i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        SampleFormat::S32Be => i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        SampleFormat::ALaw => alaw(bytes[0]),
        SampleFormat::MuLaw => mulaw(bytes[0]),
        SampleFormat::S64Le | SampleFormat::S64Be => unreachable!("64 bit uses the float path"),
        SampleFormat::F32Le | SampleFormat::F32Be | SampleFormat::F64Le | SampleFormat::F64Be => {
            unreachable!("float formats use the float path")
        }
        SampleFormat::Dvd | SampleFormat::BluRay => unreachable!("LPCM uses its header path"),
    }
}

/// G.711 A-law to 16 bit linear (ITU-T G.711): even bits inverted, 3 bit segment, 4 bit step.
fn alaw(byte: u8) -> i32 {
    let value = byte ^ 0x55;
    let step = i32::from(value & 0x0f) * 2 + 1;
    let magnitude = match (value & 0x70) >> 4 {
        0 => step << 3,
        segment => (step + 32) << (segment + 2),
    };
    if value & 0x80 != 0 {
        magnitude
    } else {
        -magnitude
    }
}

/// G.711 µ-law to 16 bit linear (ITU-T G.711): all bits inverted, biased by 0x84.
fn mulaw(byte: u8) -> i32 {
    let value = !byte;
    let biased = ((i32::from(value & 0x0f) << 3) + 0x84) << ((value & 0x70) >> 4);
    if value & 0x80 != 0 {
        0x84 - biased
    } else {
        biased - 0x84
    }
}

fn u24(a: u8, b: u8, c: u8, little: bool) -> i32 {
    let value = if little {
        (a as u32) | ((b as u32) << 8) | ((c as u32) << 16)
    } else {
        ((a as u32) << 16) | ((b as u32) << 8) | c as u32
    };
    value as i32
}

fn sign_extend(value: i32, bits: u32) -> i32 {
    if bits >= 32 {
        value
    } else {
        (value << (32 - bits)) >> (32 - bits)
    }
}

fn read_f32(bytes: &[u8], big_endian: bool) -> f32 {
    let word = [bytes[0], bytes[1], bytes[2], bytes[3]];
    f32::from_bits(if big_endian {
        u32::from_be_bytes(word)
    } else {
        u32::from_le_bytes(word)
    })
}

fn read_f64(bytes: &[u8], big_endian: bool) -> f64 {
    let word = [
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ];
    f64::from_bits(if big_endian {
        u64::from_be_bytes(word)
    } else {
        u64::from_le_bytes(word)
    })
}

/// Blu-ray LPCM packet: four header bytes, then an even number of big-endian source channels.
/// Decodes one Blu-ray LPCM packet; also returns the header's speaker mask (FFmpeg's layouts).
fn decode_bluray(data: &[u8]) -> Result<((u32, u16, u32, NativeSamples), u64)> {
    if data.len() < 4 {
        return Err(Error::Invalid("short Blu-ray PCM packet".into()));
    }
    let header = &data[..4];
    // 20 bit samples travel in 24 bit words and decode as such, as in FFmpeg.
    let bits = [0u32, 16, 24, 24][(header[3] >> 6) as usize];
    if bits == 0 {
        return Err(Error::Invalid("reserved Blu-ray PCM depth".into()));
    }
    let sample_rate = match header[2] & 0x0f {
        1 => 48_000,
        4 => 96_000,
        5 => 192_000,
        other => {
            return Err(Error::Invalid(format!(
                "reserved Blu-ray PCM sample rate {other}"
            )));
        }
    };
    let (channels, mask) = match header[2] >> 4 {
        1 => (1, 0x4),
        3 => (2, 0x3),
        4 => (3, 0x7),
        5 => (3, 0x103),
        6 => (4, 0x107),
        7 => (4, 0x603),
        8 => (5, 0x607),
        9 => (6, 0x60f),
        10 => (7, 0x637),
        11 => (8, 0x63f),
        other => {
            return Err(Error::Invalid(format!(
                "reserved Blu-ray PCM channel layout {other}"
            )));
        }
    };
    let source_channels = (channels + 1) & !1;
    let sample_bytes = bits as usize / 8;
    let frame_bytes = source_channels * sample_bytes;
    let count = (data.len() - 4) / frame_bytes;
    if count == 0 {
        return Err(Error::Invalid("short Blu-ray PCM packet".into()));
    }
    let source = &data[4..4 + count * frame_bytes];
    let mapping = bluray_mapping(channels)?;
    let mut out = Vec::with_capacity(count * channels);
    let mut frame = [0i32; 8];
    for row in source.chunks_exact(frame_bytes) {
        for (index, slot) in frame.iter_mut().take(source_channels).enumerate() {
            let at = index * sample_bytes;
            *slot = if bits == 16 {
                i16::from_be_bytes([row[at], row[at + 1]]) as i32
            } else {
                sign_extend(u24(row[at], row[at + 1], row[at + 2], false), 24)
            };
        }
        for &(output, input) in mapping {
            out.push(frame[input as usize]);
            debug_assert!(usize::from(output) < channels);
        }
    }
    Ok((
        (sample_rate, channels as u16, bits, NativeSamples::Int(out)),
        mask,
    ))
}

/// `(output channel, source slot)` pairs for each Blu-ray layout, in interleaved order.
fn bluray_mapping(channels: usize) -> Result<&'static [(u8, u8)]> {
    // The source order is the one Blu-ray transports; the output order is the FFmpeg channel
    // order used everywhere else in the player (FL, FR, FC, LFE, BL, BR, SL, SR).
    const MONO: [(u8, u8); 1] = [(0, 0)];
    const STEREO: [(u8, u8); 2] = [(0, 0), (1, 1)];
    const SURROUND: [(u8, u8); 3] = [(0, 0), (1, 1), (2, 2)];
    const QUAD: [(u8, u8); 4] = [(0, 0), (1, 1), (2, 2), (3, 3)];
    const FIVE0: [(u8, u8); 5] = [(0, 0), (1, 1), (2, 2), (3, 3), (4, 4)];
    const FIVE1: [(u8, u8); 6] = [(0, 0), (1, 1), (2, 2), (3, 5), (4, 3), (5, 4)];
    const SEVEN0: [(u8, u8); 7] = [(0, 0), (1, 1), (2, 2), (3, 4), (4, 5), (5, 3), (6, 6)];
    const SEVEN1: [(u8, u8); 8] = [
        (0, 0),
        (1, 1),
        (2, 2),
        (3, 7),
        (4, 4),
        (5, 5),
        (6, 3),
        (7, 6),
    ];
    Ok(match channels {
        1 => &MONO,
        2 => &STEREO,
        3 => &SURROUND,
        4 => &QUAD,
        5 => &FIVE0,
        6 => &FIVE1,
        7 => &SEVEN0,
        8 => &SEVEN1,
        other => {
            return Err(Error::Unsupported(format!(
                "Blu-ray PCM with {other} channels"
            )));
        }
    })
}
