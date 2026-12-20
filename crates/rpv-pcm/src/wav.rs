//! Native WAV demuxer (RIFF, RF64 and BW64 `WAVE`), following FFmpeg's `wav` reader: the
//! first `fmt ` chunk (WAVEFORMATEX or WAVE_FORMAT_EXTENSIBLE), `fact` and `ds64` sample
//! counts, an `id3 ` chunk's front cover, and the `data` chunk, which may claim more bytes
//! than the file holds or no size at all.
//!
//! Integer and float PCM, IMA and Microsoft ADPCM come out in FFmpeg's packet sizes (about a
//! tenth of a second, whole blocks); MPEG audio inside WAV is cut into frames. Other codecs,
//! big-endian RIFX, IEC 61937 (S/PDIF) payloads and channel layouts the player's native
//! downmix does not share with FFmpeg are left to FFmpeg.

use rpv_core::{
    Attachment, AudioCoding, Codec, Demuxer, Error, Packet, Rational, Result, SeekMode, StreamInfo,
    StreamKind,
};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

mod aiff;
pub use aiff::is_aiff;

trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("WAV file: {message}"))
}

fn unsupported(message: &str) -> Error {
    Error::Unsupported(format!("WAV file: {message}"))
}

fn le16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn le32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

fn le64(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

/// Whether the file starts like a WAV file this demuxer reads.
pub fn is_wav(header: &[u8]) -> bool {
    header.len() >= 12
        && matches!(&header[..4], b"RIFF" | b"RF64" | b"BW64")
        && &header[8..12] == b"WAVE"
}

/// The `fmt ` chunk.
struct Format {
    tag: u16,
    channels: u16,
    rate: u32,
    byte_rate: u32,
    block_align: u32,
    bits: u16,
    mask: u32,
    extradata: Vec<u8>,
}

fn parse_format(body: &[u8]) -> Result<Format> {
    if body.len() < 14 {
        return Err(invalid("fmt chunk shorter than 14 bytes"));
    }
    let mut format = Format {
        tag: le16(body, 0),
        channels: le16(body, 2),
        rate: le32(body, 4),
        byte_rate: le32(body, 8),
        block_align: u32::from(le16(body, 12)),
        bits: if body.len() >= 16 { le16(body, 14) } else { 8 },
        mask: 0,
        extradata: Vec::new(),
    };
    if body.len() >= 18 {
        let size = usize::from(le16(body, 16)).min(body.len() - 18);
        let mut extra = &body[18..18 + size];
        if format.tag == 0xfffe && extra.len() >= 22 {
            format.mask = le32(extra, 2);
            let guid = &extra[6..22];
            // KSDATAFORMAT_SUBTYPE_*: the format tag followed by the base GUID.
            const BASE: [u8; 14] = [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71];
            format.tag = if guid[2..] == BASE { le16(guid, 0) } else { 0 };
            extra = &extra[22..];
        }
        format.extradata = extra.to_vec();
    }
    Ok(format)
}

/// FFmpeg's default layout for a channel count, used when no mask is stated.
fn default_layout(channels: u16) -> u32 {
    match channels {
        1 => 0x4,
        2 => 0x3,
        3 => 0xb,
        4 => 0x107,
        5 => 0x37,
        6 => 0x3f,
        7 => 0x70f,
        8 => 0x63f,
        _ => 0,
    }
}

enum Body {
    /// Whole blocks of `block_align` bytes holding `samples_per_block` samples each.
    Blocks {
        block_align: u64,
        samples_per_block: u64,
        packet: u64,
    },
    Mpeg(Box<dyn Demuxer>),
}

pub struct WavDemuxer {
    input: BufReader<Box<dyn Input>>,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    coding: AudioCoding,
    body: Body,
    data_start: u64,
    data_end: u64,
    pos: u64,
    duration: Option<Duration>,
    mask: u32,
    aiff_swap_centers: bool,
}

impl WavDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        let embedded = std::fs::File::open(path)?;
        Self::from_inputs(Box::new(file), move || Ok(Box::new(embedded)))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        let copy = data.clone();
        Self::from_inputs(Box::new(std::io::Cursor::new(data)), move || {
            Ok(Box::new(std::io::Cursor::new(copy)))
        })
    }

    fn from_inputs(
        input: Box<dyn Input>,
        second: impl FnOnce() -> Result<Box<dyn Input>>,
    ) -> Result<Self> {
        let mut input = BufReader::with_capacity(64 << 10, input);
        let length = input.seek(SeekFrom::End(0))?;
        let head = read_at(&mut input, 0, 12)?;
        if is_aiff(&head) {
            return Self::from_aiff(input, &head, length);
        }
        if head.len() >= 12 && &head[..4] == b"RIFX" && &head[8..12] == b"WAVE" {
            return Err(unsupported("big-endian RIFX"));
        }
        if !is_wav(&head) {
            return Err(invalid("missing RIFF WAVE header"));
        }
        let wide = &head[..4] != b"RIFF";
        let mut at = 12u64;
        let (mut ds64_data, mut sample_count) = (None, 0u64);
        if wide {
            let chunk = read_at(&mut input, at, 36)?;
            if chunk.len() < 36 || &chunk[..4] != b"ds64" || le32(&chunk, 4) < 24 {
                return Err(invalid("RF64 without ds64 chunk"));
            }
            ds64_data = Some(le64(&chunk, 16));
            sample_count = le64(&chunk, 24);
            if ds64_data.unwrap() > i64::MAX as u64 || sample_count > i64::MAX as u64 {
                return Err(invalid("negative ds64 sizes"));
            }
            at += 8 + u64::from(le32(&chunk, 4));
        }
        let mut format = None;
        let mut data = None;
        let mut attachments = Vec::new();
        for _ in 0..4096 {
            let chunk = read_at(&mut input, at, 8)?;
            if chunk.len() < 8 {
                break;
            }
            let size = u64::from(le32(&chunk, 4));
            let body = at + 8;
            let mut next = body + size + (size & 1);
            match &chunk[..4] {
                b"fmt " if format.is_none() => {
                    if size > 1 << 16 {
                        return Err(invalid("fmt chunk too large"));
                    }
                    format = Some(parse_format(&read_at(&mut input, body, size as usize)?)?);
                }
                b"data" => {
                    let (declared, end) = match ds64_data {
                        Some(size) => (size, body.saturating_add(size)),
                        None if size > 0 && size != 0xffff_ffff => (size, body + size),
                        None => (0, u64::MAX),
                    };
                    data = Some((body, declared, end));
                    next = end.saturating_add(declared & 1);
                    if !wide && (size == 0 || size == 0xffff_ffff) {
                        break;
                    }
                }
                b"fact" if sample_count == 0 && size >= 4 => {
                    let fact = read_at(&mut input, body, 4)?;
                    if fact.len() == 4 {
                        sample_count = u64::from(le32(&fact, 0));
                    }
                }
                b"id3 " | b"ID3 " if attachments.is_empty() => {
                    let size = size.min(rpv_core::cover::MAX_PICTURE as u64) as usize;
                    attachments.extend(rpv_core::cover::id3v2(&read_at(&mut input, body, size)?));
                }
                _ => (),
            }
            if next >= length {
                break;
            }
            at = next;
        }
        let format = format.ok_or_else(|| invalid("no fmt chunk"))?;
        let (data_start, mut data_size, declared_end) =
            data.ok_or_else(|| invalid("no data chunk"))?;
        if data_size > i64::MAX as u64 >> 3 {
            data_size = 0;
        }
        let data_end = declared_end.min(length);
        let channels = format.channels;
        if channels == 0 || format.rate == 0 || format.rate > i32::MAX as u32 {
            return Err(invalid("no channels or sample rate"));
        }

        let bits = format.bits;
        let bytes = u32::from(bits).div_ceil(8);
        // FFmpeg's codec: the PCM family takes its sample size from the bit depth.
        let (codec, coded_bits, exact) = match format.tag {
            1 => match bytes {
                1 => ("pcm_u8", 8, true),
                2 => ("pcm_s16le", 16, true),
                3 => ("pcm_s24le", 24, true),
                4 => ("pcm_s32le", 32, true),
                _ => return Err(unsupported("PCM sample size")),
            },
            3 => match bytes {
                4 => ("pcm_f32le", 32, true),
                8 => ("pcm_f64le", 64, true),
                _ => return Err(unsupported("float sample size")),
            },
            2 => ("adpcm_ms", 4, false),
            0x11 => ("adpcm_ima_wav", 4, false),
            0x50 => ("mp2", 0, false),
            0x55 => ("mp3", 0, false),
            tag => return Err(unsupported(&format!("format tag {tag:#06x}"))),
        };
        let mut block_align = format.block_align;
        if exact {
            if block_align != u32::from(channels) * bytes {
                // 24 bit in 32 bit containers and other padded layouts are FFmpeg's.
                return Err(unsupported("PCM block alignment"));
            }
            if format.extradata.len() == 2 && le16(&format.extradata, 0) == 1 && bytes == 4 {
                return Err(unsupported("half float PCM"));
            }
        }
        if codec == "adpcm_ms" && channels > 2 {
            block_align = block_align.saturating_mul(u32::from(channels));
        }
        // A mask naming another number of speakers than the channels is ignored, as FFmpeg
        // does (its layout becomes unspecified): the channels play in the default layout.
        let layout = if format.mask != 0 && format.mask.count_ones() == u32::from(channels) {
            format.mask
        } else {
            default_layout(channels)
        };
        // The player's native downmix weights the speakers of these masks like FFmpeg.
        if !matches!(codec, "mp2" | "mp3") && (layout == 0 || layout & !0x7ff != 0) {
            return Err(unsupported("channel layout"));
        }
        if format.tag == 1 && spdif(&read_at(&mut input, data_start, 1 << 16)?) {
            return Err(unsupported("IEC 61937 payload"));
        }

        // Duration, as FFmpeg derives it.
        let bit_rate = u64::from(format.byte_rate) * 8;
        let rate = u64::from(format.rate);
        let ch = u64::from(channels);
        if bit_rate > 0
            && data_size > 0
            && sample_count > 0
            && ch > 1
            && sample_count.is_multiple_of(ch)
        {
            let ratio = 8.0 * data_size as f64 * ch as f64 * rate as f64
                / sample_count as f64
                / bit_rate as f64;
            if (ratio - 1.0).abs() < 0.3 {
                sample_count /= ch;
            }
        }
        if data_size > 0
            && sample_count > 0
            && (data_size << 3) / sample_count / ch > u64::from(bits) + 1
        {
            sample_count = 0;
        }
        if (sample_count == 0 || exact) && data_size > 0 && coded_bits > 0 && declared_end <= length
        {
            sample_count = (data_size << 3) / (ch * coded_bits);
        }
        let duration = if sample_count > 0 {
            Some(Duration::from_secs_f64(sample_count as f64 / rate as f64))
        } else if bit_rate > 0 && length > data_start {
            // FFmpeg's estimate from the bytes after the data start and the stated bit rate,
            // rounded to the sample.
            let samples = ((length - data_start) as u128 * 8 * u128::from(rate)
                + u128::from(bit_rate) / 2)
                / u128::from(bit_rate);
            Some(Duration::from_secs_f64(samples as f64 / rate as f64))
        } else {
            None
        };

        let mut codec = match codec {
            "mp3" => Codec::Mp3,
            "mp2" => Codec::Mp2,
            name => Codec::Other(name.into()),
        };
        let body = match codec {
            Codec::Mp2 | Codec::Mp3 => {
                let mpeg =
                    rpv_mp3::Mp3Demuxer::embedded(second()?, data_start, data_end, duration)?;
                let stream = &mpeg.streams()[0];
                if stream.sample_rate != format.rate || stream.channels != channels {
                    return Err(unsupported("MPEG audio differs from the header"));
                }
                // The frames, not the tag, say which layer this is.
                codec = stream.codec.clone();
                Body::Mpeg(Box::new(mpeg))
            }
            Codec::Other(ref name) => {
                if block_align == 0 {
                    return Err(unsupported("no block alignment"));
                }
                let samples_per_block = match name.as_str() {
                    "adpcm_ms" => u64::from(block_align).saturating_sub(7 * ch) * 2 / ch + 2,
                    "adpcm_ima_wav" => (u64::from(block_align).saturating_sub(4 * ch)) * 2 / ch + 1,
                    _ => 1,
                };
                Body::Blocks {
                    block_align: u64::from(block_align),
                    samples_per_block,
                    packet: packet_size(coded_bits, &format, block_align),
                }
            }
            _ => unreachable!("WAV codecs are MPEG audio or named"),
        };
        Ok(Self {
            input,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec,
                time_base: Rational {
                    num: 1,
                    den: i64::from(format.rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: format.extradata,
                width: 0,
                height: 0,
                sample_rate: format.rate,
                channels,
            }],
            attachments,
            coding: AudioCoding {
                block_align,
                bit_rate,
                bits_per_sample: u32::from(bits),
            },
            body,
            data_start,
            data_end,
            pos: data_start,
            duration,
            mask: layout,
            aiff_swap_centers: false,
        })
    }
}

/// FFmpeg's `ff_pcm_default_packet_size`: a power of two of blocks near a tenth of a second.
fn packet_size(coded_bits: u64, format: &Format, block_align: u32) -> u64 {
    let block_align = u64::from(block_align);
    let max_samples = i32::MAX as u64 / block_align;
    let mut bit_rate = u64::from(format.byte_rate) * 8;
    if coded_bits > 0 {
        bit_rate = coded_bits * u64::from(format.rate) * u64::from(format.channels);
    }
    let samples = if bit_rate > 0 {
        (bit_rate / 8 / 10 / block_align).clamp(1, max_samples)
    } else {
        (4096 / block_align).clamp(1, max_samples)
    };
    block_align << samples.ilog2()
}

/// IEC 61937 burst preamble (Pa, Pb) in the first bytes of a PCM `data` chunk.
fn spdif(data: &[u8]) -> bool {
    data.as_chunks::<2>()
        .0
        .windows(2)
        .any(|w| w[0] == [0x72, 0xf8] && w[1] == [0x1f, 0x4e])
}

fn read_at(input: &mut BufReader<Box<dyn Input>>, at: u64, len: usize) -> Result<Vec<u8>> {
    let position = input.stream_position()?;
    if at.abs_diff(position) < (16 << 10) {
        input.seek_relative(at as i64 - position as i64)?;
    } else {
        input.seek(SeekFrom::Start(at))?;
    }
    let mut data = Vec::with_capacity(len.min(1 << 20));
    input.take(len as u64).read_to_end(&mut data)?;
    Ok(data)
}

impl Demuxer for WavDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn audio_coding(&self, _stream: u32) -> AudioCoding {
        self.coding
    }

    fn audio_channel_mask(&self, _stream: u32) -> Option<u64> {
        matches!(self.body, Body::Blocks { .. }).then_some(u64::from(self.mask))
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let (block_align, samples_per_block, packet) = match &mut self.body {
            Body::Mpeg(mpeg) => return mpeg.read_packet(),
            Body::Blocks {
                block_align,
                samples_per_block,
                packet,
            } => (*block_align, *samples_per_block, *packet),
        };
        let left = self.data_end.saturating_sub(self.pos);
        // Only whole blocks: FFmpeg's decoders drop a partial one at the end.
        let size = packet.min(left) / block_align * block_align;
        if size == 0 {
            return Ok(None);
        }
        let mut data = read_at(&mut self.input, self.pos, size as usize)?;
        data.truncate(data.len() / block_align as usize * block_align as usize);
        if data.is_empty() {
            return Ok(None);
        }
        if self.aiff_swap_centers {
            // AIFF six-channel order is L Lc C R Rc S. The mixer reads L R C Lc Rc S.
            let width = block_align as usize / 6;
            for frame in data.chunks_exact_mut(block_align as usize) {
                let (left, right) = frame.split_at_mut(3 * width);
                left[width..2 * width].swap_with_slice(&mut right[..width]);
            }
        }
        let blocks = (self.pos - self.data_start) / block_align;
        let pts = i64::try_from(blocks * samples_per_block).map_err(|_| invalid("too long"))?;
        self.pos += data.len() as u64;
        Ok(Some(Packet {
            stream: 0,
            pts: Some(pts),
            dts: Some(pts),
            duration: Some((data.len() as u64 / block_align * samples_per_block) as i64),
            keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        match &mut self.body {
            Body::Mpeg(mpeg) => mpeg.seek(to, mode),
            Body::Blocks {
                block_align,
                samples_per_block,
                ..
            } => {
                let target = (to.as_secs_f64() * self.streams[0].sample_rate as f64) as u64;
                let blocks = (self.data_end - self.data_start) / *block_align;
                let block = (target / *samples_per_block).min(blocks.saturating_sub(1));
                self.pos = self.data_start + block * *block_align;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(format: &[u8], data: &[u8], data_size: u32) -> Vec<u8> {
        let mut out = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        out.extend_from_slice(&(format.len() as u32).to_le_bytes());
        out.extend_from_slice(format);
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_size.to_le_bytes());
        out.extend_from_slice(data);
        let size = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&size.to_le_bytes());
        out
    }

    fn pcm16(channels: u16, rate: u32) -> Vec<u8> {
        let mut f = 1u16.to_le_bytes().to_vec();
        f.extend_from_slice(&channels.to_le_bytes());
        f.extend_from_slice(&rate.to_le_bytes());
        f.extend_from_slice(&(rate * 2 * u32::from(channels)).to_le_bytes());
        f.extend_from_slice(&(2 * channels).to_le_bytes());
        f.extend_from_slice(&16u16.to_le_bytes());
        f
    }

    fn packets(demux: &mut WavDemuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            out.push(packet);
        }
        out
    }

    #[test]
    fn pcm_packets_are_whole_samples_in_ffmpeg_sizes() {
        let samples: Vec<u8> = (0..44100u32 * 4 + 3).map(|i| i as u8).collect();
        let mut demux =
            WavDemuxer::from_bytes(wav(&pcm16(2, 44100), &samples, samples.len() as u32)).unwrap();
        assert_eq!(demux.streams()[0].codec, Codec::Other("pcm_s16le".into()));
        assert_eq!(demux.duration().unwrap(), Duration::from_secs(1));
        let all = packets(&mut demux);
        // 44100 * 32 / 8 / 10 / 4 = 4410 samples, rounded down to 4096.
        assert_eq!(all[0].data.len(), 4096 * 4);
        let total: usize = all.iter().map(|p| p.data.len()).sum();
        assert_eq!(total, 44100 * 4);
        assert_eq!(all[1].pts, Some(4096));
        demux
            .seek(Duration::from_secs_f64(0.5), SeekMode::Keyframe)
            .unwrap();
        assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(22050));
    }

    #[test]
    fn unsized_and_oversized_data_read_to_the_end_of_the_file() {
        let samples = vec![1u8; 1000];
        for size in [0, 0xffff_ffff, 5000] {
            let mut demux = WavDemuxer::from_bytes(wav(&pcm16(1, 8000), &samples, size)).unwrap();
            let total: usize = packets(&mut demux).iter().map(|p| p.data.len()).sum();
            assert_eq!(total, 1000, "{size}");
        }
    }

    #[test]
    fn foreign_layouts_codecs_and_spdif_are_left_to_ffmpeg() {
        let mut alaw = pcm16(1, 8000);
        alaw[0] = 6;
        assert!(matches!(
            WavDemuxer::from_bytes(wav(&alaw, &[0; 16], 16)),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            WavDemuxer::from_bytes(wav(&pcm16(9, 8000), &[0; 72], 72)),
            Err(Error::Unsupported(_))
        ));
        let quad = WavDemuxer::from_bytes(wav(&pcm16(4, 8000), &[0; 64], 64)).unwrap();
        assert_eq!(quad.audio_channel_mask(0), Some(0x107));
        // WAVE_FORMAT_EXTENSIBLE stereo stating a 5.1 mask: FFmpeg plays it as plain stereo.
        let mut stereo = pcm16(2, 8000);
        stereo[0..2].copy_from_slice(&0xfffeu16.to_le_bytes());
        stereo.extend_from_slice(&22u16.to_le_bytes());
        stereo.extend_from_slice(&16u16.to_le_bytes());
        stereo.extend_from_slice(&0x3fu32.to_le_bytes());
        stereo.extend_from_slice(&1u16.to_le_bytes());
        stereo.extend_from_slice(&[0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);
        let mismatched = WavDemuxer::from_bytes(wav(&stereo, &[0; 64], 64)).unwrap();
        assert_eq!(mismatched.audio_channel_mask(0), Some(3));
        let mut burst = vec![0u8; 64];
        burst[8..12].copy_from_slice(&[0x72, 0xf8, 0x1f, 0x4e]);
        assert!(matches!(
            WavDemuxer::from_bytes(wav(&pcm16(2, 48000), &burst, 64)),
            Err(Error::Unsupported(_))
        ));
        assert!(WavDemuxer::from_bytes(b"RIFF\0\0\0\0WAVE".to_vec()).is_err());
        assert!(WavDemuxer::from_bytes(b"RIFF\0\0\0\0AVI ".to_vec()).is_err());
    }
}
