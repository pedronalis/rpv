//! Native demuxer for MPEG audio elementary streams (`.mp3`, `.mp2`, `.mp1`), following
//! FFmpeg's `mp3` reader: ID3v2 tags in front (their front cover becomes the attachment), an
//! optional Xing/Info or VBRI frame that states the frame count, the LAME tag's encoder
//! delay and padding, junk skipping before the first pair of frames and an ID3v1 or APEv2
//! tag at the end. Every packet is one frame.
//!
//! Gapless trimming is FFmpeg's: with a LAME/Lavf/Lavc tag the first `delay + 529` decoded
//! samples are dropped and output stops `padding - 529` samples before the end of the last
//! counted frame. The start is an [`AudioTrim`]; the end is a presentation end, so it also
//! holds after a seek. Without such a tag nothing is trimmed and the duration comes from the
//! frame count, or from the first frame's bit rate and the file size, as FFmpeg estimates it.
//!
//! Seeking is exact: frame positions are indexed while reading and the headers are walked
//! forward from the last known frame.

use crate::{DECODER_DELAY, Header};
use rpv_core::{
    Attachment, AudioTrim, Codec, Demuxer, Error, Packet, Rational, Result, SeekMode, StreamInfo,
    StreamKind,
};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

/// Header bits that stay the same in every frame of a stream (FFmpeg's `MP3_MASK`): sync,
/// version, layer, sample rate, channel mode and the copyright/original/emphasis flags.
const MASK: u32 = 0xfffe_0ccf;
/// Junk skipped before the first frame, as FFmpeg does.
const JUNK: u64 = 64 << 10;
/// Bytes searched for the next frame after damage before the stream is declared over.
const RESYNC: u64 = 1 << 20;

fn word(data: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(..4)?.try_into().ok()?))
}

/// A frame header that can start a stream: valid and not free format.
fn header(data: &[u8]) -> Option<(Header, u32)> {
    let header = Header::parse(data)?;
    (!header.is_free() && header.frame_size > 4).then(|| (header, word(data).unwrap()))
}

/// Whether `data` (the start of a file after its ID3v2 tags) looks like an MPEG audio
/// elementary stream: after leading zeros, two frames in a row with the same parameters, or
/// one frame that runs past the end of the probe.
pub fn probe(data: &[u8]) -> bool {
    let start = data.iter().position(|&b| b != 0).unwrap_or(data.len());
    let data = &data[start..];
    // A pair of frames, possibly after a Xing/Info/VBRI frame whose flags differ.
    let pair = |at: usize| {
        let Some((first, bits)) = data.get(at..).and_then(header) else {
            return false;
        };
        match data.get(at + first.frame_size..) {
            Some(next) if next.len() >= 4 => {
                header(next).is_some_and(|(_, w)| w & MASK == bits & MASK)
            }
            // The probe holds the whole file: a single frame.
            _ => start + data.len() < 4096,
        }
    };
    pair(0) || header(data).is_some_and(|(first, _)| pair(first.frame_size))
}

/// What the Xing/Info or VBRI frame says.
#[derive(Default)]
struct Tag {
    frames: u64,
    bytes: u64,
    /// LAME/Lavf/Lavc encoder delay and padding.
    gapless: Option<(u64, u64)>,
}

fn be32(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_be_bytes(
        data.get(at..at + 4)?.try_into().ok()?,
    )))
}

/// Reads a Xing/Info and then a VBRI header from the frame at the start of `frame`, the way
/// FFmpeg does (the Xing position ignores CRC protection). `rest` is the file length after
/// the frame header.
fn parse_tag(frame: &[u8], header: &Header, rest: u64) -> Tag {
    let mut tag = Tag::default();
    let offset = 4 + match (header.lsf(), header.channels == 1) {
        (false, false) => 32,
        (false, true) | (true, false) => 17,
        (true, true) => 9,
    };
    if let Some(magic) = frame.get(offset..offset + 4)
        && (magic == b"Xing" || magic == b"Info")
        && let Some(flags) = be32(frame, offset + 4)
    {
        let mut at = offset + 8;
        if flags & 1 != 0 {
            tag.frames = be32(frame, at).unwrap_or(0);
            at += 4;
        }
        if flags & 2 != 0 {
            tag.bytes = be32(frame, at).unwrap_or(0);
            at += 4;
        }
        if rest > 0 && tag.bytes > 0 {
            let (min, max) = (rest.min(tag.bytes), rest.max(tag.bytes));
            if rest > tag.bytes && max - min > min >> 4 {
                // A concatenation of files: the count only covers the first.
                tag.frames = 0;
            }
        }
        if flags & 4 != 0 {
            at += 100;
        }
        if flags & 8 != 0 {
            at += 4;
        }
        let version = frame.get(at..at + 4);
        let delays = at + 9 + 1 + 1 + 4 + 2 + 2 + 1 + 1;
        if matches!(version, Some(b"LAME" | b"Lavf" | b"Lavc"))
            && let Some(value) = frame.get(delays..delays + 3)
        {
            let value = u64::from(u32::from_be_bytes([0, value[0], value[1], value[2]]));
            tag.gapless = Some((value >> 12, value & 0xfff));
        }
    }
    if frame.get(36..40) == Some(b"VBRI") && frame.get(40..42) == Some(&[0, 1]) {
        tag.bytes = be32(frame, 46).unwrap_or(0);
        tag.frames = be32(frame, 50).unwrap_or(0);
    }
    tag
}

pub struct Mp3Demuxer {
    input: BufReader<Box<dyn Input>>,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    /// The first frame's header word, masked: every frame must agree with it.
    bits: u32,
    samples_per_frame: u64,
    audio_end: u64,
    trim: AudioTrim,
    end: Option<i64>,
    duration: Option<Duration>,
    /// Position of every frame read or walked so far, from the first audio frame.
    index: Vec<u64>,
    /// Frame number and position of the next packet.
    frame: u64,
    pos: u64,
}

impl Mp3Demuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_input(Box::new(std::fs::File::open(path)?))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_input(Box::new(std::io::Cursor::new(data)))
    }

    /// MPEG audio stored in another container's byte range, such as a WAV `data` chunk: no
    /// tags are read and nothing is trimmed, as FFmpeg's parser does there. The duration is
    /// the container's.
    pub fn embedded<R: Read + Seek + Send + 'static>(
        input: R,
        start: u64,
        end: u64,
        duration: Option<Duration>,
    ) -> Result<Self> {
        let mut demux = Self::build(Box::new(input), Some((start, end)))?;
        demux.duration = duration;
        Ok(demux)
    }

    fn from_input(input: Box<dyn Input>) -> Result<Self> {
        Self::build(input, None)
    }

    fn build(input: Box<dyn Input>, range: Option<(u64, u64)>) -> Result<Self> {
        let mut input = BufReader::with_capacity(64 << 10, input);
        let length = input.seek(SeekFrom::End(0))?;
        if let Some((start, end)) = range {
            return Self::frames(
                input,
                start,
                end.min(length),
                length,
                Tag::default(),
                Vec::new(),
            );
        }
        let mut at = 0u64;
        let mut attachments = Vec::new();
        loop {
            let head = read_at(&mut input, at, 10)?;
            let Some(size) = rpv_core::cover::id3v2_size(&head) else {
                break;
            };
            if attachments.is_empty() {
                attachments.extend(rpv_core::cover::id3v2_at(&mut input, at));
            }
            at += size as u64;
        }
        let audio_end = audio_end(&mut input, at, length)?;
        // FFmpeg reads the tag frame right after the ID3v2 tags, without skipping junk.
        let mut tag = Tag::default();
        let first = read_at(&mut input, at, 4)?;
        if let Some((frame_header, _)) = header(&first)
            && frame_header.layer == 3
        {
            let frame = read_at(&mut input, at, frame_header.frame_size.min(4096))?;
            tag = parse_tag(&frame, &frame_header, length.saturating_sub(at + 4));
            if tag.frames > 0 || tag.bytes > 0 {
                at += frame_header.frame_size as u64;
            } else {
                tag = Tag::default();
            }
        }
        Self::frames(input, at, audio_end, length, tag, attachments)
    }

    fn frames(
        mut input: BufReader<Box<dyn Input>>,
        at: u64,
        audio_end: u64,
        length: u64,
        tag: Tag,
        attachments: Vec<Attachment>,
    ) -> Result<Self> {
        // The first frame followed by a frame with the same parameters.
        let mut found = None;
        let window = read_at(
            &mut input,
            at,
            (JUNK + 8192).min(audio_end.saturating_sub(at)) as usize,
        )?;
        for skip in 0..JUNK.min(window.len() as u64) as usize {
            let Some((frame, bits)) = header(&window[skip..]) else {
                continue;
            };
            let next = skip + frame.frame_size;
            let follows = match window.get(next..) {
                Some(rest) if rest.len() >= 4 => {
                    header(rest).is_some_and(|(_, w)| w & MASK == bits & MASK)
                }
                _ => at + next as u64 >= audio_end,
            };
            if follows {
                found = Some((at + skip as u64, frame, bits));
                break;
            }
        }
        let Some((start, first, bits)) = found else {
            // The probe guessed: let FFmpeg try.
            return Err(Error::Unsupported(
                "MPEG audio without two consecutive frames".into(),
            ));
        };
        let rate = first.sample_rate;
        let spf = first.samples_per_frame as u64;
        let (delay, padding) = tag.gapless.unwrap_or((0, 0));
        let duration = if tag.frames > 0 {
            let samples = (tag.frames * spf).saturating_sub(delay + padding);
            Some(Duration::from_secs_f64(samples as f64 / f64::from(rate)))
        } else {
            // FFmpeg's estimate: the bytes from the first frame to the end of the file at the
            // first frame's bit rate.
            let bits = (length - start) as f64 * 8.0;
            Some(Duration::from_secs_f64(
                bits / (f64::from(first.bitrate) * 1000.0),
            ))
        };
        let trim = match tag.gapless {
            Some((delay, padding)) => AudioTrim {
                start: delay + DECODER_DELAY,
                end: (tag.frames > 0)
                    .then(|| (tag.frames * spf + DECODER_DELAY).saturating_sub(padding)),
            },
            None => AudioTrim {
                start: 0,
                end: None,
            },
        };
        let codec = match first.layer {
            1 => Codec::Other("mp1".into()),
            2 => Codec::Mp2,
            _ => Codec::Mp3,
        };
        let end = trim.end.map(|end| end as i64);
        Ok(Self {
            input,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec,
                time_base: Rational {
                    num: 1,
                    den: i64::from(rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: Vec::new(),
                width: 0,
                height: 0,
                sample_rate: rate,
                channels: first.channels,
            }],
            attachments,
            bits: bits & MASK,
            samples_per_frame: spf,
            audio_end,
            trim,
            end,
            duration,
            index: vec![start],
            frame: 0,
            pos: start,
        })
    }

    /// Size of the frame at `pos` when it continues the stream.
    fn frame_at(&mut self, pos: u64) -> Result<Option<usize>> {
        if pos + 4 > self.audio_end {
            return Ok(None);
        }
        let data = read_at(&mut self.input, pos, 4)?;
        Ok(header(&data)
            .filter(|(_, bits)| bits & MASK == self.bits)
            .map(|(h, _)| h.frame_size))
    }

    /// The next frame at or after `from` whose successor also continues the stream.
    fn resync(&mut self, from: u64) -> Result<Option<(u64, usize)>> {
        let until = (from + RESYNC).min(self.audio_end);
        let mut at = from;
        while at < until {
            let chunk = read_at(
                &mut self.input,
                at,
                ((until - at).min(64 << 10) + 3) as usize,
            )?;
            for offset in 0..chunk.len().saturating_sub(3) {
                let Some((frame, bits)) = header(&chunk[offset..]) else {
                    continue;
                };
                if bits & MASK != self.bits {
                    continue;
                }
                let pos = at + offset as u64;
                let next = pos + frame.frame_size as u64;
                if next >= self.audio_end || self.frame_at(next)?.is_some() {
                    return Ok(Some((pos, frame.frame_size)));
                }
            }
            at += chunk.len().saturating_sub(3).max(1) as u64;
        }
        Ok(None)
    }

    /// Position and size of the next frame, resynchronizing after damage.
    fn locate(&mut self) -> Result<Option<(u64, usize)>> {
        if self.pos >= self.audio_end {
            return Ok(None);
        }
        Ok(match self.frame_at(self.pos)? {
            Some(size) => Some((self.pos, size)),
            None => self.resync(self.pos + 1)?,
        })
    }
}

fn read_at(input: &mut BufReader<Box<dyn Input>>, at: u64, len: usize) -> Result<Vec<u8>> {
    let position = input.stream_position()?;
    if at.abs_diff(position) < (16 << 10) {
        input.seek_relative(at as i64 - position as i64)?;
    } else {
        input.seek(SeekFrom::Start(at))?;
    }
    let mut data = Vec::with_capacity(len);
    input.take(len as u64).read_to_end(&mut data)?;
    Ok(data)
}

/// Where frames end: before an ID3v1 tag and an APEv2 tag at the end of the file.
fn audio_end(input: &mut BufReader<Box<dyn Input>>, first: u64, length: u64) -> Result<u64> {
    let mut end = length;
    if end >= first + 128 && read_at(input, end - 128, 3)? == b"TAG" {
        end -= 128;
    }
    if end >= first + 32 {
        let footer = read_at(input, end - 32, 32)?;
        if footer.len() == 32 && &footer[..8] == b"APETAGEX" {
            let size = u64::from(u32::from_le_bytes(footer[12..16].try_into().unwrap()));
            let header = u32::from_le_bytes(footer[20..24].try_into().unwrap()) & (1 << 31) != 0;
            let total = size + if header { 32 } else { 0 };
            if total <= end - first {
                end -= total;
            }
        }
    }
    Ok(end)
}

impl Demuxer for Mp3Demuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn audio_trim(&self, _stream: u32) -> Option<AudioTrim> {
        Some(self.trim)
    }

    fn audio_presentation_end(&self, _stream: u32) -> Option<i64> {
        self.end
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some((pos, size)) = self.locate()? else {
            self.pos = self.audio_end;
            return Ok(None);
        };
        // A frame cut by the end of the file is still decoded, as FFmpeg's parser flushes it.
        let size = (size as u64).min(self.audio_end - pos) as usize;
        let data = read_at(&mut self.input, pos, size)?;
        if self.frame as usize == self.index.len() {
            self.index.push(pos);
        }
        let pts = (self.frame * self.samples_per_frame) as i64;
        self.frame += 1;
        self.pos = pos + data.len() as u64;
        Ok(Some(Packet {
            stream: 0,
            pts: Some(pts),
            dts: Some(pts),
            duration: Some(self.samples_per_frame as i64),
            keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let rate = f64::from(self.streams[0].sample_rate);
        let target = ((to.as_secs_f64() * rate) as u64 / self.samples_per_frame) as usize;
        // Walk the headers from the last indexed frame up to the target.
        while self.index.len() <= target {
            let last = *self.index.last().unwrap();
            let Some(size) = self.frame_at(last)? else {
                break;
            };
            let next = last + size as u64;
            let next = match self.frame_at(next)? {
                Some(_) => next,
                None => match self.resync(next)? {
                    Some((pos, _)) => pos,
                    None => break,
                },
            };
            self.index.push(next);
        }
        let frame = target.min(self.index.len() - 1);
        self.frame = frame as u64;
        self.pos = self.index[frame];
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINE: &[u8] = include_bytes!("../tests/data/sine.mp3");

    fn packets(demux: &mut Mp3Demuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            out.push(packet);
        }
        out
    }

    #[test]
    fn every_packet_is_one_whole_frame() {
        let mut demux = Mp3Demuxer::from_bytes(SINE.to_vec()).unwrap();
        let all = packets(&mut demux);
        assert!(all.len() > 10);
        for (index, packet) in all.iter().enumerate() {
            let header = Header::parse(&packet.data).unwrap();
            assert_eq!(packet.data.len(), header.frame_size);
            assert_eq!(packet.pts, Some((index * header.samples_per_frame) as i64));
        }
    }

    #[test]
    fn seeking_lands_on_the_frame_holding_the_target() {
        let mut demux = Mp3Demuxer::from_bytes(SINE.to_vec()).unwrap();
        let rate = f64::from(demux.streams()[0].sample_rate);
        let all = {
            let mut fresh = Mp3Demuxer::from_bytes(SINE.to_vec()).unwrap();
            packets(&mut fresh)
        };
        for index in [7, 3, 0, all.len() - 1] {
            let pts = all[index].pts.unwrap();
            let middle = (pts + all[index].duration.unwrap() / 2) as f64 / rate;
            demux
                .seek(Duration::from_secs_f64(middle), SeekMode::Keyframe)
                .unwrap();
            let packet = demux.read_packet().unwrap().unwrap();
            assert_eq!(packet.pts, Some(pts));
            assert_eq!(packet.data, all[index].data);
        }
    }

    #[test]
    fn junk_damage_and_tags_are_skipped() {
        let mut data = vec![0u8; 100];
        data.extend_from_slice(SINE);
        let reference = packets(&mut Mp3Demuxer::from_bytes(SINE.to_vec()).unwrap());
        // Damage the sync word of the third frame.
        let third: usize = 100 + reference[..2].iter().map(|p| p.data.len()).sum::<usize>();
        let skip = SINE
            .windows(4)
            .position(|w| Header::parse(w).is_some())
            .unwrap();
        data[third + skip] = 0;
        data.extend_from_slice(b"TAG");
        data.extend_from_slice(&[0xff; 125]);
        let got = packets(&mut Mp3Demuxer::from_bytes(data).unwrap());
        assert_eq!(got.len(), reference.len() - 1);
        assert_eq!(got.last().unwrap().data, reference.last().unwrap().data);
        assert!(probe(SINE) || probe(&SINE[skip..]));
        assert!(!probe(b"fLaC\0\0\0\x22"));
        assert!(Mp3Demuxer::from_bytes(vec![0; 4096]).is_err());
    }
}
