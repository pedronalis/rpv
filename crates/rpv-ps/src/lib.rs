//! MPEG-1/MPEG-2 program stream and DVD VOB demuxer.
//!
//! A program stream interleaves PES packets in packs. Each PES packet carries
//! one elementary-stream chunk and an optional PTS/DTS in 90 kHz units; private
//! stream 1 carries DVD audio (AC-3, DTS, LPCM, MLP) and subpictures, selected
//! by a substream id, and private stream 2 carries the DVD navigation
//! (PCI/DSI), which is skipped.
//!
//! The demuxer follows FFmpeg's `mpegps` demuxer for the container layer: pack
//! and system headers, program stream maps, MPEG-1 and MPEG-2 PES headers, the
//! DVD private-stream headers and the same stream ids. Packets are handed to
//! the codec parsers, because `rpv-pktcmp` and the player consume the
//! frame-level packets `av_read_frame` returns, not raw PES payloads. VobSub
//! packets come out as the SPU payload the `rpv-vobsub` decoder expects.
#![forbid(unsafe_code)]

mod parse;
mod reader;
#[cfg(test)]
mod tests;

use parse::{AudioSplitter, Frame, SubtitleSplitter, VideoSplitter};
use reader::Reader;
use rpv_core::{
    container::{Input, invalid},
    *,
};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    time::Duration,
};

/// FFmpeg scans at most this many bytes for the next start code.
const MAX_SYNC: u64 = 100_000;
/// Bytes inspected at open to discover the streams, like `avformat_find_stream_info`.
const PROBE: u64 = 4 << 20;
/// Bytes inspected at the end of the file to estimate the duration.
const TAIL: u64 = 1 << 20;
const TIME_BASE: Rational = Rational {
    num: 1,
    den: 90_000,
};

/// A parsed PES packet ready to be read.
struct Header {
    stream: usize,
    pts: Option<i64>,
    dts: Option<i64>,
    payload: u64,
    length: usize,
}

enum Parser {
    Video(VideoSplitter),
    Audio(AudioSplitter),
    Subtitle(SubtitleSplitter),
    Whole,
}

fn new_parser(kind: StreamKind, codec: &Codec) -> Parser {
    match kind {
        StreamKind::Video if matches!(codec, Codec::Mpeg1 | Codec::Mpeg2) => {
            Parser::Video(VideoSplitter::new())
        }
        StreamKind::Audio => match parse::Kind::for_codec(codec) {
            Some(split) => Parser::Audio(AudioSplitter::new(split)),
            None => Parser::Whole,
        },
        StreamKind::Subtitle if *codec == Codec::VobSub => {
            Parser::Subtitle(SubtitleSplitter::new())
        }
        _ => Parser::Whole,
    }
}

/// The subset of FFmpeg's `compute_pkt_fields` that fills timestamps the
/// MPEG video parser leaves empty: a P frame delayed by B frames takes the
/// previous I/P presentation timestamp as its DTS.
#[derive(Default)]
struct Timing {
    b_frames: bool,
    last_ip_pts: Option<i64>,
    last_ip_duration: i64,
    cur_dts: Option<i64>,
    frame_duration: i64,
}

struct Track {
    index: u32,
    kind: StreamKind,
    codec: Codec,
    parser: Parser,
    timing: Option<Timing>,
    /// Interpolation state for audio packets that carry no timestamp (LPCM).
    audio_cur: Option<i64>,
    audio_last_ts: Option<i64>,
    audio_bytes: u64,
    audio_bytes_per_tick: Option<f64>,
    /// Sample rate, channels and bits per sample for DVD LPCM.
    pcm: Option<(u32, u16, u16)>,
}

impl Track {
    fn keyframe(&self, data: &[u8]) -> bool {
        match self.kind {
            StreamKind::Video => {
                matches!(self.codec, Codec::Mpeg1 | Codec::Mpeg2) && is_i_picture(data)
            }
            StreamKind::Audio | StreamKind::Subtitle => true,
        }
    }

    fn emit(&mut self, frames: Vec<Frame>, out: &mut VecDeque<Packet>) {
        for (data, mut pts, mut dts, duration) in frames {
            if let Some(timing) = &mut self.timing {
                let kind = picture_type(&data);
                if kind == 3 {
                    timing.b_frames = true;
                }
                // A decoder delay is already visible before the first B picture.
                if pts.zip(dts).is_some_and(|(p, d)| p != d) {
                    timing.b_frames = true;
                }
                if let Some(ticks) = sequence_duration(&data) {
                    timing.frame_duration = ticks;
                }
                if pts.is_none() && dts.is_none() {
                    if timing.b_frames && kind != 3 {
                        dts = timing.last_ip_pts.or(timing.cur_dts);
                        if let Some(value) = dts {
                            timing.cur_dts = Some(value.saturating_add(timing.last_ip_duration));
                        }
                    } else {
                        pts = dts.or(timing.cur_dts);
                        if let Some(value) = pts {
                            dts = Some(value);
                            timing.cur_dts = Some(value.saturating_add(timing.frame_duration));
                        }
                    }
                } else if timing.b_frames && kind != 3 {
                    if let Some(value) = dts.or(pts) {
                        timing.cur_dts = Some(value.saturating_add(timing.last_ip_duration));
                    }
                } else if let Some(value) = pts {
                    timing.cur_dts = Some(value.saturating_add(timing.frame_duration));
                }
                if kind != 3 {
                    timing.last_ip_pts = pts;
                    timing.last_ip_duration = timing.frame_duration;
                }
            }
            if self.kind == StreamKind::Audio {
                let pcm_samples = self.pcm.and_then(|(_, channels, bits)| {
                    let block = u64::from(bits) * 2 / 8 * u64::from(channels);
                    (block != 0).then(|| 2 * data.len().saturating_sub(3) as u64 / block)
                });
                if let Some(value) = pts {
                    if let (Some(last), true) = (self.audio_last_ts, self.audio_bytes > 0) {
                        let span = value - last;
                        if span > 0 && span < 900_000 {
                            self.audio_bytes_per_tick = Some(self.audio_bytes as f64 / span as f64);
                        }
                    }
                    self.audio_cur = Some(value);
                    self.audio_last_ts = Some(value);
                    self.audio_bytes = 0;
                } else if let Some(cur) = self.audio_cur
                    && (pcm_samples.is_some() || self.audio_bytes_per_tick.is_some())
                {
                    pts = Some(cur);
                    dts = Some(cur);
                }
                if let Some(cur) = self.audio_cur {
                    if let (Some(samples), Some((rate, _, _))) = (pcm_samples, self.pcm) {
                        self.audio_cur = Some(add_stable(cur, samples, u64::from(rate)));
                    } else if let Some(rate) = self.audio_bytes_per_tick {
                        self.audio_cur = Some(cur + (data.len() as f64 / rate).round() as i64);
                    }
                }
                self.audio_bytes += data.len() as u64;
            }
            out.push_back(Packet {
                stream: self.index,
                pts,
                dts,
                duration,
                keyframe: self.keyframe(&data),
                data,
            });
        }
    }

    fn feed(
        &mut self,
        data: &[u8],
        pts: Option<i64>,
        dts: Option<i64>,
        out: &mut VecDeque<Packet>,
    ) {
        let mut frames: Vec<Frame> = Vec::new();
        match &mut self.parser {
            Parser::Video(splitter) => splitter.feed(data, pts, dts, &mut frames),
            Parser::Audio(splitter) => splitter.feed(data, pts, dts, &mut frames),
            Parser::Subtitle(splitter) => splitter.feed(data, pts, dts, &mut frames),
            Parser::Whole => frames.push((data.to_vec(), pts, dts, None)),
        }
        self.emit(frames, out);
    }

    fn finish(&mut self, out: &mut VecDeque<Packet>) {
        let mut frames: Vec<Frame> = Vec::new();
        match &mut self.parser {
            Parser::Video(splitter) => splitter.finish(&mut frames),
            Parser::Audio(splitter) => splitter.finish(&mut frames),
            Parser::Subtitle(splitter) => splitter.finish(&mut frames),
            Parser::Whole => {}
        }
        self.emit(frames, out);
    }
}

/// MPEG-1/2 program stream demuxer.
pub struct PsDemuxer {
    reader: Reader,
    pos: u64,
    streams: Vec<StreamInfo>,
    tracks: Vec<Track>,
    /// Stream id (start code or private-stream substream) -> track position.
    ids: Vec<(u32, usize)>,
    es_types: [u8; 256],
    queue: VecDeque<Packet>,
    duration: Option<Duration>,
    /// Earliest first PTS of the audio and video tracks in the probe window (90 kHz).
    start: Option<i64>,
    timed_video: bool,
    eof: bool,
}

impl PsDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::parse(Input::open(path)?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::parse(Input::memory(bytes))
    }

    fn parse(input: Input) -> Result<Self> {
        let mut this = Self {
            reader: Reader::new(input),
            pos: 0,
            streams: Vec::new(),
            tracks: Vec::new(),
            ids: Vec::new(),
            es_types: [0; 256],
            queue: VecDeque::new(),
            duration: None,
            start: None,
            timed_video: false,
            eof: false,
        };
        if !this.looks_like_program_stream()? {
            return Err(invalid("not an MPEG program stream"));
        }
        this.scan(PROBE)?;
        this.duration = this.estimate_duration();
        this.pos = 0;
        this.eof = false;
        this.queue.clear();
        Ok(this)
    }

    /// Checks for a pack header in the probe window, the way `mpegps_probe` does.
    fn looks_like_program_stream(&mut self) -> Result<bool> {
        let limit = self.reader.len().min(2048);
        let data = self.reader.vec(0, limit as usize)?;
        Ok(data.windows(4).any(|w| w == [0, 0, 1, 0xba]))
    }

    /// Reads PES headers only, so the stream list is known before playback.
    ///
    /// While walking the probe window, the first bytes of each audio/video payload are kept so
    /// the elementary-stream headers can fill width, height, sample rate and channels.
    fn scan(&mut self, limit: u64) -> Result<()> {
        let end = (self.pos + limit).min(self.reader.len());
        let mut probes: HashMap<usize, Vec<u8>> = HashMap::new();
        let mut firsts: HashMap<usize, i64> = HashMap::new();
        let mut probe_bytes = 0usize;
        while self.pos + 4 <= end {
            let header = match self.read_header() {
                Ok(Some(header)) => header,
                Ok(None) | Err(Error::Eof) => break,
                Err(error) => return Err(error),
            };
            let kind = self.tracks.get(header.stream).map(|track| track.kind);
            if let Some(kind) = kind
                && kind != StreamKind::Subtitle
                && let Some(pts) = header.pts
                && !firsts.contains_key(&header.stream)
            {
                firsts.insert(header.stream, pts);
            }
            if let Some(kind) = kind
                && kind != StreamKind::Subtitle
                && probe_bytes < rpv_probe::TOTAL_LIMIT
            {
                let entry = probes.entry(header.stream).or_default();
                let take = header
                    .length
                    .min(rpv_probe::TRACK_LIMIT.saturating_sub(entry.len()))
                    .min(rpv_probe::TOTAL_LIMIT - probe_bytes);
                if take > 0 {
                    let data = self.reader.vec(header.payload, take)?;
                    entry.extend_from_slice(&data);
                    probe_bytes += take;
                }
            }
            self.pos = header.payload + header.length as u64;
        }
        self.apply_probes(probes);
        self.timed_video = self
            .mpeg_video_id()
            .and_then(|id| self.track_for(id))
            .is_some_and(|track| firsts.contains_key(&track));
        // FFmpeg's `start_time`: the earliest first timestamp of an audio or video track.
        self.start = firsts.into_values().min().filter(|&pts| pts > 0);
        Ok(())
    }

    /// Fills picture size and audio parameters from the elementary-stream headers.
    fn apply_probes(&mut self, probes: HashMap<usize, Vec<u8>>) {
        for (position, data) in probes {
            let Some(track) = self.tracks.get(position) else {
                continue;
            };
            let index = track.index;
            let probe = rpv_probe::probe(&track.codec, &data);
            if let Some(info) = self.streams.iter_mut().find(|stream| stream.index == index) {
                if probe.info.width > 0 {
                    info.width = probe.info.width;
                }
                if probe.info.height > 0 {
                    info.height = probe.info.height;
                }
                if probe.info.sample_rate > 0 {
                    info.sample_rate = probe.info.sample_rate;
                }
                if probe.info.channels > 0 {
                    info.channels = probe.info.channels;
                }
                if let Some(codec) = &probe.codec {
                    info.codec = codec.clone();
                }
                // A stream may carry its sequence parameters only once. The
                // player sends this initialization again on decoder flush.
                if matches!(info.codec, Codec::Mpeg1 | Codec::Mpeg2)
                    && let Some(at) = data.windows(4).position(|w| w == [0, 0, 1, 0xb3])
                    && let Some(end) = data[at..]
                        .windows(4)
                        .position(|w| w[..3] == [0, 0, 1] && matches!(w[3], 0 | 0xb8 | 0xb7))
                    && (12..=4096).contains(&end)
                {
                    info.extradata = data[at..at + end].to_vec();
                }
            }
            if let Some(codec) = probe.codec
                && let Some(track) = self.tracks.get_mut(position)
                && track.codec != codec
            {
                track.codec = codec;
                track.parser = new_parser(track.kind, &track.codec);
            }
        }
    }

    /// Estimates the duration from the first timestamp and the last one in the file.
    fn estimate_duration(&mut self) -> Option<Duration> {
        let first = self.first_timestamp()?;
        let last = self.last_timestamp()?;
        if last <= first {
            return None;
        }
        let seconds = (last - first) as f64 / 90_000.0;
        (seconds.is_finite() && seconds > 0.0).then(|| Duration::from_secs_f64(seconds))
    }

    fn first_timestamp(&mut self) -> Option<i64> {
        let saved = self.pos;
        self.pos = 0;
        let mut result = None;
        for _ in 0..4096 {
            let Ok(Some(header)) = self.read_header() else {
                break;
            };
            if let Some(dts) = header.dts.or(header.pts) {
                result = Some(dts);
                break;
            }
            self.pos = header.payload + header.length as u64;
        }
        self.pos = saved;
        result
    }

    fn last_timestamp(&mut self) -> Option<i64> {
        let len = self.reader.len();
        let start = len.saturating_sub(TAIL);
        let tail = self.reader.vec(start, (len - start) as usize).ok()?;
        // Start at a pack header so every following PES is parsed with its real
        // payload boundaries; a raw start-code search would treat `00 00 01 xx`
        // inside payloads as timestamps. The final pack is often padding, so try
        // the previous ones as well.
        let mut packs = Vec::new();
        let mut at = 0;
        while at + 3 < tail.len() {
            if tail[at..at + 4] == [0, 0, 1, 0xba] {
                packs.push(at);
            }
            at += 1;
        }
        let saved = self.pos;
        let mut best = None;
        for &pack in packs.iter().rev().take(32) {
            self.pos = start + pack as u64;
            let mut seen = false;
            loop {
                let header = match self.read_header() {
                    Ok(Some(header)) => header,
                    Ok(None) | Err(Error::Eof) => break,
                    Err(_) => break,
                };
                seen = true;
                if let Some(value) = header.dts.or(header.pts)
                    && best.is_none_or(|best| value > best)
                {
                    best = Some(value);
                }
                let next = header.payload + header.length as u64;
                if next <= self.pos {
                    break;
                }
                self.pos = next;
            }
            if best.is_some() && seen {
                break;
            }
        }
        self.pos = saved;
        best
    }

    fn track_for(&self, id: u32) -> Option<usize> {
        self.ids
            .iter()
            .find(|(known, _)| *known == id)
            .map(|&(_, track)| track)
    }

    /// Finds or creates the stream for a PES id and returns its track position.
    fn ensure_stream(
        &mut self,
        id: u32,
        pcm_dvd: bool,
        raw_ac3: bool,
        video: Option<Codec>,
        pcm: Option<(u32, u16, u16)>,
    ) -> Option<usize> {
        if let Some(track) = self.track_for(id) {
            return Some(track);
        }
        let (kind, codec) = self.classify(id, pcm_dvd, raw_ac3, video)?;
        let index = self.streams.len() as u32;
        self.streams.push(StreamInfo {
            index,
            kind,
            codec: codec.clone(),
            time_base: TIME_BASE,
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: Vec::new(),
            width: 0,
            height: 0,
            // DVD LPCM declares rate and channel count in its private header, already parsed.
            sample_rate: pcm.map_or(0, |(rate, _, _)| rate),
            channels: pcm.map_or(0, |(_, channels, _)| channels),
        });
        let parser = new_parser(kind, &codec);
        let position = self.tracks.len();
        self.tracks.push(Track {
            index,
            kind,
            codec,
            parser,
            timing: matches!(kind, StreamKind::Video).then(Timing::default),
            audio_cur: None,
            audio_last_ts: None,
            audio_bytes: 0,
            audio_bytes_per_tick: None,
            pcm,
        });
        self.ids.push((id, position));
        Some(position)
    }

    /// Stream kind and codec from the PSM entry, the id range or the raw AC-3 flag.
    fn classify(
        &self,
        id: u32,
        pcm_dvd: bool,
        raw_ac3: bool,
        video: Option<Codec>,
    ) -> Option<(StreamKind, Codec)> {
        if let Some((kind, codec)) = psm_codec(self.es_types[(id & 0xff) as usize]) {
            return Some((kind, codec));
        }
        if raw_ac3 {
            return Some((StreamKind::Audio, Codec::Ac3));
        }
        match id {
            0x1e0..=0x1ef => Some((StreamKind::Video, video.unwrap_or(Codec::Mpeg2))),
            0x1c0..=0x1df => Some((StreamKind::Audio, Codec::Mp2)),
            0x80..=0x87 => Some((StreamKind::Audio, Codec::Ac3)),
            0x88..=0x8f | 0x98..=0x9f => Some((StreamKind::Audio, Codec::Dts)),
            0xa0..=0xaf if pcm_dvd => Some((StreamKind::Audio, Codec::Other("pcm_dvd".into()))),
            0xa0..=0xaf => Some((StreamKind::Audio, Codec::Other("mlp".into()))),
            0xb0..=0xbf => Some((StreamKind::Audio, Codec::TrueHd)),
            0xc0..=0xcf => Some((StreamKind::Audio, Codec::Ac3)),
            0x20..=0x3f => Some((StreamKind::Subtitle, Codec::VobSub)),
            0xfd55..=0xfd5f => Some((StreamKind::Video, Codec::Vc1)),
            _ => None,
        }
    }

    /// Finds the next `00 00 01 XX` and returns its offset and start code.
    fn find_start_code(&mut self, from: u64) -> Result<Option<(u64, u32)>> {
        let len = self.reader.len();
        let mut at = from;
        let limit = from.saturating_add(MAX_SYNC).min(len);
        while at + 4 <= limit {
            let chunk = self.reader.read(at, (limit - at).min(64 * 1024) as usize)?;
            let mut i = 0;
            while i + 3 < chunk.len() {
                if chunk[i] == 0 && chunk[i + 1] == 0 && chunk[i + 2] == 1 {
                    return Ok(Some((at + i as u64, 0x100 | u32::from(chunk[i + 3]))));
                }
                i += 1;
            }
            at += chunk.len().saturating_sub(3) as u64;
        }
        Ok(None)
    }

    fn byte(&mut self, at: u64) -> Result<u8> {
        Ok(self.reader.read(at, 1)?[0])
    }

    fn word(&mut self, at: u64) -> Result<u16> {
        let b = self.reader.read(at, 2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    /// MPEG-1 or MPEG-2 video from the sequence extension in the first frame.
    fn probe_video_codec(&mut self) -> Result<Codec> {
        let available = self.reader.len().saturating_sub(self.pos);
        let len = available.min(64 * 1024) as usize;
        if len < 8 {
            return Ok(Codec::Mpeg1);
        }
        let data = self.reader.vec(self.pos, len)?;
        let mut at = 0;
        while at + 4 < data.len() {
            if data[at] == 0 && data[at + 1] == 0 && data[at + 2] == 1 && data[at + 3] == 0xb5 {
                return Ok(if data[at + 4] >> 4 == 1 {
                    Codec::Mpeg2
                } else {
                    Codec::Mpeg1
                });
            }
            at += 1;
        }
        Ok(Codec::Mpeg1)
    }

    /// Parses the next accepted PES packet, positioning at its payload.
    fn read_header(&mut self) -> Result<Option<Header>> {
        loop {
            let Some((code_at, code)) = self.find_start_code(self.pos)? else {
                self.pos = self.reader.len();
                return Ok(None);
            };
            self.pos = code_at + 4;
            match code {
                0x1ba | 0x1b9 => continue,
                0x1bb | 0x1bc | 0x1be | 0x1bf => {
                    let len = self.word(self.pos)?;
                    if code == 0x1bc {
                        let at = self.pos + 2;
                        let available = self.reader.len().saturating_sub(at);
                        let data = self
                            .reader
                            .vec(at, (u64::from(len)).min(available) as usize)?;
                        parse_psm(&data, &mut self.es_types);
                    }
                    self.pos = (self.pos + 2 + u64::from(len)).min(self.reader.len());
                    continue;
                }
                _ if !accepted(code) => continue,
                _ => {}
            }
            if self.pos + 2 > self.reader.len() {
                return Ok(None);
            }
            let declared = self.word(self.pos)?;
            self.pos += 2;
            let Some((id, pts, dts, mut left, raw_ac3)) = self.parse_pes_header(code, declared)?
            else {
                continue;
            };
            if left < 0 {
                continue;
            }
            // DVD private-stream headers.
            let mut pcm_dvd = false;
            let mut pcm = None;
            if (0x80..=0xcf).contains(&id) && left >= 4 && !raw_ac3 {
                self.pos += 3;
                left -= 3;
                if (0xb0..=0xbf).contains(&id) {
                    self.pos += 1;
                    left -= 1;
                } else if (0xa0..=0xaf).contains(&id) && left >= 3 {
                    let b = self.reader.read(self.pos, 3)?.to_vec();
                    pcm_dvd = b[2] == 0x80;
                    if pcm_dvd {
                        let quant = (b[1] >> 6) & 3;
                        let rate = [48_000u32, 96_000, 44_100, 32_000][((b[1] >> 4) & 3) as usize];
                        let channels = 1 + u16::from(b[1] & 7);
                        pcm = Some((rate, channels, 16 + u16::from(quant) * 4));
                    }
                }
            }
            let video = if (0x1e0..=0x1ef).contains(&id) && self.track_for(id).is_none() {
                Some(self.probe_video_codec()?)
            } else {
                None
            };
            let Some(track) = self.ensure_stream(id, pcm_dvd, raw_ac3, video, pcm) else {
                self.pos = (self.pos + left.max(0) as u64).min(self.reader.len());
                continue;
            };
            if (0xa0..=0xaf).contains(&id) && self.tracks[track].codec == Codec::Other("mlp".into())
            {
                self.pos += 6;
                left -= 6;
            }
            if left < 0 {
                continue;
            }
            let mut length = left as usize;
            let available = self.reader.len().saturating_sub(self.pos);
            if length as u64 > available {
                length = available as usize;
            }
            return Ok(Some(Header {
                stream: track,
                pts,
                dts,
                payload: self.pos,
                length,
            }));
        }
    }

    /// Parses the stuffing, PTS/DTS and private-stream fields.
    #[allow(clippy::type_complexity)]
    fn parse_pes_header(
        &mut self,
        mut code: u32,
        declared: u16,
    ) -> Result<Option<(u32, Option<i64>, Option<i64>, i64, bool)>> {
        if declared < 1 {
            return Ok(None);
        }
        let mut consumed = 1i64;
        let mut c = self.byte(self.pos)?;
        self.pos += 1;
        while c == 0xff {
            if consumed >= i64::from(declared) {
                return Ok(None);
            }
            c = self.byte(self.pos)?;
            self.pos += 1;
            consumed += 1;
        }
        if c & 0xc0 == 0x40 {
            if i64::from(declared) - consumed < 3 {
                return Ok(None);
            }
            self.pos += 2;
            c = self.byte(self.pos)?;
            self.pos += 1;
            consumed += 3;
        }
        let mut pts = None;
        let mut dts = None;
        if c & 0xe0 == 0x20 {
            if i64::from(declared) - consumed < 4 {
                return Ok(None);
            }
            let rest = self.reader.read(self.pos, 4)?.to_vec();
            self.pos += 4;
            consumed += 4;
            let value = read_pts5(c, &rest);
            pts = Some(value);
            dts = Some(value);
            if c & 0x10 != 0 {
                if i64::from(declared) - consumed < 5 {
                    return Ok(None);
                }
                let data = self.reader.read(self.pos, 5)?.to_vec();
                self.pos += 5;
                consumed += 5;
                dts = Some(read_pts(&data));
            }
        } else if c & 0xc0 == 0x80 {
            if i64::from(declared) - consumed < 2 {
                return Ok(None);
            }
            let flags = self.byte(self.pos)?;
            let mut header_len = i64::from(self.byte(self.pos + 1)?);
            self.pos += 2;
            consumed += 2;
            if header_len > i64::from(declared) - consumed {
                return Ok(None);
            }
            consumed += header_len;
            if flags & 0x80 != 0 {
                if header_len < 5 {
                    return Ok(None);
                }
                let data = self.reader.read(self.pos, 5)?.to_vec();
                self.pos += 5;
                header_len -= 5;
                let value = read_pts(&data);
                pts = Some(value);
                dts = Some(value);
                if flags & 0x40 != 0 {
                    if header_len < 5 {
                        return Ok(None);
                    }
                    let data = self.reader.read(self.pos, 5)?.to_vec();
                    self.pos += 5;
                    header_len -= 5;
                    dts = Some(read_pts(&data));
                }
            }
            let mut ext = flags;
            if flags & 0x3f != 0 && header_len == 0 {
                ext &= 0xc0;
            }
            if ext & 0x01 != 0 {
                if header_len < 1 {
                    return Ok(None);
                }
                let pes_ext = self.byte(self.pos)?;
                self.pos += 1;
                header_len -= 1;
                let mut skip = i64::from((pes_ext >> 4) & 0xb);
                skip += skip & 0x9;
                let pes_ext = if pes_ext & 0x40 != 0 || skip > header_len {
                    0
                } else {
                    pes_ext
                };
                let skip = if pes_ext == 0 { 0 } else { skip };
                self.pos += skip as u64;
                header_len -= skip;
                if pes_ext & 0x01 != 0 {
                    if header_len < 1 {
                        return Ok(None);
                    }
                    let ext2 = self.byte(self.pos)?;
                    self.pos += 1;
                    header_len -= 1;
                    if ext2 & 0x7f != 0 {
                        if header_len < 1 {
                            return Ok(None);
                        }
                        let id_ext = self.byte(self.pos)?;
                        self.pos += 1;
                        header_len -= 1;
                        if id_ext & 0x80 == 0 {
                            code = ((code & 0xff) << 8) | u32::from(id_ext);
                        }
                    }
                }
            }
            if header_len < 0 {
                return Ok(None);
            }
            self.pos += header_len as u64;
        } else if c != 0x0f {
            return Ok(None);
        }

        let mut left = i64::from(declared) - consumed;
        let mut raw_ac3 = false;
        let mut id = code;
        if code == 0x1bd {
            if left < 1 {
                return Ok(None);
            }
            let sub_at = self.pos;
            let sub = self.byte(sub_at)?;
            if sub == 0x0b && sub_at + 1 < self.reader.len() && self.byte(sub_at + 1)? == 0x77 {
                raw_ac3 = true;
                id = 0x80;
                // The AC-3 sync word is part of the payload.
                self.pos = sub_at;
            } else if sub == 0x0b {
                id = 0x0b;
                self.pos = sub_at + 1;
            } else {
                id = u32::from(sub);
                self.pos = sub_at + 1;
                left -= 1;
            }
        }
        if left < 0 {
            return Ok(None);
        }
        Ok(Some((id, pts, dts, left, raw_ac3)))
    }

    fn mpeg_video_id(&self) -> Option<u32> {
        self.ids.iter().find_map(|&(id, index)| {
            ((0x1e0..=0x1ef).contains(&id)
                && matches!(self.tracks[index].codec, Codec::Mpeg1 | Codec::Mpeg2))
            .then_some(id)
        })
    }

    /// A decodable anchor before `position`, searched over a 2 MiB window.
    fn keyframe_before(&mut self, position: u64) -> Option<u64> {
        let video = self.mpeg_video_id()? as u8;
        let start = position.saturating_sub(2 << 20);
        let data = self.reader.vec(start, (position - start) as usize).ok()?;
        let mut header = None;
        let mut last_i = None;
        let mut anchor = None;
        let mut pes = 0;
        let mut end = 0;
        for (at, w) in data.windows(6).enumerate() {
            if w[..3] != [0, 0, 1] {
                continue;
            }
            if w[3] == video && at >= end {
                pes = at;
                end = at + 6 + usize::from(u16::from_be_bytes([w[4], w[5]]));
            } else if at + 6 <= end {
                if w[3] == 0xb3 {
                    header = Some(pes);
                } else if w[3] == 0 && (w[5] >> 3) & 7 == 1 {
                    // An open GOP needs the past reference to display its leading B pictures.
                    let current = header.take().unwrap_or(pes);
                    let leading = w[4] != 0 || w[5] >> 6 != 0;
                    anchor = Some(if leading {
                        last_i.unwrap_or(current)
                    } else {
                        current
                    });
                    last_i = Some(current);
                }
            }
        }
        anchor.map(|at| start + at as u64)
    }

    /// Prefer the video clock within one bounded scan. Unstamped
    /// video can still seek using the other stream timestamps.
    fn timestamp_after(&mut self, from: u64, video: Option<u32>) -> Result<Option<(u64, i64)>> {
        let len = self.reader.len();
        let limit = from.saturating_add(MAX_SYNC).min(len);
        let mut at = from;
        let mut fallback = None;
        while at + 4 <= limit {
            let Some((code_at, code)) = self.find_start_code(at)? else {
                break;
            };
            if code_at >= limit {
                break;
            }
            at = code_at + 4;
            if !accepted(code) {
                continue;
            }
            let Ok(data) = self
                .reader
                .read(code_at, (len - code_at).min(4096) as usize)
            else {
                break;
            };
            if let Some((_, Some(pts), dts)) = parse_timestamp_fields(data) {
                let hit = (code_at, dts.unwrap_or(pts));
                if video.is_none_or(|id| code == id) {
                    return Ok(Some(hit));
                }
                fallback.get_or_insert(hit);
            }
        }
        Ok(fallback)
    }
}

/// `av_add_stable` for an increment of `samples / rate` seconds.
fn add_stable(ts: i64, samples: u64, rate: u64) -> i64 {
    let m = samples as i128 * 90_000;
    let d = rate as i128;
    if m % d == 0 {
        return ts.saturating_add((m / d) as i64);
    }
    if m < d {
        return ts;
    }
    let old = rescale_nearest(ts as i128, d, m);
    let old_ts = rescale_nearest(old, m, d);
    let next = rescale_nearest(old + 1, m, d);
    (next + (ts as i128 - old_ts)) as i64
}

/// `av_rescale_q`'s default rounding: nearest, halfway away from zero.
fn rescale_nearest(value: i128, num: i128, den: i128) -> i128 {
    if value >= 0 {
        (value * num + den / 2) / den
    } else {
        (value * num - den / 2) / den
    }
}

fn accepted(code: u32) -> bool {
    (0x1c0..=0x1df).contains(&code)
        || (0x1e0..=0x1ef).contains(&code)
        || code == 0x1bd
        || code == 0x1fd
}

fn psm_codec(es_type: u8) -> Option<(StreamKind, Codec)> {
    Some(match es_type {
        0x01 | 0x02 => (StreamKind::Video, Codec::Mpeg2),
        0x03 | 0x04 => (StreamKind::Audio, Codec::Mp2),
        0x0f => (StreamKind::Audio, Codec::Aac),
        0x10 => (StreamKind::Video, Codec::Mpeg4Asp),
        0x1b => (StreamKind::Video, Codec::H264),
        0x24 => (StreamKind::Video, Codec::Hevc),
        0x33 => (StreamKind::Video, Codec::Other("vvc".into())),
        0x81 => (StreamKind::Audio, Codec::Ac3),
        0x90 => (StreamKind::Audio, Codec::Other("pcm_alaw".into())),
        _ => return None,
    })
}

fn parse_psm(data: &[u8], es_types: &mut [u8; 256]) {
    // `data` starts after `program_stream_map_length`: 2 header bytes, 2-byte ps_info_length,
    // ps_info, 2-byte es_map_length, es_map, 4-byte CRC32.
    if data.len() < 10 {
        return;
    }
    let ps_info_length = usize::from(u16::from_be_bytes([data[2], data[3]]));
    let es_len_at = 4 + ps_info_length;
    if es_len_at + 2 > data.len() {
        return;
    }
    let es_map_length = usize::from(u16::from_be_bytes([data[es_len_at], data[es_len_at + 1]]));
    let mut at = es_len_at + 2;
    let end = at
        .saturating_add(es_map_length)
        .min(data.len().saturating_sub(4));
    while at + 4 <= end {
        let kind = data[at];
        let id = data[at + 1];
        let info = usize::from(u16::from_be_bytes([data[at + 2], data[at + 3]]));
        es_types[id as usize] = kind;
        at = at.saturating_add(4).saturating_add(info);
    }
}

/// Picture coding type of the first picture header: 1 I, 2 P, 3 B, 0 none.
fn picture_type(data: &[u8]) -> u8 {
    let mut at = 0;
    while at + 6 <= data.len() {
        if data[at] == 0 && data[at + 1] == 0 && data[at + 2] == 1 && data[at + 3] == 0 {
            return (data[at + 5] >> 3) & 7;
        }
        at += 1;
    }
    0
}

fn is_i_picture(data: &[u8]) -> bool {
    picture_type(data) == 1
}

fn sequence_duration(data: &[u8]) -> Option<i64> {
    let at = data.windows(4).position(|w| w == [0, 0, 1, 0xb3])?;
    let code = data.get(at + 7)? & 0x0f;
    const RATES: [[i64; 2]; 9] = [
        [0, 0],
        [24_000, 1001],
        [24, 1],
        [25, 1],
        [30_000, 1001],
        [30, 1],
        [50, 1],
        [60_000, 1001],
        [60, 1],
    ];
    let [num, den] = *RATES.get(code as usize)?;
    if num == 0 {
        return None;
    }
    // The sequence extension scales the nominal rate by (n + 1) / (d + 1).
    let extension = data[at + 8..]
        .windows(10)
        .take_while(|w| w[..4] != [0, 0, 1, 0])
        .find(|w| w[..4] == [0, 0, 1, 0xb5] && w[4] >> 4 == 1)
        .map_or(0, |w| w[9]);
    let n = i64::from((extension >> 5) & 3) + 1;
    let d = i64::from(extension & 31) + 1;
    Some(90_000 * den * d / (num * n))
}

/// Reads the PTS/DTS of a PES header starting at a `00 00 01 XX` code.
fn parse_timestamp_fields(data: &[u8]) -> Option<(u64, Option<i64>, Option<i64>)> {
    if data.len() < 6 {
        return None;
    }
    let mut at = 4;
    let declared = i64::from(u16::from_be_bytes([data[at], data[at + 1]]));
    at += 2;
    if declared <= 0 {
        return None;
    }
    let mut consumed = 0i64;
    let mut c = *data.get(at)?;
    at += 1;
    consumed += 1;
    while c == 0xff {
        if consumed >= declared {
            return None;
        }
        c = *data.get(at)?;
        at += 1;
        consumed += 1;
    }
    if c & 0xc0 == 0x40 {
        at += 2;
        c = *data.get(at)?;
        at += 1;
        consumed += 3;
    }
    let mut pts = None;
    let mut dts = None;
    if c & 0xe0 == 0x20 {
        pts = Some(read_pts5(c, data.get(at..at + 4)?));
        dts = pts;
        at += 4;
        if c & 0x10 != 0 {
            dts = Some(read_pts(data.get(at..at + 5)?));
            at += 5;
        }
    } else if c & 0xc0 == 0x80 {
        let flags = *data.get(at)?;
        let header_len = *data.get(at + 1)?;
        at += 2;
        if i64::from(header_len) > declared - consumed - 2 {
            return None;
        }
        if flags & 0x80 != 0 {
            pts = Some(read_pts(data.get(at..at + 5)?));
            dts = pts;
            at += 5;
            if flags & 0x40 != 0 {
                dts = Some(read_pts(data.get(at..at + 5)?));
                at += 5;
            }
        }
    } else if c != 0x0f {
        return None;
    }
    Some((at as u64, pts, dts))
}

fn read_pts5(first: u8, rest: &[u8]) -> i64 {
    read_pts(&[first, rest[0], rest[1], rest[2], rest[3]])
}

fn read_pts(b: &[u8]) -> i64 {
    (i64::from(b[0] & 0x0e) << 29)
        | ((i64::from(b[1]) << 8 | i64::from(b[2])) >> 1) << 15
        | ((i64::from(b[3]) << 8 | i64::from(b[4])) >> 1)
}

impl Demuxer for PsDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn attachments(&self) -> &[Attachment] {
        &[]
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn start_time(&self) -> Option<Duration> {
        self.start
            .map(|pts| Duration::from_nanos((pts as u64).saturating_mul(100_000) / 9))
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(packet) = self.queue.pop_front() {
                return Ok(Some(packet));
            }
            if self.eof {
                return Ok(None);
            }
            let header = match self.read_header() {
                Ok(header) => header,
                Err(Error::Eof) => {
                    self.eof = true;
                    for track in &mut self.tracks {
                        track.finish(&mut self.queue);
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            let Some(header) = header else {
                self.eof = true;
                for track in &mut self.tracks {
                    track.finish(&mut self.queue);
                }
                continue;
            };
            let data = self.reader.vec(header.payload, header.length)?;
            self.pos = header.payload + header.length as u64;
            if data.is_empty() {
                continue;
            }
            self.tracks[header.stream].feed(&data, header.pts, header.dts, &mut self.queue);
        }
    }

    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        let target = (to.as_micros() as i64).saturating_mul(9) / 100;
        self.queue.clear();
        for track in &mut self.tracks {
            track.parser = new_parser(track.kind, &track.codec);
            if track.timing.is_some() {
                let frame_duration =
                    sequence_duration(&self.streams[track.index as usize].extradata)
                        .unwrap_or_default();
                track.timing = Some(Timing {
                    frame_duration,
                    ..Timing::default()
                });
            }
            track.audio_cur = None;
            track.audio_last_ts = None;
            track.audio_bytes = 0;
            track.audio_bytes_per_tick = None;
        }
        self.eof = false;
        self.pos = 0;
        // Audio may be muxed many pictures late. Anchor a video seek
        // on that stream's clock, before the requested presentation time.
        let video = if matches!(mode, SeekMode::Keyframe) {
            self.mpeg_video_id()
        } else {
            None
        };
        // Untimed video derives its clock by counting pictures from zero.
        // A late audio anchor would restart that count halfway into the file.
        if video.is_some() && !self.timed_video {
            return Ok(());
        }
        let mut low = 0u64;
        let mut high = self.reader.len();
        while high.saturating_sub(low) > 64 * 1024 {
            let middle = low + (high - low) / 2;
            match self.timestamp_after(middle, video)? {
                Some((_, ts)) if ts <= target => low = middle,
                Some(_) => high = middle,
                None => high = middle,
            }
        }
        self.pos = low;
        let mut previous = low;
        // Linear confirmation also handles a timestamp discontinuity between
        // cells, where PTS restarts instead of growing.
        let end = self.reader.len();
        while self.pos < end {
            let Some((pos, ts)) = self.timestamp_after(self.pos, video)? else {
                break;
            };
            if ts >= target {
                if video.is_none() {
                    self.pos = pos;
                    return Ok(());
                }
                break;
            }
            previous = pos;
            self.pos = pos + 4;
        }
        self.pos = if video.is_some() {
            self.keyframe_before(previous)
                .unwrap_or_else(|| previous.saturating_sub(2 << 20))
        } else {
            low
        };
        Ok(())
    }
}
