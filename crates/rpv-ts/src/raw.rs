//! Native demuxer for raw elementary audio files: ADTS AAC (`.aac`), AC-3 and E-AC-3
//! (`.ac3`, `.eac3`, `.ec3`) and DTS (`.dts`), core alone or followed by DTS-HD extension
//! substreams.
//!
//! Frame lengths come from the header parsers the transport stream splitter uses. Packets
//! match FFmpeg's raw demuxers with their parsers: one ADTS frame with its header, one AC-3 or
//! independent E-AC-3 frame together with the dependent frames after it, one DTS core frame
//! together with the extension substreams after it. ID3v2 tags in front are skipped (their
//! front cover becomes the attachment), as are ID3v1/APEv2 tags at the end and damage in the
//! middle.
//!
//! Timestamps count samples from the first frame. Frame positions are indexed while reading
//! and the headers are walked forward to seek further. The duration is estimated from the
//! bytes per sample of the first frames, as FFmpeg estimates it from the bit rate.

use crate::split::{self, Kind};
use rpv_core::*;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

/// The elementary stream a raw file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawKind {
    Adts,
    /// AC-3 or E-AC-3; both share the sync word and the decoder.
    Ac3,
    Dts,
}

/// One packet's worth of frames at a position.
#[derive(Clone, Copy, Debug)]
struct Frame {
    size: usize,
    samples: u32,
    rate: u32,
    eac3: bool,
}

/// Bytes read to parse one frame header (the E-AC-3 BSI is the longest).
const HEAD: usize = 128;
/// Bytes examined when probing and estimating the duration.
const PROBE: usize = 256 << 10;
/// Consecutive frames that make a stream.
const PROBE_FRAMES: usize = 4;
/// Bytes searched for the next frame after damage before the stream is declared over.
const RESYNC: u64 = 1 << 20;
/// Continuation frames (E-AC-3 dependent frames, DTS extension substreams) one packet holds.
const CONTINUATIONS: usize = 8;
const EXSS_SYNC: [u8; 4] = [0x64, 0x58, 0x20, 0x25];
const ADTS_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];
const DTS_RATES: [u32; 16] = [
    0, 8_000, 16_000, 32_000, 0, 0, 11_025, 22_050, 44_100, 0, 0, 12_000, 24_000, 48_000, 96_000,
    192_000,
];

fn quick_sync(kind: RawKind, b: &[u8]) -> bool {
    match kind {
        RawKind::Adts => b.len() >= 2 && b[0] == 0xff && b[1] & 0xf6 == 0xf0,
        RawKind::Ac3 => b.starts_with(&[0x0b, 0x77]),
        RawKind::Dts => b.starts_with(&[0x7f, 0xfe, 0x80, 0x01]),
    }
}

/// The frame starting `b`, without continuations.
fn unit(kind: RawKind, b: &[u8]) -> Option<Frame> {
    if !quick_sync(kind, b) {
        return None;
    }
    match kind {
        RawKind::Adts => {
            let size = split::frame_size_for(Kind::Adts, b)?;
            let rate = *ADTS_RATES.get(usize::from((b[2] >> 2) & 0x0f))?;
            // A frame with a CRC has a 9-byte header.
            let header = if b[1] & 1 == 0 { 9 } else { 7 };
            let blocks = u32::from(b[6] & 3) + 1;
            (size > header).then_some(Frame {
                size,
                samples: 1024 * blocks,
                rate,
                eac3: false,
            })
        }
        RawKind::Ac3 => {
            let header = rpv_ac3::parse_header(b).ok()?;
            (header.frame_size >= 8 && header.sample_rate > 0).then_some(Frame {
                size: header.frame_size,
                samples: header.num_blocks as u32 * 256,
                rate: header.sample_rate,
                eac3: header.eac3,
            })
        }
        RawKind::Dts => {
            // FFmpeg rejects core frames shorter than 96 bytes.
            let size = split::frame_size_for(Kind::Dts, b).filter(|&size| size >= 96)?;
            let blocks = ((u32::from(b[4]) & 1) << 6 | u32::from(b[5]) >> 2) + 1;
            // FFmpeg's parser accepts 8 to 128 blocks of 32 samples.
            let rate = *DTS_RATES.get(usize::from((b.get(8)? >> 2) & 0x0f))?;
            (blocks >= 8 && rate > 0).then_some(Frame {
                size,
                samples: blocks * 32,
                rate,
                eac3: false,
            })
        }
    }
}

/// Length of the DTS-HD extension substream starting `b`.
fn exss_size(b: &[u8]) -> Option<usize> {
    if b.get(..4)? != EXSS_SYNC {
        return None;
    }
    // After the sync word: 8 user bits, then a 2-bit index, the header size type and the
    // header and frame sizes, 8 and 16 bits or 12 and 20 bits wide.
    let bits = u64::from_be_bytes(b.get(5..13)?.try_into().ok()?);
    let (header, frame) = if bits >> 61 & 1 == 1 {
        (12, 20)
    } else {
        (8, 16)
    };
    let size = (bits >> (61 - header - frame) & ((1 << frame) - 1)) as usize + 1;
    (size > 16).then_some(size)
}

/// The packet starting at offset 0, with the continuation frames that follow it; `head(at)`
/// gives up to `HEAD` bytes at offset `at`.
fn group(kind: RawKind, mut head: impl FnMut(usize) -> Vec<u8>) -> Option<Frame> {
    let mut frame = unit(kind, &head(0))?;
    for _ in 0..CONTINUATIONS {
        let next = head(frame.size);
        let extra = match kind {
            RawKind::Adts => None,
            RawKind::Ac3 => rpv_ac3::parse_header(&next)
                .ok()
                .filter(|h| h.eac3 && h.frame_type == 1 && h.frame_size >= 8)
                .map(|h| {
                    frame.eac3 = true;
                    h.frame_size
                }),
            RawKind::Dts => exss_size(&next),
        };
        match extra {
            Some(size) => frame.size += size,
            None => break,
        }
    }
    Some(frame)
}

fn group_in(kind: RawKind, data: &[u8], at: usize) -> Option<Frame> {
    group(kind, |offset| {
        let start = (at + offset).min(data.len());
        data[start..(start + HEAD).min(data.len())].to_vec()
    })
}

/// The frames from `at` in `data`, stopping at damage or at the end.
fn chain(kind: RawKind, data: &[u8], mut at: usize) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Some(frame) = group_in(kind, data, at) {
        if at + frame.size > data.len() {
            break;
        }
        at += frame.size;
        frames.push(frame);
    }
    frames
}

fn read_at(input: &mut BufReader<std::fs::File>, at: u64, len: usize) -> Result<Vec<u8>> {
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
fn audio_end(input: &mut BufReader<std::fs::File>, first: u64, length: u64) -> Result<u64> {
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

/// The kind, the offset of the first frame and the probe window from there, when `path` is a
/// raw ADTS, AC-3/E-AC-3 or DTS stream: after ID3v2 tags and leading zeros,
/// `PROBE_FRAMES` frames in a row, or every frame up to the end of a shorter file.
fn sniff(input: &mut BufReader<std::fs::File>) -> Result<Option<(RawKind, u64, Vec<u8>)>> {
    let mut at = 0u64;
    loop {
        let head = read_at(input, at, 10)?;
        match rpv_core::cover::id3v2_size(&head) {
            Some(size) => at += size as u64,
            None => break,
        }
    }
    let mut window = read_at(input, at, PROBE)?;
    let whole = window.len() < PROBE;
    let zeros = window.iter().take(64).take_while(|&&b| b == 0).count();
    window.drain(..zeros);
    for kind in [RawKind::Adts, RawKind::Ac3, RawKind::Dts] {
        let frames = chain(kind, &window, 0);
        let used: usize = frames.iter().map(|f| f.size).sum();
        // Every frame of a stream shares the sample rate.
        let steady = frames.windows(2).all(|pair| pair[0].rate == pair[1].rate);
        if steady
            && (frames.len() >= PROBE_FRAMES || whole && !frames.is_empty() && used == window.len())
        {
            return Ok(Some((kind, at + zeros as u64, window)));
        }
    }
    Ok(None)
}

/// Whether `path` holds a raw ADTS AAC, AC-3/E-AC-3 or DTS elementary stream.
pub fn probe(path: &Path) -> Result<Option<RawKind>> {
    let mut input = BufReader::new(std::fs::File::open(path)?);
    Ok(sniff(&mut input)?.map(|(kind, ..)| kind))
}

pub struct RawAudioDemuxer {
    input: BufReader<std::fs::File>,
    kind: RawKind,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    duration: Option<Duration>,
    end: u64,
    /// Sample rate of the first frame: the time base is its reciprocal.
    rate: u32,
    /// Position and timestamp of every frame read or walked so far, in order.
    index: Vec<(u64, i64)>,
    pos: u64,
    pts: i64,
}

impl RawAudioDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        let mut input = BufReader::with_capacity(64 << 10, std::fs::File::open(path)?);
        let Some((kind, start, window)) = sniff(&mut input)? else {
            return Err(Error::Unsupported(
                "not a raw ADTS, AC-3 or DTS stream".into(),
            ));
        };
        let attachments = if start > 0 {
            rpv_core::cover::id3v2_at(&mut input, 0)
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        let length = input.seek(SeekFrom::End(0))?;
        let end = audio_end(&mut input, start, length)?;
        let frames = chain(kind, &window, 0);
        let first = frames[0];
        let codec = match kind {
            RawKind::Adts => Codec::Aac,
            RawKind::Ac3 if frames.iter().any(|f| f.eac3) => Codec::Eac3,
            RawKind::Ac3 => Codec::Ac3,
            RawKind::Dts => Codec::Dts,
        };
        let channels = rpv_probe::probe(&codec, &window).info.channels;
        let (bytes, seconds) = frames.iter().fold((0u64, 0f64), |(b, s), f| {
            (
                b + f.size as u64,
                s + f64::from(f.samples) / f64::from(f.rate),
            )
        });
        let duration = (bytes > 0)
            .then(|| Duration::from_secs_f64((end - start) as f64 * seconds / bytes as f64));
        Ok(Self {
            input,
            kind,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec,
                time_base: Rational {
                    num: 1,
                    den: i64::from(first.rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: Vec::new(),
                width: 0,
                height: 0,
                sample_rate: first.rate,
                channels,
            }],
            attachments,
            duration,
            end,
            rate: first.rate,
            index: vec![(start, 0)],
            pos: start,
            pts: 0,
        })
    }

    pub fn kind(&self) -> RawKind {
        self.kind
    }

    /// The packet at `pos`, when one starts there.
    fn frame_at(&mut self, pos: u64) -> Result<Option<Frame>> {
        if pos >= self.end {
            return Ok(None);
        }
        let mut failed = None;
        let (input, end) = (&mut self.input, self.end);
        let frame = group(self.kind, |offset| {
            let at = pos + offset as u64;
            let len = (end.saturating_sub(at) as usize).min(HEAD);
            read_at(input, at, len).unwrap_or_else(|error| {
                failed.get_or_insert(error);
                Vec::new()
            })
        });
        match failed {
            Some(error) => Err(error),
            None => Ok(frame),
        }
    }

    /// The next packet at or after `from` that is followed by another one or by the end.
    fn resync(&mut self, from: u64) -> Result<Option<(u64, Frame)>> {
        let until = (from + RESYNC).min(self.end);
        let mut at = from;
        while at < until {
            let chunk = read_at(
                &mut self.input,
                at,
                ((until - at).min(64 << 10) + 3) as usize,
            )?;
            for offset in 0..chunk.len().saturating_sub(3) {
                if !quick_sync(self.kind, &chunk[offset..]) {
                    continue;
                }
                let pos = at + offset as u64;
                let Some(frame) = self.frame_at(pos)? else {
                    continue;
                };
                let next = pos + frame.size as u64;
                if next == self.end || next < self.end && self.frame_at(next)?.is_some() {
                    return Ok(Some((pos, frame)));
                }
            }
            at += chunk.len().saturating_sub(3).max(1) as u64;
        }
        Ok(None)
    }

    /// The next whole packet at or after `pos`.
    fn locate(&mut self, pos: u64) -> Result<Option<(u64, Frame)>> {
        let found = match self.frame_at(pos)? {
            Some(frame) => Some((pos, frame)),
            None if pos < self.end => self.resync(pos + 1)?,
            None => None,
        };
        // A packet cut by the end of the file is dropped.
        Ok(found.filter(|(pos, frame)| pos + frame.size as u64 <= self.end))
    }

    /// Samples of `frame` in the time base.
    fn ticks(&self, frame: &Frame) -> i64 {
        if frame.rate == self.rate {
            i64::from(frame.samples)
        } else {
            (u64::from(frame.samples) * u64::from(self.rate) / u64::from(frame.rate)) as i64
        }
    }
}

impl Demuxer for RawAudioDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some((pos, frame)) = self.locate(self.pos)? else {
            self.pos = self.end;
            return Ok(None);
        };
        let data = read_at(&mut self.input, pos, frame.size)?;
        if data.len() < frame.size {
            self.pos = self.end;
            return Ok(None);
        }
        let pts = self.pts;
        let duration = self.ticks(&frame);
        if self.index.last().is_some_and(|&(last, _)| pos > last) {
            self.index.push((pos, pts));
        }
        self.pos = pos + frame.size as u64;
        self.pts += duration;
        Ok(Some(Packet {
            stream: 0,
            pts: Some(pts),
            dts: Some(pts),
            duration: Some(duration),
            keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let target = (to.as_secs_f64() * f64::from(self.rate)) as i64;
        // Walk the headers from the last indexed packet up to the target.
        loop {
            let (last, pts) = *self.index.last().unwrap();
            let Some(frame) = self.frame_at(last)? else {
                break;
            };
            let next_pts = pts + self.ticks(&frame);
            if next_pts > target {
                break;
            }
            match self.locate(last + frame.size as u64)? {
                Some((next, _)) => self.index.push((next, next_pts)),
                None => break,
            }
        }
        let at = self.index.partition_point(|&(_, pts)| pts <= target).max(1) - 1;
        (self.pos, self.pts) = self.index[at];
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An ADTS frame of `size` bytes at 48 kHz stereo, without CRC.
    fn adts(size: usize) -> Vec<u8> {
        let mut frame = vec![0u8; size];
        frame[..7].copy_from_slice(&[
            0xff,
            0xf1,
            0x4c,
            0x80 | (size >> 11) as u8,
            (size >> 3) as u8,
            ((size & 7) << 5) as u8 | 0x1f,
            0xfc,
        ]);
        frame
    }

    fn file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("rpv-raw-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn adts_frames_become_packets_with_sample_timestamps() {
        let mut bytes = Vec::new();
        for size in [200, 210, 220, 230, 240, 250] {
            bytes.extend(adts(size));
        }
        let path = file("adts.aac", &bytes);
        assert_eq!(probe(&path).unwrap(), Some(RawKind::Adts));
        let mut demux = RawAudioDemuxer::open(&path).unwrap();
        let mut packets = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            packets.push(packet);
        }
        assert_eq!(demux.streams()[0].sample_rate, 48_000);
        assert_eq!(demux.streams()[0].channels, 2);
        assert_eq!(packets.len(), 6);
        assert_eq!(packets[3].data, adts(230));
        assert_eq!(packets[3].pts, Some(3 * 1024));
        demux
            .seek(
                Duration::from_secs_f64(4100.0 / 48_000.0),
                SeekMode::Keyframe,
            )
            .unwrap();
        assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(4 * 1024));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn damage_tags_and_a_cut_end_are_skipped() {
        let mut bytes = b"ID3\x03\0\0\0\0\0\x05xxxxx".to_vec();
        for _ in 0..7 {
            bytes.extend(adts(300));
        }
        // Break the fifth frame's sync; the cut frame at the end is dropped.
        bytes[15 + 1200] = 0;
        bytes.extend(&adts(300)[..100]);
        let path = file("damaged.aac", &bytes);
        let mut demux = RawAudioDemuxer::open(&path).unwrap();
        let mut count = 0;
        while let Some(packet) = demux.read_packet().unwrap() {
            assert_eq!(packet.data, adts(300));
            count += 1;
        }
        assert_eq!(count, 6);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn lone_sync_words_are_not_a_stream() {
        let mut bytes = vec![0x55u8; 8000];
        bytes[..7].copy_from_slice(&adts(300)[..7]);
        bytes[300..302].copy_from_slice(&[0x0b, 0x77]);
        let path = file("noise.bin", &bytes);
        assert_eq!(probe(&path).unwrap(), None);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn extension_substream_sizes() {
        // Index 0, narrow sizes: header 0x0f + 1, frame 0x1234 + 1.
        let narrow = [&EXSS_SYNC[..], &[0, 0x01, 0xe2, 0x46, 0x80, 0, 0, 0, 0]].concat();
        assert_eq!(exss_size(&narrow), Some(0x1235));
        // Index 1, wide sizes: header 0x0ab + 1, frame 0x12345 + 1.
        let wide = [&EXSS_SYNC[..], &[0, 0x61, 0x56, 0x24, 0x68, 0xa0, 0, 0, 0]].concat();
        assert_eq!(exss_size(&wide), Some(0x12346));
        assert_eq!(
            exss_size(&[0x7f, 0xfe, 0x80, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            None
        );
    }
}
