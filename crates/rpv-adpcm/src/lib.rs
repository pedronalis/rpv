//! IMA ADPCM (WAVE flavour) and Microsoft ADPCM decoders.
//!
//! Both formats are block coded: the container publishes a `block_align` and every block starts
//! with the predictor state of each channel, so a block decodes without any history. WAV, AVI,
//! ASF and Matroska `A_MS/ACM` carry them under the WAVE format tags `0x0011` (`adpcm_ima_wav`)
//! and `0x0002` (`adpcm_ms`).
//!
//! The output is bit identical to FFmpeg's `adpcm_ima_wav` and `adpcm_ms` decoders. A packet may
//! hold any number of whole blocks plus one short final block; the short block decodes as many
//! samples as its bytes allow, like FFmpeg, and a final fragment shorter than a block header is
//! dropped.

#![forbid(unsafe_code)]

use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;

/// Largest block the decoder accepts; WAVE `nBlockAlign` is a 16 bit field.
const MAX_BLOCK: usize = 65535;
/// Largest channel count: the player only maps mono and stereo natively.
const MAX_CHANNELS: usize = 2;

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const MS_COEFF1: [i32; 7] = [64, 128, 0, 48, 60, 115, 98];
const MS_COEFF2: [i32; 7] = [0, -64, 0, 16, 0, -52, -58];
const MS_ADAPT: [i32; 16] = [
    230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230,
];

/// The two block layouts this crate decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// WAVE tag `0x0011`, four bits per sample.
    ImaWav,
    /// WAVE tag `0x0002`.
    Ms,
}

impl Format {
    /// Resolves the format from the codec name the demuxers publish.
    pub fn from_codec(codec: &Codec) -> Result<Self> {
        match codec {
            Codec::Other(name) if name == "adpcm_ima_wav" => Ok(Self::ImaWav),
            Codec::Other(name) if name == "adpcm_ms" => Ok(Self::Ms),
            other => Err(Error::Unsupported(format!("codec {other:?} is not ADPCM"))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ImaWav => "adpcm_ima_wav",
            Self::Ms => "adpcm_ms",
        }
    }
}

/// Streaming ADPCM decoder; one [`AudioFrame`] per packet.
pub struct Decoder {
    format: Format,
    sample_rate: u32,
    channels: usize,
    block_align: usize,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// `block_align` is the container's `nBlockAlign`. Variants this decoder does not model
    /// (more than two channels, other IMA bit depths, a missing block size) are reported as
    /// [`Error::Unsupported`] so callers can fall back to another decoder.
    pub fn new(stream: &StreamInfo, block_align: u32) -> Result<Self> {
        let format = Format::from_codec(&stream.codec)?;
        if stream.sample_rate == 0 {
            return Err(Error::Invalid("ADPCM stream without sample rate".into()));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(Error::Invalid("invalid ADPCM time base".into()));
        }
        let channels = usize::from(stream.channels);
        if channels == 0 {
            return Err(Error::Invalid("ADPCM stream without channels".into()));
        }
        if channels > MAX_CHANNELS {
            return Err(Error::Unsupported(format!("{channels} channel ADPCM")));
        }
        let block_align = block_align as usize;
        if block_align == 0 {
            return Err(Error::Unsupported("ADPCM without block alignment".into()));
        }
        if block_align > MAX_BLOCK {
            return Err(Error::Invalid("ADPCM block too large".into()));
        }
        let minimum = match format {
            Format::ImaWav => 4 * channels,
            Format::Ms => 7 * channels,
        };
        if block_align < minimum {
            return Err(Error::Invalid("ADPCM block shorter than its header".into()));
        }
        if format == Format::ImaWav {
            // The WAVEFORMATEX tail holds samples per block; any other bit depth than four
            // makes it disagree with the four bit layout.
            if let Some(bytes) = stream.extradata.get(..2) {
                let declared = usize::from(u16::from_le_bytes([bytes[0], bytes[1]]));
                let expected = 1 + (block_align - 4 * channels) / (4 * channels) * 8;
                if declared != expected {
                    return Err(Error::Unsupported(
                        "IMA ADPCM with a non four bit layout".into(),
                    ));
                }
            }
            if !(block_align - 4 * channels).is_multiple_of(4 * channels) {
                return Err(Error::Unsupported(
                    "IMA ADPCM block is not a whole number of sample groups".into(),
                ));
            }
        }
        Ok(Self {
            format,
            sample_rate: stream.sample_rate,
            channels,
            block_align,
            time_base: stream.time_base,
            next_pts: None,
            pending: VecDeque::new(),
        })
    }

    pub fn format(&self) -> Format {
        self.format
    }

    /// Decodes every block of `data` into interleaved signed 16 bit samples.
    pub fn decode_packet(&self, data: &[u8]) -> Result<Vec<i16>> {
        if data.is_empty() {
            return Err(Error::Invalid("empty ADPCM packet".into()));
        }
        let mut out = Vec::with_capacity(data.len() * 2 + 16);
        for (index, block) in data.chunks(self.block_align).enumerate() {
            // FFmpeg drops a trailing fragment too short to hold a block header and keeps the
            // blocks before it; only a packet made of nothing else is an error.
            if index > 0 && block.len() < self.header_len() {
                break;
            }
            match self.format {
                Format::ImaWav => decode_ima_block(block, self.channels, &mut out)?,
                Format::Ms => decode_ms_block(block, self.channels, &mut out)?,
            }
        }
        Ok(out)
    }

    fn header_len(&self) -> usize {
        match self.format {
            Format::ImaWav => 4 * self.channels,
            Format::Ms => 7 * self.channels,
        }
    }

    fn duration(&self, frames: usize) -> i64 {
        let numerator = frames as i128 * i128::from(self.time_base.den);
        let denominator = i128::from(self.sample_rate) * i128::from(self.time_base.num);
        (numerator / denominator) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let samples = self.decode_packet(&packet.data)?;
        let pts = packet.pts.or(self.next_pts).unwrap_or(0);
        self.next_pts = Some(pts.saturating_add(self.duration(samples.len() / self.channels)));
        self.pending.push_back(AudioFrame {
            pts,
            sample_rate: self.sample_rate,
            channels: self.channels as u16,
            samples: samples.iter().map(|&s| f32::from(s) / 32768.0).collect(),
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

fn le16(data: &[u8], at: usize) -> i32 {
    i32::from(i16::from_le_bytes([data[at], data[at + 1]]))
}

fn clip16(value: i32) -> i32 {
    value.clamp(-32768, 32767)
}

/// One IMA block: per channel a 16 bit predictor and a step index, then groups of eight samples
/// (four bytes) per channel, low nibble first.
fn decode_ima_block(block: &[u8], channels: usize, out: &mut Vec<i16>) -> Result<()> {
    let header = 4 * channels;
    if block.len() < header {
        return Err(Error::Invalid("truncated IMA ADPCM block header".into()));
    }
    let mut predictor = [0i32; MAX_CHANNELS];
    let mut index = [0i32; MAX_CHANNELS];
    for ch in 0..channels {
        predictor[ch] = le16(block, ch * 4);
        index[ch] = le16(block, ch * 4 + 2);
        if !(0..=88).contains(&index[ch]) {
            return Err(Error::Invalid("IMA ADPCM step index out of range".into()));
        }
    }
    let groups = (block.len() - header) / header;
    let start = out.len();
    out.resize(start + (1 + groups * 8) * channels, 0);
    let samples = &mut out[start..];
    for ch in 0..channels {
        samples[ch] = predictor[ch] as i16;
    }
    for group in 0..groups {
        for ch in 0..channels {
            let bytes = &block[header + group * header + ch * 4..][..4];
            for (pair, byte) in bytes.iter().enumerate() {
                for half in 0..2 {
                    let nibble = i32::from((byte >> (4 * half)) & 15);
                    let step = STEP_TABLE[index[ch] as usize];
                    index[ch] = (index[ch] + INDEX_TABLE[nibble as usize]).clamp(0, 88);
                    let mut diff = step >> 3;
                    if nibble & 4 != 0 {
                        diff += step;
                    }
                    if nibble & 2 != 0 {
                        diff += step >> 1;
                    }
                    if nibble & 1 != 0 {
                        diff += step >> 2;
                    }
                    predictor[ch] = clip16(if nibble & 8 != 0 {
                        predictor[ch] - diff
                    } else {
                        predictor[ch] + diff
                    });
                    let n = 1 + group * 8 + pair * 2 + half as usize;
                    samples[n * channels + ch] = predictor[ch] as i16;
                }
            }
        }
    }
    Ok(())
}

struct MsChannel {
    coeff1: i32,
    coeff2: i32,
    idelta: i32,
    sample1: i32,
    sample2: i32,
}

impl MsChannel {
    fn expand(&mut self, nibble: i32) -> i16 {
        let mut predictor = (self.sample1 * self.coeff1 + self.sample2 * self.coeff2) / 64;
        let signed = if nibble & 8 != 0 { nibble - 16 } else { nibble };
        predictor += signed * self.idelta;
        self.sample2 = self.sample1;
        self.sample1 = clip16(predictor);
        self.idelta = ((MS_ADAPT[nibble as usize] * self.idelta) >> 8).clamp(16, i32::MAX / 768);
        self.sample1 as i16
    }
}

/// One Microsoft ADPCM block: a predictor selector, delta and two history samples per channel,
/// then nibbles; stereo alternates left (high nibble) and right (low nibble) in each byte.
fn decode_ms_block(block: &[u8], channels: usize, out: &mut Vec<i16>) -> Result<()> {
    let header = 7 * channels;
    if block.len() < header {
        return Err(Error::Invalid("truncated MS ADPCM block header".into()));
    }
    let mut state: Vec<MsChannel> = Vec::with_capacity(channels);
    for ch in 0..channels {
        let selector = usize::from(block[ch]);
        if selector > 6 {
            return Err(Error::Invalid("MS ADPCM predictor out of range".into()));
        }
        state.push(MsChannel {
            coeff1: MS_COEFF1[selector],
            coeff2: MS_COEFF2[selector],
            idelta: le16(block, channels + 2 * ch),
            sample1: le16(block, 3 * channels + 2 * ch),
            sample2: le16(block, 5 * channels + 2 * ch),
        });
    }
    for channel in &state {
        out.push(channel.sample2 as i16);
    }
    for channel in &state {
        out.push(channel.sample1 as i16);
    }
    for &byte in &block[header..] {
        let high = i32::from(byte >> 4);
        let low = i32::from(byte & 15);
        out.push(state[0].expand(high));
        out.push(state[channels - 1].expand(low));
    }
    Ok(())
}
