//! Native `.flac` demuxer, following FFmpeg's `flac` reader and FLAC parser: an optional
//! ID3v2 tag, the `fLaC` marker and its metadata blocks (STREAMINFO, SEEKTABLE,
//! VORBIS_COMMENT, PICTURE), then one packet per frame.
//!
//! A frame ends where the next frame header starts. A candidate header must pass its CRC-8,
//! match the stream's channels, depth and rate, and continue the frame (or sample) numbering;
//! the bytes up to it must then pass the frame's CRC-16. Damaged frames fall back to the first
//! header that continues the numbering, then to any valid header. Timestamps come from the
//! header numbers, so a frame keeps its time even after a gap.
//!
//! Seeking narrows the byte range with the SEEKTABLE when there is one, bisects on verified
//! frame headers and then walks frame by frame to the one holding the target sample.

use crate::bits::crc8;
use rpv_core::{
    Attachment, Codec, Demuxer, Error, Packet, Rational, Result, SeekMode, StreamInfo, StreamKind,
};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

/// Largest metadata block read into memory; a larger SEEKTABLE or comment is skipped.
const MAX_BLOCK: usize = 16 << 20;
/// Largest frame searched before giving up on finding its end: 65535 samples of eight
/// verbatim 32 bit channels plus headers.
const MAX_FRAME: u64 = 2 << 20;
/// Bisection stops when the byte range is this small and walks frames from there.
const LINEAR_SPAN: u64 = 64 << 10;
/// Bytes searched for the first frame or after damage before the stream is declared over.
const RESYNC_SPAN: u64 = 4 << 20;

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("FLAC file: {message}"))
}

const CRC16: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn crc16_update(crc: u16, byte: u8) -> u16 {
    (crc << 8) ^ CRC16[usize::from((crc >> 8) as u8 ^ byte)]
}

/// The fields of a frame header the demuxer needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    variable: bool,
    /// Frame number (fixed blocking) or first sample number (variable blocking).
    number: u64,
    block: u32,
}

/// Stream parameters a frame header must agree with.
#[derive(Clone, Copy)]
struct Params {
    channels: u16,
    bits: u32,
    rate: u32,
    max_block: u32,
    variable: Option<bool>,
}

const BLOCK_SIZES: [u32; 16] = [
    0, 192, 576, 1152, 2304, 4608, 0, 0, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768,
];
const SAMPLE_RATES: [u32; 12] = [
    0, 88200, 176400, 192000, 8000, 16000, 22050, 24000, 32000, 44100, 48000, 96000,
];
const SAMPLE_SIZES: [u32; 8] = [0, 8, 12, 0, 16, 20, 24, 32];

/// Parses and validates the frame header at the start of `data`.
fn parse_header(data: &[u8], params: &Params) -> Option<Header> {
    if data.len() < 6 || data[0] != 0xff || data[1] & 0xfe != 0xf8 {
        return None;
    }
    let variable = data[1] & 1 != 0;
    if params.variable.is_some_and(|v| v != variable) {
        return None;
    }
    let block_code = data[2] >> 4;
    let rate_code = data[2] & 15;
    let assignment = data[3] >> 4;
    let size_code = (data[3] >> 1) & 7;
    if block_code == 0 || rate_code == 15 || assignment > 10 || size_code == 3 || data[3] & 1 != 0 {
        return None;
    }
    let channels = if assignment < 8 { assignment + 1 } else { 2 };
    if u16::from(channels) != params.channels {
        return None;
    }
    let bits = SAMPLE_SIZES[usize::from(size_code)];
    if bits != 0 && bits != params.bits {
        return None;
    }
    let mut at = 4;
    let first = data[at];
    at += 1;
    let mut number = if first & 0x80 == 0 {
        u64::from(first)
    } else {
        let ones = (!first).leading_zeros() as usize;
        if !(2..=7).contains(&ones) || (!variable && ones > 6) {
            return None;
        }
        let mut value = u64::from(first & (0xff >> ones));
        for _ in 1..ones {
            let byte = *data.get(at)?;
            if byte & 0xc0 != 0x80 {
                return None;
            }
            value = (value << 6) | u64::from(byte & 0x3f);
            at += 1;
        }
        value
    };
    let block = match block_code {
        6 => {
            at += 1;
            u32::from(*data.get(at - 1)?) + 1
        }
        7 => {
            at += 2;
            u32::from(u16::from_be_bytes([*data.get(at - 2)?, *data.get(at - 1)?])) + 1
        }
        code => BLOCK_SIZES[usize::from(code)],
    };
    if block > params.max_block {
        return None;
    }
    let rate = match rate_code {
        0 => params.rate,
        12 => {
            at += 1;
            u32::from(*data.get(at - 1)?) * 1000
        }
        13 => {
            at += 2;
            u32::from(u16::from_be_bytes([*data.get(at - 2)?, *data.get(at - 1)?]))
        }
        14 => {
            at += 2;
            u32::from(u16::from_be_bytes([*data.get(at - 2)?, *data.get(at - 1)?])) * 10
        }
        code => SAMPLE_RATES[usize::from(code)],
    };
    if rate != params.rate {
        return None;
    }
    if crc8(data.get(..at)?) != *data.get(at)? {
        return None;
    }
    if !variable {
        number &= (1 << 31) - 1;
    }
    Some(Header {
        variable,
        number,
        block,
    })
}

/// Bytes of the file cached around the read position.
struct Window {
    input: Box<dyn Input>,
    length: u64,
    start: u64,
    data: Vec<u8>,
}

impl Window {
    /// Makes the cache cover `at..end` (clipped to the file) and returns that slice.
    fn get(&mut self, at: u64, end: u64) -> Result<&[u8]> {
        let end = end.min(self.length);
        if at > end {
            return Ok(&[]);
        }
        let cached_end = self.start + self.data.len() as u64;
        if at < self.start || at > cached_end {
            self.start = at;
            self.data.clear();
            self.input.seek(SeekFrom::Start(at))?;
        } else if at - self.start > (1 << 20) {
            self.data.drain(..(at - self.start) as usize);
            self.start = at;
        }
        let cached_end = self.start + self.data.len() as u64;
        if end > cached_end {
            self.input.seek(SeekFrom::Start(cached_end))?;
            let want = (end - cached_end).max(64 << 10);
            let got = (&mut self.input).take(want).read_to_end(&mut self.data)?;
            if (got as u64) < end - cached_end {
                // The file shrank under us: never index past what was read.
                self.length = self.start + self.data.len() as u64;
            }
        }
        let from = (at - self.start) as usize;
        let to = (end.min(self.length) - self.start) as usize;
        Ok(&self.data[from..to.max(from)])
    }
}

/// One frame located in the file.
#[derive(Clone, Copy, Debug)]
struct Frame {
    pos: u64,
    end: u64,
    sample: u64,
    block: u32,
}

pub struct FlacDemuxer {
    window: Window,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    params: Params,
    /// Samples per frame of a fixed-blocking stream; frame numbers count in these.
    fixed_block: u64,
    first: u64,
    audio_end: u64,
    seek_points: Vec<(u64, u64)>,
    next: u64,
    duration: Option<Duration>,
}

impl FlacDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_input(Box::new(std::fs::File::open(path)?))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_input(Box::new(std::io::Cursor::new(data)))
    }

    /// The STREAMINFO block parsed from the file.
    pub fn streaminfo(&self) -> crate::StreamInfo {
        crate::StreamInfo::parse(&self.streams[0].extradata).expect("validated at open")
    }

    fn from_input(mut input: Box<dyn Input>) -> Result<Self> {
        let length = input.seek(SeekFrom::End(0))?;
        let mut window = Window {
            input,
            length,
            start: 0,
            data: Vec::new(),
        };
        let mut pos = 0u64;
        let mut attachments = Vec::new();
        let head = window.get(0, 10)?.to_vec();
        if let Some(size) = rpv_core::cover::id3v2_size(&head) {
            if size <= rpv_core::cover::MAX_PICTURE {
                let tag = window.get(0, size as u64)?.to_vec();
                attachments.extend(rpv_core::cover::id3v2(&tag));
            }
            pos = size as u64;
        }
        let marker = window.get(pos, pos + 4)?;
        if marker != b"fLaC" {
            // Headerless frame streams carry no STREAMINFO; FFmpeg's reader still plays them.
            if marker.len() >= 2 && marker[0] == 0xff && marker[1] & 0xfe == 0xf8 {
                return Err(Error::Unsupported("FLAC stream without STREAMINFO".into()));
            }
            return Err(invalid("missing fLaC marker"));
        }
        pos += 4;
        let mut info = None;
        let mut seek_points = Vec::new();
        let mut front = None;
        let mut other = None;
        loop {
            let header = window.get(pos, pos + 4)?;
            if header.len() < 4 {
                return Err(invalid("truncated metadata"));
            }
            let last = header[0] & 0x80 != 0;
            let kind = header[0] & 0x7f;
            let size = u64::from(u32::from_be_bytes([0, header[1], header[2], header[3]]));
            pos += 4;
            let body_end = pos + size;
            if body_end > length {
                return Err(invalid("truncated metadata block"));
            }
            let mut next = body_end;
            match kind {
                0 => {
                    if info.is_some() || size != 34 {
                        return Err(invalid("invalid STREAMINFO"));
                    }
                    let body = window.get(pos, body_end)?.to_vec();
                    info = Some((crate::StreamInfo::parse(&body)?, body));
                }
                3 if size as usize <= MAX_BLOCK => {
                    let body = window.get(pos, body_end)?;
                    for point in body.as_chunks::<18>().0 {
                        let sample = u64::from_be_bytes(point[..8].try_into().unwrap());
                        let offset = u64::from_be_bytes(point[8..16].try_into().unwrap());
                        if sample != u64::MAX {
                            seek_points.push((sample, offset));
                        }
                    }
                }
                4 if size as usize <= MAX_BLOCK => {
                    let body = window.get(pos, body_end)?.to_vec();
                    for block in crate::picture::comment_pictures(&body) {
                        crate::picture::keep(&block, &mut front, &mut other);
                    }
                }
                6 => {
                    // Muxers that wrote a picture longer than 16 MiB truncate the block size
                    // to 24 bits; FFmpeg reads the real length from the picture itself.
                    let available = size.min(rpv_core::cover::MAX_PICTURE as u64 + 64);
                    let mut body = window.get(pos, pos + available)?.to_vec();
                    if let Some(full) = crate::picture::truncated_length(&body)
                        && full > size
                        && full & 0xff_ffff == size
                        && pos + full <= length
                        && full <= rpv_core::cover::MAX_PICTURE as u64 + 64
                    {
                        body = window.get(pos, pos + full)?.to_vec();
                        next = pos + full;
                    }
                    crate::picture::keep(&body, &mut front, &mut other);
                }
                _ => (),
            }
            pos = next;
            if last {
                break;
            }
        }
        let (streaminfo, extradata) = info.ok_or_else(|| invalid("no STREAMINFO"))?;
        if streaminfo.sample_rate > 655_350 {
            return Err(invalid("sample rate above the FLAC limit"));
        }
        attachments = front
            .or(other)
            .into_iter()
            .chain(attachments)
            .take(1)
            .collect();
        let params = Params {
            channels: streaminfo.channels,
            bits: streaminfo.bits_per_sample,
            rate: streaminfo.sample_rate,
            max_block: u32::from(streaminfo.max_block_size),
            variable: None,
        };
        let audio_end = audio_end(&mut window, pos)?;
        let rate = streaminfo.sample_rate;
        let total = streaminfo.total_samples;
        let mut demux = Self {
            window,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: Codec::Flac,
                time_base: Rational {
                    num: 1,
                    den: i64::from(rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata,
                width: 0,
                height: 0,
                sample_rate: rate,
                channels: streaminfo.channels,
            }],
            attachments,
            params,
            fixed_block: 0,
            first: pos,
            audio_end,
            seek_points,
            next: pos,
            duration: (total > 0).then(|| Duration::from_secs_f64(total as f64 / f64::from(rate))),
        };
        // The first frame fixes the blocking strategy and, for fixed blocking, the frame
        // length that frame numbers count in.
        let Some(first) = demux.sync(pos, pos + RESYNC_SPAN, true)? else {
            return Err(invalid("no audio frame"));
        };
        let first_header = demux.header_at(first.pos)?.expect("verified frame");
        demux.params.variable = Some(first_header.variable);
        demux.fixed_block = if streaminfo.min_block_size == streaminfo.max_block_size {
            u64::from(streaminfo.max_block_size)
        } else {
            u64::from(first_header.block)
        };
        demux.first = first.pos;
        demux.next = first.pos;
        Ok(demux)
    }

    /// Sample number of a frame from its header.
    fn sample(&self, header: &Header) -> u64 {
        if header.variable {
            header.number
        } else {
            header.number * self.fixed_block
        }
    }

    /// The valid frame header at `pos`, if any.
    fn header_at(&mut self, pos: u64) -> Result<Option<Header>> {
        let params = self.params;
        Ok(parse_header(self.window.get(pos, pos + 16)?, &params))
    }

    /// The frame starting at `pos`. `strict` accepts only an end whose bytes pass the CRC-16
    /// (or the end of the audio); otherwise damaged frames end at the best header found.
    fn frame_at(&mut self, pos: u64, strict: bool) -> Result<Option<Frame>> {
        let Some(header) = self.header_at(pos)? else {
            return Ok(None);
        };
        let next_number = if header.variable {
            header.number + u64::from(header.block)
        } else {
            header.number + 1
        };
        // Until the first frame is known, the next header keeps this one's blocking.
        let params = Params {
            variable: Some(header.variable),
            ..self.params
        };
        let limit = (pos + MAX_FRAME).min(self.audio_end);
        let mut crc = 0u16;
        let (mut consistent, mut any) = (None, None);
        let mut at = pos;
        let mut end = None;
        'scan: while at < limit {
            let chunk_end = (at + (256 << 10)).min(limit);
            // Keep 16 bytes past the chunk to parse a header that starts near its end.
            let data = self.window.get(pos, chunk_end + 16)?;
            let base = pos;
            for offset in (at - base) as usize..(chunk_end - base) as usize {
                let byte = data[offset];
                if offset >= 6
                    && byte == 0xff
                    && data.get(offset + 1).is_some_and(|b| b & 0xfe == 0xf8)
                    && let Some(next) = parse_header(&data[offset..], &params)
                {
                    let candidate = base + offset as u64;
                    if next.number == next_number {
                        if crc == 0 {
                            end = Some(candidate);
                            break 'scan;
                        }
                        consistent.get_or_insert(candidate);
                    } else if crc == 0 {
                        any.get_or_insert(candidate);
                    }
                }
                crc = crc16_update(crc, byte);
            }
            at = chunk_end;
        }
        let end = match (end, consistent) {
            (Some(end), _) => end,
            (None, Some(consistent)) if !strict => consistent,
            _ if at >= self.audio_end && (crc == 0 || !strict) => self.audio_end,
            _ if strict => return Ok(None),
            _ => any.unwrap_or(limit),
        };
        if end <= pos {
            return Ok(None);
        }
        Ok(Some(Frame {
            pos,
            end,
            sample: self.sample(&header),
            block: header.block,
        }))
    }

    /// The first frame at or after `from`, starting before `until`.
    fn sync(&mut self, from: u64, until: u64, strict: bool) -> Result<Option<Frame>> {
        let mut pos = from;
        let until = until.min(self.audio_end);
        while pos < until {
            let data = self.window.get(pos, (pos + (64 << 10)).min(until) + 1)?;
            let Some(offset) = data
                .windows(2)
                .position(|w| w[0] == 0xff && w[1] & 0xfe == 0xf8)
            else {
                pos += data.len().saturating_sub(1).max(1) as u64;
                continue;
            };
            let candidate = pos + offset as u64;
            if candidate >= until {
                break;
            }
            if let Some(frame) = self.frame_at(candidate, strict)? {
                return Ok(Some(frame));
            }
            pos = candidate + 1;
        }
        Ok(None)
    }

    fn target_frame(&mut self, target: u64) -> Result<Option<Frame>> {
        let Some(first) = self.frame_at(self.first, false)? else {
            return Ok(None);
        };
        let (mut lo, mut lo_sample) = (first.pos, first.sample);
        let mut hi = self.audio_end;
        // The seek table narrows the range when its points land on real frames.
        let point = |sample: u64, offset: u64| (sample, self.first.saturating_add(offset));
        let below = self
            .seek_points
            .iter()
            .map(|&(s, o)| point(s, o))
            .filter(|&(s, p)| s <= target && s >= lo_sample && p >= lo && p < hi)
            .max();
        let above = self
            .seek_points
            .iter()
            .map(|&(s, o)| point(s, o))
            .filter(|&(s, p)| s > target && p > lo && p < hi)
            .min();
        if let Some((sample, pos)) = below
            && self
                .frame_at(pos, true)?
                .is_some_and(|f| f.sample == sample)
        {
            (lo, lo_sample) = (pos, sample);
            if let Some((_, pos)) = above
                && pos > lo
                && self.frame_at(pos, true)?.is_some()
            {
                hi = pos;
            }
        }
        while hi - lo > LINEAR_SPAN {
            let mid = lo + (hi - lo) / 2;
            match self.sync(mid, hi, true)? {
                Some(frame) if frame.sample <= target && frame.sample >= lo_sample => {
                    (lo, lo_sample) = (frame.pos, frame.sample);
                }
                _ => hi = mid,
            }
        }
        let mut pos = lo;
        let mut best = None;
        while let Some(frame) = self.frame_at(pos, false)? {
            if frame.sample > target {
                break;
            }
            best = Some(frame);
            if frame.sample + u64::from(frame.block) > target {
                break;
            }
            pos = frame.end;
        }
        Ok(best)
    }
}

/// Where the frames end: before a trailing ID3v1 tag and an APEv2 tag.
fn audio_end(window: &mut Window, first: u64) -> Result<u64> {
    let mut end = window.length;
    if end >= first + 128 && window.get(end - 128, end - 125)? == b"TAG" {
        end -= 128;
    }
    if end >= first + 32 {
        let footer = window.get(end - 32, end)?.to_vec();
        if &footer[..8] == b"APETAGEX" {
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

impl Demuxer for FlacDemuxer {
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
        if self.next >= self.audio_end {
            return Ok(None);
        }
        let mut frame = self.frame_at(self.next, false)?;
        if frame.is_none() {
            // Damage: resume at the next frame that verifies.
            frame = self.sync(self.next + 1, self.next + RESYNC_SPAN, true)?;
        }
        let Some(mut frame) = frame else {
            self.next = self.audio_end;
            return Ok(None);
        };
        if frame.end - frame.pos > 8 << 20 {
            return Err(invalid("frame above the packet limit"));
        }
        let data = self.window.get(frame.pos, frame.end)?.to_vec();
        frame.end = frame.pos + data.len() as u64;
        self.next = frame.end;
        let pts = i64::try_from(frame.sample).map_err(|_| invalid("sample number overflow"))?;
        Ok(Some(Packet {
            stream: 0,
            pts: Some(pts),
            dts: Some(pts),
            duration: Some(i64::from(frame.block)),
            keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let target = (to.as_secs_f64() * f64::from(self.params.rate)) as u64;
        self.next = match self.target_frame(target)? {
            Some(frame) => frame.pos,
            None => self.first,
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY: &[u8] = include_bytes!("../tests/data/tiny.flac");

    fn frames(demux: &mut FlacDemuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            out.push(packet);
        }
        out
    }

    #[test]
    fn table_crc_matches_the_bitwise_one() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 + i / 3) as u8).collect();
        let crc = data.iter().fold(0, |crc, &b| crc16_update(crc, b));
        assert_eq!(crc, crate::bits::crc16(&data));
    }

    #[test]
    fn every_frame_is_one_packet_that_the_decoder_takes_whole() {
        let mut demux = FlacDemuxer::from_bytes(TINY.to_vec()).unwrap();
        let info = demux.streams()[0].clone();
        assert_eq!(info.codec, Codec::Flac);
        let mut decoder = crate::Decoder::new(&info).unwrap();
        let packets = frames(&mut demux);
        assert!(packets.len() > 1);
        let mut samples = 0;
        for packet in &packets {
            assert_eq!(packet.pts, Some(samples));
            let decoded = decoder.decode_packet(&packet.data, packet.pts).unwrap();
            assert_eq!(decoded.len(), 1);
            assert!(decoded[0].1.crc_ok);
            samples += decoded[0].1.block_size as i64;
        }
        assert_eq!(samples as u64, demux.streaminfo().total_samples);
    }

    #[test]
    fn seeking_lands_on_the_frame_holding_the_target() {
        let mut demux = FlacDemuxer::from_bytes(TINY.to_vec()).unwrap();
        let packets = frames(&mut demux);
        let rate = demux.streams()[0].sample_rate as f64;
        for packet in &packets {
            let pts = packet.pts.unwrap();
            let middle = pts + packet.duration.unwrap() / 2;
            demux
                .seek(
                    Duration::from_secs_f64(middle as f64 / rate),
                    SeekMode::Keyframe,
                )
                .unwrap();
            assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(pts));
        }
        demux.seek(Duration::ZERO, SeekMode::Keyframe).unwrap();
        assert_eq!(frames(&mut demux).len(), packets.len());
    }

    #[test]
    fn trailing_tags_and_garbage_do_not_become_frames() {
        let mut data = TINY.to_vec();
        data.extend_from_slice(b"TAG");
        data.extend_from_slice(&[0xff; 125]);
        let mut demux = FlacDemuxer::from_bytes(data).unwrap();
        let reference = frames(&mut FlacDemuxer::from_bytes(TINY.to_vec()).unwrap());
        let packets = frames(&mut demux);
        assert_eq!(packets.len(), reference.len());
        assert_eq!(packets.last().unwrap().data, reference.last().unwrap().data);
    }

    #[test]
    fn headerless_streams_and_other_files_are_refused() {
        let start = TINY.windows(2).position(|w| w == [0xff, 0xf8]).unwrap();
        assert!(matches!(
            FlacDemuxer::from_bytes(TINY[start..].to_vec()),
            Err(Error::Unsupported(_))
        ));
        assert!(FlacDemuxer::from_bytes(b"RIFF....WAVE".to_vec()).is_err());
        for cut in [4, 8, 30, 42] {
            assert!(FlacDemuxer::from_bytes(TINY[..cut].to_vec()).is_err());
        }
    }
}
