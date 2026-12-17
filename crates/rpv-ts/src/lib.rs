//! Native MPEG-TS and M2TS (Blu-ray) demuxer.
//!
//! The demuxer synchronises on 188-byte transport packets (and their 192-byte M2TS wrapper),
//! follows PAT/PMT versions, assembles PES packets from adaptation fields, and splits audio
//! payloads at codec frame boundaries the way FFmpeg's full parsers do. Damaged input degrades
//! instead of failing: a lost packet is skipped, a broken packet is resynchronised past, and a
//! cut file plays up to the cut.
#![forbid(unsafe_code)]
use rpv_core::{
    container::{Input, invalid},
    *,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    time::Duration,
};
mod au;
pub mod raw;
mod split;
#[cfg(test)]
mod tests;

const PACKET: usize = 188;
const M2TS_PACKET: usize = 192;
const DVHS_PACKET: usize = 204;
const SYNC: u8 = 0x47;
const WRAP: i64 = 1 << 33;
const WRAP_HALF: i64 = WRAP / 2;
const PROBE: u64 = 5 << 20;
const MAX_PES: usize = 64 << 20;
const MAX_SECTION: usize = 4096;
const BISECT_WINDOW: u64 = 2 << 20;
const KEYFRAME_LOOKBACK: u64 = 48 << 20;
/// Bytes read at the end of the file for its last timestamp.
const TAIL: u64 = 1 << 20;

/// Positional reader delegating directly to the shared `Input` buffer/window.
struct Reader(Input);

impl Reader {
    fn new(input: Input) -> Self {
        Self(input)
    }

    fn len(&self) -> u64 {
        self.0.len
    }

    fn read(&mut self, at: u64, len: usize) -> Result<&[u8]> {
        let end = at
            .checked_add(len as u64)
            .ok_or_else(|| invalid("read offset overflow"))?;
        if end > self.0.len {
            return Err(Error::Eof);
        }
        self.0.read_slice(at, len)
    }

    fn packet(&mut self, at: u64, size: usize) -> Result<[u8; DVHS_PACKET]> {
        let len = size.min(DVHS_PACKET);
        let end = at
            .checked_add(len as u64)
            .ok_or_else(|| invalid("read offset overflow"))?;
        if end > self.0.len {
            return Err(Error::Eof);
        }
        let mut packet = [0u8; DVHS_PACKET];
        self.0.read_into(at, &mut packet[..len])?;
        Ok(packet)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Adaptation {
    pcr: Option<i64>,
    random_access: bool,
    discontinuity: bool,
}

impl Adaptation {
    fn parse(ts: &[u8]) -> Result<(Self, usize)> {
        let afc = (ts[3] >> 4) & 3;
        let mut at = 4;
        let mut adaptation = Self::default();
        if afc & 2 != 0 {
            let Some(&length) = ts.get(at) else {
                return Err(invalid("truncated adaptation field"));
            };
            at += 1;
            let end = at
                .checked_add(length as usize)
                .filter(|&end| end <= PACKET)
                .ok_or_else(|| invalid("adaptation field past packet"))?;
            if length > 0 {
                let flags = ts[at];
                if flags & 0x10 != 0 && end >= at + 7 {
                    let base = ((ts[at + 1] as i64) << 25)
                        | ((ts[at + 2] as i64) << 17)
                        | ((ts[at + 3] as i64) << 9)
                        | ((ts[at + 4] as i64) << 1)
                        | ((ts[at + 5] as i64) >> 7);
                    adaptation.pcr = Some(base);
                }
                adaptation.random_access = flags & 0x40 != 0;
                adaptation.discontinuity = flags & 0x80 != 0;
            }
            at = end;
        }
        Ok((adaptation, at))
    }
}

/// Per-PID PES assembly. The first bytes are kept raw until the header length is known, because a
/// PES header may straddle transport packets.
#[derive(Default)]
struct Pes {
    started: bool,
    header_done: bool,
    discard: bool,
    data: Vec<u8>,
    declared: usize,
    pts: Option<i64>,
    dts: Option<i64>,
    random_access: bool,
}

impl Pes {
    fn start(&mut self, random_access: bool) {
        let mut data = std::mem::take(&mut self.data);
        data.clear();
        *self = Self {
            data,
            started: true,
            random_access,
            ..Self::default()
        };
    }

    fn push(&mut self, payload: &[u8]) {
        if !self.started || self.discard {
            return;
        }
        if self.data.len() + payload.len() > MAX_PES {
            self.discard = true;
            self.data.clear();
            return;
        }
        self.data.extend_from_slice(payload);
        if !self.header_done {
            let Some(header) = self.head() else {
                return;
            };
            self.header_done = true;
            self.data.drain(..header);
            if self.declared > 0 && self.data.len() > self.declared {
                self.data.truncate(self.declared);
            }
        }
    }

    /// Parses and validates the PES header, returning its size once complete.
    fn head(&mut self) -> Option<usize> {
        if self.data.len() < 9 {
            return None;
        }
        if self.data[..3] != [0, 0, 1] {
            self.discard = true;
            self.data.clear();
            return Some(0);
        }
        let stream_id = self.data[3];
        let length = ((self.data[4] as usize) << 8) | self.data[5] as usize;
        if matches!(
            stream_id,
            0xbc | 0xbe | 0xbf | 0xf0 | 0xf1 | 0xf2 | 0xf8 | 0xff
        ) {
            self.discard = true;
            self.data.clear();
            return Some(0);
        }
        let flags = self.data[7];
        let header_size = 9 + self.data[8] as usize;
        if header_size > 264 || self.data.len() < header_size {
            return None;
        }
        match (flags & 0xc0) >> 6 {
            0b10 if header_size >= 14 => {
                self.pts = read_timestamp(&self.data[9..14]);
                self.dts = self.pts;
            }
            0b11 if header_size >= 19 => {
                self.pts = read_timestamp(&self.data[9..14]);
                self.dts = read_timestamp(&self.data[14..19]);
            }
            _ => {}
        }
        // PES_packet_length counts the bytes after the six-byte fixed prefix.
        self.declared = length.saturating_sub(header_size.saturating_sub(6));
        Some(header_size)
    }

    /// A bounded PES is complete once its declared payload has arrived.
    fn ready(&self) -> bool {
        self.started
            && self.header_done
            && !self.discard
            && self.declared > 0
            && self.data.len() >= self.declared
    }
}

fn read_timestamp(b: &[u8]) -> Option<i64> {
    if b.len() < 5 {
        return None;
    }
    Some(
        (((b[0] >> 1) & 0x07) as i64) << 30
            | ((b[1] as i64) << 22)
            | (((b[2] >> 1) & 0x7f) as i64) << 15
            | ((b[3] as i64) << 7)
            | ((b[4] >> 1) as i64),
    )
}

fn unwrap_ts(value: i64, reference: i64) -> i64 {
    let high = reference & !(WRAP - 1);
    let mut candidate = high | (value & (WRAP - 1));
    if candidate < reference - WRAP_HALF {
        candidate += WRAP;
    } else if candidate > reference + WRAP_HALF {
        candidate -= WRAP;
    }
    candidate
}

type Held = (Vec<u8>, Option<i64>, Option<i64>, bool);

/// Elementary-stream bytes kept while the probe window is open.
#[derive(Default)]
struct ProbeBuf {
    data: Vec<u8>,
}

/// Appends PES payload bytes for a track until the per-track probing bound is reached.
fn collect_probe(
    probes: &mut HashMap<u16, ProbeBuf>,
    tracks: &HashMap<u16, Track>,
    pid: u16,
    pusi: bool,
    payload: &[u8],
    total: &mut usize,
) {
    let Some(track) = tracks.get(&pid) else {
        return;
    };
    if track.kind == StreamKind::Subtitle || *total >= rpv_probe::TOTAL_LIMIT {
        return;
    }
    let entry = probes.entry(pid).or_default();
    if entry.data.len() >= rpv_probe::TRACK_LIMIT {
        return;
    }
    let body = if pusi {
        // Strip the PES header; the elementary stream starts after its declared length.
        if payload.len() < 9 || payload[..3] != [0, 0, 1] {
            return;
        }
        let header = 9 + payload[8] as usize;
        let Some(body) = payload.get(header..) else {
            return;
        };
        body
    } else {
        if entry.data.is_empty() {
            return;
        }
        payload
    };
    let take = body
        .len()
        .min(rpv_probe::TRACK_LIMIT - entry.data.len())
        .min(rpv_probe::TOTAL_LIMIT - *total);
    entry.data.extend_from_slice(&body[..take]);
    *total += take;
}

struct Track {
    index: u32,
    kind: StreamKind,
    codec: Codec,
    stream_type: u8,
    pes: Pes,
    split: Option<split::Splitter>,
    /// H.264 and HEVC access units, split inside a PES when needed.
    au: Option<au::Splitter>,
    /// MPEG-2 parsers emit one access unit late: keep the previous PES until the next one arrives.
    hold: Option<Held>,
    probe: bool,
    /// AAC declared as 0x0f is ADTS in ISO streams, but some captures carry LATM.
    /// The first payload decides, like FFmpeg's request_probe.
    detect_aac: bool,
    last_pts: Option<i64>,
}

impl Track {
    fn new(index: u32, kind: StreamKind, codec: Codec, stream_type: u8) -> Self {
        let split = split::Kind::for_codec(&codec, stream_type).map(split::Splitter::new);
        let detect_aac = codec == Codec::Aac && stream_type == 0x0f;
        let au = match codec {
            Codec::H264 => Some(au::Splitter::new(false)),
            Codec::Hevc => Some(au::Splitter::new(true)),
            _ => None,
        };
        let probe = codec == Codec::Other("bin_data".into());
        Self {
            index,
            kind,
            codec,
            stream_type,
            pes: Pes::default(),
            split,
            au,
            hold: None,
            probe,
            detect_aac,
            last_pts: None,
        }
    }

    /// Flushes the current PES. Returns true when a skipped seek target has been reached.
    fn flush(&mut self, base: Option<i64>, skip: Option<i64>, out: &mut Vec<Packet>) -> bool {
        if !self.pes.started {
            return false;
        }
        if !self.pes.header_done || self.pes.discard || self.pes.data.is_empty() {
            self.pes = Pes::default();
            return false;
        }
        let reference = self.last_pts.or(base);
        let pts = self.pes.pts.map(|v| unwrap_ts(v, reference.unwrap_or(v)));
        let dts = self.pes.dts.map(|v| unwrap_ts(v, reference.unwrap_or(v)));
        if let Some(pts) = pts {
            self.last_pts = Some(pts);
        }
        if self.pes.declared > 0 && self.pes.data.len() > self.pes.declared {
            self.pes.data.truncate(self.pes.declared);
        }
        let data = std::mem::take(&mut self.pes.data);
        if self.detect_aac {
            self.detect_aac = false;
            self.split = Some(split::Splitter::new(if split::is_latm(&data) {
                split::Kind::Latm
            } else {
                split::Kind::Adts
            }));
        }
        // DVB subtitle PES packets carry a two-byte prefix; the decoder expects the
        // segments alone, exactly like FFmpeg's dvbsub parser.
        let data = if self.codec == Codec::DvbSub {
            split::dvb_sub(&data)
        } else {
            data
        };
        if data.is_empty() {
            self.pes = Pes::default();
            return false;
        }
        let reached = match (skip, pts, dts) {
            (Some(target), Some(pts), Some(dts)) => pts.max(dts) >= target,
            (Some(_), _, _) => false,
            (None, _, _) => true,
        };
        if skip.is_some() && !reached {
            self.pes = Pes::default();
            return false;
        }
        if let Some(split) = &mut self.split {
            let mut frames = Vec::new();
            split.feed(&data, pts, dts, &mut frames);
            for (frame, pts, dts, duration) in frames {
                out.push(Packet {
                    stream: self.index,
                    pts,
                    dts,
                    duration,
                    keyframe: true,
                    data: frame,
                });
            }
        } else if let Some(au) = &mut self.au {
            let mut frames = Vec::new();
            au.feed(&data, pts, dts, &mut frames);
            for (frame, pts, dts) in frames {
                let keyframe = self.keyframe(&frame, false);
                out.push(Packet {
                    stream: self.index,
                    pts,
                    dts,
                    duration: None,
                    keyframe,
                    data: frame,
                });
            }
        } else if self.holds_access_unit() {
            if let Some(au) = &mut self.au {
                let mut frames = Vec::new();
                au.finish(&mut frames);
                for (frame, pts, dts) in frames {
                    let keyframe = self.keyframe(&frame, false);
                    out.push(Packet {
                        stream: self.index,
                        pts,
                        dts,
                        duration: None,
                        keyframe,
                        data: frame,
                    });
                }
            }
            if let Some((data, pts, dts, random_access)) = self.hold.take() {
                let keyframe = self.keyframe(&data, random_access);
                out.push(Packet {
                    stream: self.index,
                    pts,
                    dts,
                    duration: None,
                    keyframe,
                    data,
                });
            }
            self.hold = Some((data, pts, dts, self.pes.random_access));
        } else {
            let keyframe = self.keyframe(&data, self.pes.random_access);
            out.push(Packet {
                stream: self.index,
                pts,
                dts,
                duration: None,
                keyframe,
                data,
            });
        }
        self.pes = Pes::default();
        reached
    }

    fn finish(&mut self, out: &mut Vec<Packet>) {
        if let Some(split) = &mut self.split {
            let mut frames = Vec::new();
            split.finish(&mut frames);
            for (data, pts, dts, duration) in frames {
                out.push(Packet {
                    stream: self.index,
                    pts,
                    dts,
                    duration,
                    keyframe: true,
                    data,
                });
            }
        }
        if let Some(au) = &mut self.au {
            let mut frames = Vec::new();
            au.finish(&mut frames);
            for (frame, pts, dts) in frames {
                let keyframe = self.keyframe(&frame, false);
                out.push(Packet {
                    stream: self.index,
                    pts,
                    dts,
                    duration: None,
                    keyframe,
                    data: frame,
                });
            }
        }
        if let Some((data, pts, dts, random_access)) = self.hold.take() {
            let keyframe = self.keyframe(&data, random_access);
            out.push(Packet {
                stream: self.index,
                pts,
                dts,
                duration: None,
                keyframe,
                data,
            });
        }
    }

    fn holds_access_unit(&self) -> bool {
        self.kind == StreamKind::Video && matches!(self.codec, Codec::Mpeg1 | Codec::Mpeg2)
    }

    fn keyframe(&self, data: &[u8], random_access: bool) -> bool {
        match self.kind {
            StreamKind::Audio | StreamKind::Subtitle => true,
            StreamKind::Video => {
                random_access
                    || match self.codec {
                        Codec::H264 => h264_keyframe(data),
                        Codec::Hevc => hevc_keyframe(data),
                        Codec::Mpeg1 | Codec::Mpeg2 => mpeg2_keyframe(data),
                        _ => false,
                    }
            }
        }
    }
}

struct StartCodes<'a> {
    data: &'a [u8],
    at: usize,
}

impl Iterator for StartCodes<'_> {
    type Item = (usize, usize);

    fn next(&mut self) -> Option<Self::Item> {
        while self.at + 3 <= self.data.len() {
            let b = &self.data[self.at..];
            if b[0] == 0 && b[1] == 0 && b[2] == 1 {
                let res = (self.at + 3, 3);
                self.at += 3;
                return Some(res);
            }
            if b.len() >= 4 && b[0] == 0 && b[1] == 0 && b[2] == 0 && b[3] == 1 {
                let res = (self.at + 4, 4);
                self.at += 4;
                return Some(res);
            }
            self.at += 1;
        }
        None
    }
}

fn start_codes(data: &[u8]) -> StartCodes<'_> {
    StartCodes { data, at: 0 }
}

fn h264_keyframe(data: &[u8]) -> bool {
    start_codes(data).any(|(at, _)| at < data.len() && data[at] & 0x1f == 5)
}

fn hevc_keyframe(data: &[u8]) -> bool {
    start_codes(data)
        .any(|(at, _)| at + 1 < data.len() && (16..=21).contains(&((data[at] >> 1) & 0x3f)))
}

fn mpeg2_keyframe(data: &[u8]) -> bool {
    for (at, _) in start_codes(data) {
        if at + 2 < data.len() && data[at] == 0 {
            // picture_header: temporal_reference (10), picture_coding_type (3); I picture = 1.
            let value = ((data[at + 1] as u16) << 8) | data[at + 2] as u16;
            if (value >> 3) & 0x7 == 1 {
                return true;
            }
        }
    }
    false
}

#[derive(Default)]
struct Psi {
    buf: Vec<u8>,
}

impl Psi {
    fn begin(&mut self) {
        self.buf.clear();
    }

    /// Appends a section fragment and returns every complete section.
    fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut sections = Vec::new();
        loop {
            if self.buf.len() < 3 {
                break;
            }
            let total = 3 + ((((self.buf[1] & 0x0f) as usize) << 8) | self.buf[2] as usize);
            if !(3..=MAX_SECTION).contains(&total) {
                self.buf.clear();
                break;
            }
            if self.buf.len() < total {
                break;
            }
            let section: Vec<u8> = self.buf.drain(..total).collect();
            if section[0] == 0xff {
                self.buf.clear();
                break;
            }
            sections.push(section);
        }
        sections
    }
}

pub struct TsDemuxer {
    reader: Reader,
    packet_size: usize,
    /// Offset of the sync byte inside a packet (4 for M2TS, 0 otherwise).
    sync_offset: usize,
    /// First packet alignment in the file.
    start: u64,
    pos: u64,
    streams: Vec<StreamInfo>,
    tracks: HashMap<u16, Track>,
    ignored: HashSet<u16>,
    assigned: HashMap<u16, u32>,
    next_index: u32,
    pat_version: Option<u8>,
    pmt_version: HashMap<u16, u8>,
    pmt_pids: HashSet<u16>,
    psi: HashMap<u16, Psi>,
    continuity: HashMap<u16, u8>,
    resyncs: u64,
    cc_errors: u64,
    queue: VecDeque<Packet>,
    base: Option<i64>,
    probe_start: Option<(u64, i64)>,
    probe_end: Option<(u64, i64)>,
    seek_track: Option<u16>,
    skip_until: Option<i64>,
    duration: Option<Duration>,
    /// First PES timestamp of each PID in the probe window, before unwrapping.
    first_pts: HashMap<u16, i64>,
    /// Earliest first timestamp of the audio and video tracks, in 90 kHz ticks.
    start_pts: Option<i64>,
    eof: bool,
}

impl TsDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::parse(Input::open(path)?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::parse(Input::memory(bytes))
    }

    fn parse(input: Input) -> Result<Self> {
        let mut reader = Reader::new(input);
        let (packet_size, sync_offset, start) = detect(&mut reader)?;
        let mut this = Self {
            reader,
            packet_size,
            sync_offset,
            start,
            pos: start,
            streams: Vec::new(),
            tracks: HashMap::new(),
            ignored: HashSet::new(),
            assigned: HashMap::new(),
            next_index: 0,
            pat_version: None,
            pmt_version: HashMap::new(),
            pmt_pids: HashSet::new(),
            psi: HashMap::new(),
            continuity: HashMap::new(),
            resyncs: 0,
            cc_errors: 0,
            queue: VecDeque::new(),
            base: None,
            probe_start: None,
            probe_end: None,
            seek_track: None,
            skip_until: None,
            duration: None,
            first_pts: HashMap::new(),
            start_pts: None,
            eof: false,
        };
        this.scan()?;
        this.probe_pass()?;
        this.finalize_streams();
        this.start_pts = this.start_pts();
        this.pos = this.start;
        this.eof = false;
        this.queue.clear();
        this.duration = this.estimate_duration();
        for track in this.tracks.values_mut() {
            track.pes = Pes::default();
            track.hold = None;
            track.au = match track.codec {
                Codec::H264 => Some(au::Splitter::new(false)),
                Codec::Hevc => Some(au::Splitter::new(true)),
                _ => None,
            };
            track.split =
                split::Kind::for_codec(&track.codec, track.stream_type).map(split::Splitter::new);
            track.detect_aac = track.codec == Codec::Aac && track.stream_type == 0x0f;
        }
        Ok(this)
    }

    /// Scans a bounded prefix so all streams and an initial timestamp are known before playback.
    fn scan(&mut self) -> Result<()> {
        // PES timestamps and PCRs are kept apart: a muxer may offset one clock and not the
        // other, and a span from a PCR to a PTS measures that offset, not the file.
        let mut probe_start: Option<(u64, i64)> = None;
        let mut probe_end: Option<(u64, i64)> = None;
        let mut pcr_start: Option<(u64, i64)> = None;
        let mut pcr_end: Option<(u64, i64)> = None;
        let mut pos = self.start;
        while pos + self.packet_size as u64 <= self.reader.len() && pos - self.start < PROBE {
            let packet = self.reader.packet(pos, self.packet_size)?;
            let ts = &packet[self.sync_offset..self.sync_offset + PACKET];
            if ts[0] != SYNC {
                pos += self.packet_size as u64;
                continue;
            }
            let pid = (((ts[1] & 0x1f) as u16) << 8) | ts[2] as u16;
            let Ok((adaptation, payload_at)) = Adaptation::parse(ts) else {
                pos += self.packet_size as u64;
                continue;
            };
            if let Some(pcr) = adaptation.pcr {
                let ts90 = pcr;
                if pcr_start.is_none() {
                    pcr_start = Some((pos, ts90));
                }
                pcr_end = Some((pos, ts90));
            }
            let pusi = ts[1] & 0x40 != 0;
            if pusi && payload_at < PACKET && self.tracks.get(&pid).is_some_and(|t| t.probe) {
                let payload = &ts[payload_at..];
                self.probe_track(pid, payload);
            }
            if (pid == 0 || self.pmt_pids.contains(&pid)) && payload_at < PACKET {
                let mut payload = &ts[payload_at..];
                self.observe_psi(pid, pusi, &mut payload)?;
            } else if pusi && payload_at + 14 <= PACKET {
                let payload = &ts[payload_at..];
                if payload[..3] == [0, 0, 1] {
                    let flags = payload[7];
                    let pts = if (flags & 0x80) != 0 || (flags & 0xc0) == 0xc0 {
                        read_timestamp(&payload[9..14])
                    } else {
                        None
                    };
                    if let Some(pts) = pts {
                        self.first_pts.entry(pid).or_insert(pts);
                        let unwrapped = unwrap_ts(pts, self.base.unwrap_or(pts));
                        if Some(pid) == self.seek_track && self.base.is_none() {
                            self.base = Some(unwrapped);
                        }
                        if probe_start.is_none() {
                            probe_start = Some((pos, unwrapped));
                        }
                        probe_end = Some((pos, unwrapped));
                    }
                }
            }
            pos += self.packet_size as u64;
        }
        if probe_start.is_none() {
            (probe_start, probe_end) = (pcr_start, pcr_end);
        }
        self.probe_start = probe_start;
        self.probe_end = probe_end;
        if self.base.is_none()
            && let Some((_, ts)) = self.probe_start
        {
            self.base = Some(ts);
        }
        if self.pmt_version.is_empty() {
            return Err(Error::Unsupported(
                "no PAT/PMT found in the transport stream".into(),
            ));
        }
        Ok(())
    }

    /// Second bounded pass over the probe window with every stream already known.
    ///
    /// A PMT can appear late (some captures repeat it only near the end), so the first pass
    /// discovers the PIDs and this one reads their payloads from the beginning, as FFmpeg's
    /// `find_stream_info` does after `read_header` finds the program tables.
    fn probe_pass(&mut self) -> Result<()> {
        let mut probes: HashMap<u16, ProbeBuf> = HashMap::new();
        let mut probe_bytes = 0usize;
        let mut pos = self.start;
        while pos + self.packet_size as u64 <= self.reader.len() && pos - self.start < PROBE {
            if !self.tracks.values().any(|t| t.probe)
                && (probe_bytes >= rpv_probe::TOTAL_LIMIT
                    || self.tracks.iter().all(|(p, t)| {
                        t.kind == StreamKind::Subtitle
                            || probes
                                .get(p)
                                .is_some_and(|b| b.data.len() >= rpv_probe::TRACK_LIMIT)
                    }))
            {
                break;
            }
            let packet = self.reader.packet(pos, self.packet_size)?;
            let ts = &packet[self.sync_offset..self.sync_offset + PACKET];
            if ts[0] != SYNC {
                pos += self.packet_size as u64;
                continue;
            }
            let pid = (((ts[1] & 0x1f) as u16) << 8) | ts[2] as u16;
            let Ok((_, payload_at)) = Adaptation::parse(ts) else {
                pos += self.packet_size as u64;
                continue;
            };
            if payload_at < PACKET {
                let pusi = ts[1] & 0x40 != 0;
                if pusi && self.tracks.get(&pid).is_some_and(|track| track.probe) {
                    self.probe_track(pid, &ts[payload_at..]);
                }
                collect_probe(
                    &mut probes,
                    &self.tracks,
                    pid,
                    pusi,
                    &ts[payload_at..],
                    &mut probe_bytes,
                );
            }
            pos += self.packet_size as u64;
        }
        self.apply_probes(probes);
        Ok(())
    }

    /// Drops private tracks whose payload never identified a codec and picks the seek anchor.
    fn finalize_streams(&mut self) {
        let unprobed: Vec<(u16, u32)> = self
            .tracks
            .iter()
            .filter(|(_, track)| track.probe)
            .map(|(&pid, track)| (pid, track.index))
            .collect();
        for (pid, index) in unprobed {
            self.tracks.remove(&pid);
            self.ignored.insert(pid);
            self.streams.retain(|stream| stream.index != index);
        }
        if self
            .seek_track
            .is_none_or(|pid| !self.tracks.contains_key(&pid))
        {
            self.seek_track = self
                .streams
                .iter()
                .find(|stream| stream.kind == StreamKind::Video)
                .or_else(|| self.streams.first())
                .map(|stream| {
                    self.tracks
                        .iter()
                        .find(|(_, track)| track.index == stream.index)
                        .map(|(&pid, _)| pid)
                        .unwrap_or(0)
                });
        }
    }

    /// FFmpeg's `start_time`: the earliest first timestamp among the audio and video tracks,
    /// unwrapped against the seek anchor as every packet is.
    fn start_pts(&self) -> Option<i64> {
        let base = self.base?;
        self.first_pts
            .iter()
            .filter(|(pid, _)| {
                self.tracks
                    .get(pid)
                    .is_some_and(|t| matches!(t.kind, StreamKind::Video | StreamKind::Audio))
            })
            .map(|(_, &pts)| unwrap_ts(pts, base))
            .min()
    }

    /// Where the presentation ends, from the final `TAIL` bytes as FFmpeg's
    /// `estimate_timings_from_pts` reads the end of the file: the latest picture plus one
    /// frame interval (the smallest step between consecutive PES timestamps, so B-frame
    /// order does not stretch it), and the last audio PES plus its own length (its bytes at
    /// the byte rate of the PES before it, since one PES may hold several frames).
    fn end_pts(&mut self) -> Option<i64> {
        #[derive(Default)]
        struct Tail {
            /// Start and payload bytes of the PES being read, and of the one before it.
            pes: Option<(i64, u64)>,
            previous: Option<(i64, u64)>,
            latest: i64,
            step: Option<i64>,
            video: bool,
        }
        let base = self.base?;
        let len = self.reader.len();
        let size = self.packet_size as u64;
        // The tail need not be on the packet grid of the start: find its own sync.
        let mut pos = self
            .resync_at(len.saturating_sub(TAIL).max(self.start))
            .ok()??;
        let mut tracks: HashMap<u16, Tail> = HashMap::new();
        while pos + size <= len {
            let Ok(packet) = self.reader.packet(pos, self.packet_size) else {
                break;
            };
            let ts = &packet[self.sync_offset..self.sync_offset + PACKET];
            if ts[0] != SYNC {
                match self.resync_at(pos + 1) {
                    Ok(Some(next)) if next > pos => {
                        pos = next;
                        continue;
                    }
                    _ => break,
                }
            }
            pos += size;
            let pid = (((ts[1] & 0x1f) as u16) << 8) | ts[2] as u16;
            let Some(video) = self.tracks.get(&pid).and_then(|t| match t.kind {
                StreamKind::Video => Some(true),
                StreamKind::Audio => Some(false),
                StreamKind::Subtitle => None,
            }) else {
                continue;
            };
            let Ok((_, payload_at)) = Adaptation::parse(ts) else {
                continue;
            };
            if payload_at >= PACKET {
                continue;
            }
            let payload = &ts[payload_at..];
            let tail = tracks.entry(pid).or_default();
            tail.video = video;
            let pts = (ts[1] & 0x40 != 0
                && payload.len() >= 14
                && payload[..3] == [0, 0, 1]
                && payload[7] & 0x80 != 0)
                .then(|| read_timestamp(&payload[9..14]))
                .flatten();
            let Some(pts) = pts else {
                if let Some((_, bytes)) = &mut tail.pes {
                    *bytes += payload.len() as u64;
                }
                continue;
            };
            let pts = unwrap_ts(pts, base);
            let header = (9 + payload[8] as usize).min(payload.len());
            if let Some((last, _)) = tail.pes {
                let step = pts - last;
                if video && (1..=90_000).contains(&step) {
                    tail.step = Some(tail.step.map_or(step, |s| s.min(step)));
                }
                tail.previous = tail.pes;
                tail.latest = tail.latest.max(pts);
            } else {
                tail.latest = pts;
            }
            tail.pes = Some((pts, (payload.len() - header) as u64));
        }
        tracks
            .into_values()
            .filter_map(|tail| {
                let (pts, bytes) = tail.pes?;
                if tail.video {
                    return Some(tail.latest + tail.step.unwrap_or(0));
                }
                // Audio: this PES lasts its bytes at the previous PES's byte rate.
                let Some((before, before_bytes)) = tail.previous else {
                    return Some(tail.latest);
                };
                let span = pts - before;
                let length = if before_bytes > 0 && (1..=180_000).contains(&span) {
                    (bytes as i128 * span as i128 / before_bytes as i128) as i64
                } else {
                    0
                };
                Some(tail.latest.max(pts + length))
            })
            .max()
    }

    /// From the start time to the last timestamp in the file; without either, a
    /// constant-bitrate estimate from the timestamps seen in the probe prefix.
    fn estimate_duration(&mut self) -> Option<Duration> {
        if let (Some(start), Some(end)) = (self.start_pts.or(self.base), self.end_pts())
            && end > start
        {
            return Some(Duration::from_nanos(
                ((end - start) as u64).saturating_mul(100_000) / 9,
            ));
        }
        self.probe_estimate()
    }

    fn probe_estimate(&self) -> Option<Duration> {
        let (Some((start_at, start_ts)), Some((end_at, end_ts))) =
            (self.probe_start, self.probe_end)
        else {
            return None;
        };
        if end_at <= start_at || end_ts <= start_ts {
            return None;
        }
        let span = (end_ts - start_ts) as f64 / 90_000.0;
        let scaled = span * (self.reader.len().saturating_sub(self.start)) as f64
            / (end_at - start_at) as f64;
        (scaled.is_finite() && scaled > 0.0).then(|| Duration::from_secs_f64(scaled))
    }

    pub fn packet_size(&self) -> usize {
        self.packet_size
    }

    pub fn resyncs(&self) -> u64 {
        self.resyncs
    }

    pub fn continuity_errors(&self) -> u64 {
        self.cc_errors
    }

    fn observe_psi(&mut self, pid: u16, pusi: bool, payload: &mut &[u8]) -> Result<()> {
        if pusi {
            let Some(&pointer) = payload.first() else {
                return Ok(());
            };
            if 1 + pointer as usize > payload.len() {
                return Ok(());
            }
            *payload = &payload[1 + pointer as usize..];
            self.psi.entry(pid).or_default().begin();
        }
        let psi = self.psi.entry(pid).or_default();
        let sections = psi.push(payload);
        if sections.is_empty() {
            return Ok(());
        }
        for section in sections {
            self.parse_section(pid, &section)?;
        }
        Ok(())
    }

    fn parse_section(&mut self, pid: u16, section: &[u8]) -> Result<()> {
        if section.len() < 8 {
            return Ok(());
        }
        match section[0] {
            0x00 => self.parse_pat(section),
            0x02 => self.parse_pmt(pid, section),
            _ => Ok(()),
        }
    }

    fn parse_pat(&mut self, section: &[u8]) -> Result<()> {
        let length = (((section[1] & 0x0f) as usize) << 8) | section[2] as usize;
        if length < 9 || section.len() < 3 + length - 4 {
            return Ok(());
        }
        let version = (section[5] >> 1) & 0x1f;
        if self.pat_version == Some(version) {
            return Ok(());
        }
        self.pat_version = Some(version);
        let end = 3 + length - 4;
        let mut at = 8;
        while at + 4 <= end {
            let program = ((section[at] as u16) << 8) | section[at + 1] as u16;
            let pmt = (((section[at + 2] & 0x1f) as u16) << 8) | section[at + 3] as u16;
            if program != 0 {
                self.pmt_pids.insert(pmt);
                self.psi.entry(pmt).or_default();
            }
            at += 4;
        }
        Ok(())
    }

    fn parse_pmt(&mut self, pid: u16, section: &[u8]) -> Result<()> {
        let length = (((section[1] & 0x0f) as usize) << 8) | section[2] as usize;
        if length < 13 || section.len() < 3 + length - 4 {
            return Ok(());
        }
        let version = (section[5] >> 1) & 0x1f;
        if self.pmt_version.get(&pid) == Some(&version) {
            return Ok(());
        }
        self.pmt_version.insert(pid, version);
        let end = 3 + length - 4;
        let program_info = (((section[10] & 0x0f) as usize) << 8) | section[11] as usize;
        let program_registration = section.get(12..12 + program_info).and_then(registration);
        let mut at = 12 + program_info;
        while at + 5 <= end {
            let stream_type = section[at];
            let es_pid = (((section[at + 1] & 0x1f) as u16) << 8) | section[at + 2] as u16;
            let es_len = (((section[at + 3] & 0x0f) as usize) << 8) | section[at + 4] as usize;
            let Some(descriptors) = section.get(at + 5..at + 5 + es_len) else {
                break;
            };
            self.add_stream(es_pid, stream_type, descriptors, program_registration);
            at += 5 + es_len;
        }
        Ok(())
    }

    fn add_stream(
        &mut self,
        pid: u16,
        stream_type: u8,
        descriptors: &[u8],
        program_registration: Option<[u8; 4]>,
    ) {
        let mapped = stream_map(stream_type, descriptors, program_registration);
        if let Some(&index) = self.assigned.get(&pid) {
            // A PMT may declare the same PID twice with different stream types. The FATE
            // AC-3 sample does exactly that: an MPEG-audio entry followed by a private-data
            // entry carrying the AC-3 descriptor. FFmpeg reuses the stream and remaps the
            // codec, so the later declaration must update the existing track.
            let Some((kind, codec)) = mapped else {
                return;
            };
            if let Some(info) = self.streams.iter_mut().find(|stream| stream.index == index) {
                if info.language.is_none() {
                    info.language = language_of(descriptors);
                }
                info.kind = kind;
                info.codec = codec.clone();
            }
            let remap = self.tracks.get(&pid).is_none_or(|track| {
                track.kind != kind || track.codec != codec || track.stream_type != stream_type
            });
            if remap {
                self.tracks
                    .insert(pid, Track::new(index, kind, codec, stream_type));
            }
            return;
        }
        let Some((kind, codec)) = mapped else {
            self.ignored.insert(pid);
            return;
        };
        let index = self.next_index;
        self.next_index += 1;
        self.assigned.insert(pid, index);
        let language = language_of(descriptors);
        self.streams.push(StreamInfo {
            index,
            kind,
            codec: codec.clone(),
            time_base: Rational {
                num: 1,
                den: 90_000,
            },
            language,
            title: None,
            default: false,
            forced: false,
            extradata: Vec::new(),
            width: 0,
            height: 0,
            sample_rate: 0,
            channels: 0,
        });
        self.tracks
            .insert(pid, Track::new(index, kind, codec, stream_type));
        let prefer = match self.seek_track.and_then(|pid| self.tracks.get(&pid)) {
            None => true,
            Some(current) if current.kind == StreamKind::Video => false,
            Some(_) => kind == StreamKind::Video,
        };
        if prefer {
            self.seek_track = Some(pid);
        }
    }

    /// Fills picture size and audio parameters from the headers gathered in the probe window.
    ///
    /// A stream whose header was not reached keeps zero fields, exactly like FFmpeg reporting
    /// an unknown size for a stream it could not parse.
    fn apply_probes(&mut self, probes: HashMap<u16, ProbeBuf>) {
        for (pid, buffer) in probes {
            let Some(track) = self.tracks.get(&pid) else {
                continue;
            };
            let index = track.index;
            let probe = rpv_probe::probe(&track.codec, &buffer.data);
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
            }
            if let Some(codec) = probe.codec
                && let Some(track) = self.tracks.get_mut(&pid)
                && track.codec != codec
            {
                track.codec = codec;
                track.split = split::Kind::for_codec(&track.codec, track.stream_type)
                    .map(split::Splitter::new);
            }
        }
    }

    fn read_packet_impl(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(packet) = self.queue.pop_front() {
                return Ok(Some(packet));
            }
            if self.eof {
                return Ok(None);
            }
            if self.pos + self.packet_size as u64 > self.reader.len() {
                self.finish();
                continue;
            }
            self.step()?;
        }
    }

    fn step(&mut self) -> Result<()> {
        let at = self.pos;
        let packet = self.reader.packet(at, self.packet_size)?;
        self.pos += self.packet_size as u64;
        let ts = &packet[self.sync_offset..self.sync_offset + PACKET];
        if ts[0] != SYNC {
            self.resyncs += 1;
            match self.resync_at(at + 1)? {
                Some(next) => self.pos = next,
                None => self.pos = self.reader.len(),
            }
            return Ok(());
        }
        let pid = (((ts[1] & 0x1f) as u16) << 8) | ts[2] as u16;
        if pid == 0x1fff {
            return Ok(());
        }
        let Ok((adaptation, payload_at)) = Adaptation::parse(ts) else {
            return Ok(());
        };
        let has_payload = (ts[3] >> 4) & 1 != 0;
        let pusi = ts[1] & 0x40 != 0;
        let cc = ts[3] & 0x0f;
        if has_payload {
            if let Some(&previous) = self.continuity.get(&pid)
                && !adaptation.discontinuity
                && (previous + 1) & 0x0f != cc
            {
                self.cc_errors += 1;
            }
            self.continuity.insert(pid, cc);
        } else if adaptation.discontinuity {
            self.continuity.remove(&pid);
        }
        if !has_payload || payload_at >= PACKET {
            return Ok(());
        }
        let payload = &ts[payload_at..];
        if pid == 0 || self.pmt_pids.contains(&pid) {
            self.observe_psi(pid, pusi, &mut &payload[..])?;
            return Ok(());
        }
        if self.ignored.contains(&pid) {
            return Ok(());
        }
        if !self.tracks.contains_key(&pid) {
            return Ok(());
        }
        if pusi {
            if self.tracks.get(&pid).is_some_and(|t| t.probe) {
                self.probe_track(pid, payload);
            }
            self.flush_track(pid);
            if let Some(track) = self.tracks.get_mut(&pid) {
                track.pes.start(adaptation.random_access);
            }
        }
        let mut ready = false;
        if let Some(track) = self.tracks.get_mut(&pid) {
            track.pes.push(payload);
            ready = track.pes.ready();
        }
        if ready {
            self.flush_track(pid);
        }
        Ok(())
    }

    /// Sniffs a private stream's first payload, as FFmpeg's probe stage does.
    fn probe_track(&mut self, pid: u16, payload: &[u8]) {
        if payload.len() < 14 || payload[..3] != [0, 0, 1] {
            return;
        }
        let header = 9 + payload[8] as usize;
        let Some(data) = payload.get(header..) else {
            return;
        };
        let (kind, codec) = if data.len() >= 4 && data[0] == 0x0b && data[1] == 0x77 {
            let sync_at = |size: Option<usize>| {
                size.and_then(|size| data.get(size..))
                    .is_some_and(|tail| tail.len() >= 2 && tail[0] == 0x0b && tail[1] == 0x77)
            };
            let ac3_next = sync_at(split::frame_size_for(split::Kind::Ac3, data));
            let eac3_next = sync_at(split::frame_size_for(split::Kind::Eac3, data));
            let codec = if eac3_next && !ac3_next {
                Codec::Eac3
            } else {
                Codec::Ac3
            };
            (StreamKind::Audio, codec)
        } else if data.len() >= 4
            && data[0] == 0xf8
            && data[1] == 0x72
            && data[2] == 0x6f
            && data[3] == 0xba
        {
            (StreamKind::Audio, Codec::TrueHd)
        } else if data.len() >= 4
            && matches!(
                &data[..4],
                [0x7f, 0xfe, 0x80, 0x01]
                    | [0xfe, 0x7f, 0x01, 0x80]
                    | [0x1f, 0xff, 0xe8, 0x00]
                    | [0xff, 0x1f, 0x00, 0xe8]
            )
        {
            (StreamKind::Audio, Codec::Dts)
        } else if data.len() >= 2 && data[0] == 0xff && (data[1] & 0xf6) == 0xf0 {
            (StreamKind::Audio, Codec::Aac)
        } else if data.len() >= 2 && data[0] == 0x20 && data[1] == 0x00 {
            (StreamKind::Subtitle, Codec::DvbSub)
        } else if data.len() >= 2 && data[0] == b'P' && data[1] == b'G' {
            (StreamKind::Subtitle, Codec::Pgs)
        } else if let Some((at, _)) = start_codes(data).next() {
            if at + 1 >= data.len() {
                return;
            }
            // HEVC parameter sets and IRAP pictures identify the codec unambiguously.
            let nal = (data[at] >> 1) & 0x3f;
            if matches!(nal, 32..=35 | 39 | 16..=21) {
                (StreamKind::Video, Codec::Hevc)
            } else if matches!(nal, 7 | 8 | 5 | 1 | 6 | 9) {
                (StreamKind::Video, Codec::H264)
            } else {
                return;
            }
        } else {
            return;
        };
        let Some(track) = self.tracks.get_mut(&pid) else {
            return;
        };
        track.kind = kind;
        track.codec = codec.clone();
        track.split = split::Kind::for_codec(&codec, track.stream_type).map(split::Splitter::new);
        track.au = match codec {
            Codec::H264 => Some(au::Splitter::new(false)),
            Codec::Hevc => Some(au::Splitter::new(true)),
            _ => None,
        };
        track.probe = false;
        let index = track.index;
        if let Some(info) = self.streams.iter_mut().find(|s| s.index == index) {
            info.kind = kind;
            info.codec = codec;
        }
    }

    fn flush_track(&mut self, pid: u16) {
        let base = self.base;
        let skip = self.skip_until;
        let mut out = Vec::new();
        let mut reached = false;
        if let Some(track) = self.tracks.get_mut(&pid) {
            reached = track.flush(base, skip, &mut out);
        }
        if reached {
            self.skip_until = None;
        }
        self.queue.extend(out);
    }

    fn finish(&mut self) {
        if self.eof {
            return;
        }
        self.eof = true;
        let mut pids: Vec<u16> = self.tracks.keys().copied().collect();
        pids.sort_unstable();
        for pid in pids {
            self.flush_track(pid);
        }
        let mut order: Vec<(u32, u16)> = self
            .tracks
            .iter()
            .map(|(&pid, track)| (track.index, pid))
            .collect();
        order.sort_unstable();
        let mut out = Vec::new();
        for (_, pid) in order {
            if let Some(track) = self.tracks.get_mut(&pid) {
                track.finish(&mut out);
            }
        }
        self.queue.extend(out);
    }

    fn resync_at(&mut self, from: u64) -> Result<Option<u64>> {
        let mut at = from;
        while at < self.reader.len() {
            let take = (512 << 10).min(self.reader.len() - at);
            let block = self.reader.read(at, take as usize)?.to_vec();
            for (i, &byte) in block.iter().enumerate() {
                if byte != SYNC {
                    continue;
                }
                let sync_pos = at + i as u64;
                let Some(start) = sync_pos.checked_sub(self.sync_offset as u64) else {
                    continue;
                };
                if start < self.start {
                    continue;
                }
                if self.sync_ok(start)? {
                    return Ok(Some(start));
                }
            }
            at += take.saturating_sub(2 * self.packet_size as u64);
            if take < 512 << 10 {
                break;
            }
        }
        Ok(None)
    }

    fn sync_ok(&mut self, at: u64) -> Result<bool> {
        for k in 0..3 {
            let packet_at = at + (k * self.packet_size) as u64;
            let sync_at = packet_at + self.sync_offset as u64;
            if sync_at >= self.reader.len() {
                return Ok(k >= 1);
            }
            let byte = self.reader.read(sync_at, 1)?[0];
            if byte != SYNC {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn aligned(&self, at: u64) -> u64 {
        if at <= self.start {
            return self.start;
        }
        self.start + ((at - self.start) / self.packet_size as u64) * self.packet_size as u64
    }

    fn timestamp_at(&mut self, at: u64) -> Option<i64> {
        let mut pos = self.aligned(at);
        let end = self.reader.len();
        let mut fallback = None;
        for _ in 0..2048 {
            if pos + self.packet_size as u64 > end {
                break;
            }
            let packet = self.reader.packet(pos, self.packet_size).ok()?;
            let ts = &packet[self.sync_offset..self.sync_offset + PACKET];
            if ts[0] != SYNC {
                pos += self.packet_size as u64;
                continue;
            }
            let pid = (((ts[1] & 0x1f) as u16) << 8) | ts[2] as u16;
            let (adaptation, payload_at) = Adaptation::parse(ts).ok()?;
            if let Some(pcr) = adaptation.pcr {
                let value = pcr;
                return Some(unwrap_ts(value, self.base.unwrap_or(value)));
            }
            if ts[1] & 0x40 != 0
                && payload_at + 14 <= PACKET
                && (Some(pid) == self.seek_track
                    || (self.seek_track.is_none() && !self.tracks.is_empty()))
            {
                let payload = &ts[payload_at..];
                if payload[..3] == [0, 0, 1]
                    && ((payload[7] & 0xc0) >> 6) >= 0b10
                    && let Some(pts) = read_timestamp(&payload[9..14])
                {
                    let value = unwrap_ts(pts, self.base.unwrap_or(pts));
                    if fallback.is_none() {
                        fallback = Some(value);
                    }
                }
            }
            pos += self.packet_size as u64;
        }
        fallback
    }

    /// Refines the bisection window to the last packet whose clock has not passed the target.
    fn refine(&mut self, at: u64, target: i64) -> u64 {
        let mut pos = self.aligned(at);
        let end = self.reader.len().min(pos.saturating_add(BISECT_WINDOW));
        let mut last = pos;
        while pos + self.packet_size as u64 <= end {
            let Ok(packet) = self.reader.packet(pos, self.packet_size) else {
                break;
            };
            let ts = &packet[self.sync_offset..self.sync_offset + PACKET];
            if ts[0] == SYNC {
                let pid = (((ts[1] & 0x1f) as u16) << 8) | ts[2] as u16;
                if let Ok((adaptation, payload_at)) = Adaptation::parse(ts) {
                    let mut clock = adaptation.pcr;
                    if clock.is_none()
                        && ts[1] & 0x40 != 0
                        && payload_at + 14 <= PACKET
                        && Some(pid) == self.seek_track
                    {
                        let payload = &ts[payload_at..];
                        if payload[..3] == [0, 0, 1] && (payload[7] & 0x80) != 0 {
                            clock = read_timestamp(&payload[9..14]);
                        }
                    }
                    if let Some(clock) = clock {
                        let value = unwrap_ts(clock, self.base.unwrap_or(clock));
                        if value <= target {
                            last = pos;
                        } else {
                            break;
                        }
                    }
                }
            }
            pos += self.packet_size as u64;
        }
        last
    }

    fn bisect(&mut self, target: i64) -> u64 {
        if self.base.is_none() {
            return self.start;
        }
        let mut lo = self.start;
        let mut hi = self.reader.len();
        while hi.saturating_sub(lo) > BISECT_WINDOW {
            let mid = self.aligned(lo + (hi - lo) / 2);
            if mid <= lo {
                break;
            }
            match self.timestamp_at(mid) {
                Some(time) if time < target => lo = mid,
                Some(_) => hi = mid,
                None => lo = mid,
            }
        }
        lo
    }

    fn find_keyframe(&mut self, before: u64, target: i64) -> Option<u64> {
        let pid = self.seek_track?;
        let codec = self.tracks.get(&pid)?.codec.clone();
        let mut at = self.aligned(before);
        let floor = self.start.max(at.saturating_sub(KEYFRAME_LOOKBACK));
        while at >= floor {
            let packet = self.reader.packet(at, self.packet_size).ok()?;
            let ts = &packet[self.sync_offset..self.sync_offset + PACKET];
            if ts[0] == SYNC {
                let packet_pid = (((ts[1] & 0x1f) as u16) << 8) | ts[2] as u16;
                if packet_pid == pid && ts[1] & 0x40 != 0 {
                    let (adaptation, payload_at) = Adaptation::parse(ts).ok()?;
                    let payload = &ts[payload_at..];
                    if payload.len() >= 14 && payload[..3] == [0, 0, 1] && (payload[7] & 0x80) != 0
                    {
                        let header = 9 + payload[8] as usize;
                        let Some(pts) = read_timestamp(&payload[9..14]) else {
                            if at == self.start {
                                break;
                            }
                            at -= self.packet_size as u64;
                            continue;
                        };
                        let value = unwrap_ts(pts, self.base.unwrap_or(pts));
                        let key = adaptation.random_access
                            || match codec {
                                Codec::H264 => payload.get(header..).is_some_and(h264_keyframe),
                                Codec::Hevc => payload.get(header..).is_some_and(hevc_keyframe),
                                Codec::Mpeg1 | Codec::Mpeg2 => {
                                    payload.get(header..).is_some_and(mpeg2_keyframe)
                                }
                                _ => false,
                            };
                        if key && value <= target {
                            return Some(at);
                        }
                    }
                }
            }
            if at == self.start {
                break;
            }
            at = at.saturating_sub(self.packet_size as u64);
        }
        None
    }
}

impl Demuxer for TsDemuxer {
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
        self.start_pts
            .filter(|&pts| pts > 0)
            .map(|pts| Duration::from_nanos((pts as u64).saturating_mul(100_000) / 9))
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        self.read_packet_impl()
    }

    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        // Packet timestamps are unwrapped near the anchor, so the target is too.
        let target = unwrap_ts(
            (to.as_nanos() * 9 / 100_000).min(i64::MAX as u128) as i64,
            self.base.unwrap_or(0),
        );
        let at = self.bisect(target);
        let mut at = self.refine(at, target);
        match mode {
            SeekMode::Keyframe => {
                if let Some(key) = self.find_keyframe(at, target) {
                    at = key;
                } else {
                    at = self.start;
                }
                self.skip_until = None;
            }
            SeekMode::Exact => self.skip_until = Some(target),
        }
        self.pos = at;
        self.eof = false;
        self.queue.clear();
        self.psi.clear();
        self.continuity.clear();
        for track in self.tracks.values_mut() {
            track.pes = Pes::default();
            track.hold = None;
            track.last_pts = None;
            track.au = match track.codec {
                Codec::H264 => Some(au::Splitter::new(false)),
                Codec::Hevc => Some(au::Splitter::new(true)),
                _ => None,
            };
            track.split =
                split::Kind::for_codec(&track.codec, track.stream_type).map(split::Splitter::new);
            track.detect_aac = track.codec == Codec::Aac && track.stream_type == 0x0f;
        }
        Ok(())
    }
}

/// Whether a file of unknown type is a transport stream, as FFmpeg's `mpegts_probe` decides:
/// in blocks of up to 100 packets, the transport packet headers that line up at one of the
/// 188/192/204-byte spacings, less the noise of headers at other offsets, must stand out. A
/// few `0x47` bytes that happen to sit 188 bytes apart in an MP3 or other file do not.
pub fn is_transport_stream(path: &Path) -> Result<bool> {
    let mut reader = Reader::new(Input::open(path)?);
    let take = reader.len().min(512 << 10) as usize;
    if !probe_score(reader.read(0, take)?) {
        return Ok(false);
    }
    match detect(&mut reader) {
        Ok(_) => Ok(true),
        Err(Error::Unsupported(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// FFmpeg's `analyze` with `probe` set: the most headers that share one offset modulo
/// `size`, less a tenth of the headers beyond ten times that count. A header counts when its
/// PID is the null PID or its adaptation field control is not the reserved zero.
fn sync_score(data: &[u8], size: usize) -> i64 {
    let mut stat = [0i64; DVHS_PACKET];
    let (mut all, mut best) = (0i64, 0i64);
    for i in 0..data.len().saturating_sub(3) {
        if data[i] != SYNC {
            continue;
        }
        let pid = u16::from_be_bytes([data[i + 1], data[i + 2]]) & 0x1fff;
        if pid == 0x1fff || data[i + 3] & 0x30 != 0 {
            let slot = &mut stat[i % size];
            *slot += 1;
            all += 1;
            best = best.max(*slot);
        }
    }
    best - (all - 10 * best).max(0) / 10
}

/// FFmpeg's `mpegts_probe` acceptance over the first bytes of a file.
fn probe_score(data: &[u8]) -> bool {
    const CHECK_COUNT: i64 = 10;
    const CHECK_BLOCK: usize = 100;
    let count = data.len() / DVHS_PACKET;
    if count == 0 {
        return false;
    }
    let (mut sum, mut max) = (0i64, 0i64);
    for first in (0..count).step_by(CHECK_BLOCK) {
        let left = (count - first).min(CHECK_BLOCK);
        let score = [PACKET, M2TS_PACKET, DVHS_PACKET]
            .into_iter()
            .map(|size| sync_score(&data[size * first..size * (first + left)], size))
            .max()
            .unwrap();
        sum += score;
        max = max.max(score);
    }
    let count = count as i64;
    let sum = sum * CHECK_COUNT / count;
    let max = max * CHECK_COUNT / CHECK_BLOCK as i64;
    sum > 6 || count > CHECK_COUNT && max > 6
}

fn detect(reader: &mut Reader) -> Result<(usize, usize, u64)> {
    let take = reader.len().min(512 << 10) as usize;
    let block = reader.read(0, take)?;
    let mut best: Option<(u32, usize, usize, u64)> = None;
    for (i, &byte) in block.iter().enumerate() {
        if byte != SYNC {
            continue;
        }
        for (size, extra) in [(PACKET, 0usize), (M2TS_PACKET, 4usize), (DVHS_PACKET, 0)] {
            let Some(start) = i.checked_sub(extra) else {
                continue;
            };
            let mut score = 0u32;
            for k in 0..16usize {
                let sync_at = start + k * size + extra;
                let Some(&value) = block.get(sync_at) else {
                    break;
                };
                if value != SYNC {
                    break;
                }
                score += 1;
            }
            if score >= 3 && best.is_none_or(|(best_score, ..)| score > best_score) {
                best = Some((score, size, extra, start as u64));
            }
        }
    }
    let Some((_, size, sync_offset, start)) = best else {
        return Err(Error::Unsupported("not an MPEG transport stream".into()));
    };
    Ok((size, sync_offset, start))
}

fn language_of(descriptors: &[u8]) -> Option<String> {
    let mut at = 0;
    while at + 2 <= descriptors.len() {
        let tag = descriptors[at];
        let len = descriptors[at + 1] as usize;
        let Some(body) = descriptors.get(at + 2..at + 2 + len) else {
            break;
        };
        let code = match tag {
            0x0a if body.len() >= 3 => Some(&body[..3]),
            // DVB subtitling (0x59) and teletext (0x56) descriptors start with the
            // ISO 639 language.
            0x59 | 0x56 if body.len() >= 3 => Some(&body[..3]),
            _ => None,
        };
        if let Some(code) = code {
            // ISO 639 codes are three letters, but a two-letter code is terminated by
            // NUL in the fourth byte (`es\0\0`); FFmpeg treats it as a C string.
            let end = code.iter().position(|&b| b == 0).unwrap_or(code.len());
            if end >= 2 && code[..end].iter().all(u8::is_ascii_alphabetic) {
                return Some(String::from_utf8_lossy(&code[..end]).into_owned());
            }
        }
        at += 2 + len;
    }
    None
}

fn registration(descriptors: &[u8]) -> Option<[u8; 4]> {
    let mut at = 0;
    while at + 2 <= descriptors.len() {
        let tag = descriptors[at];
        let len = descriptors[at + 1] as usize;
        if tag == 0x05
            && let Some(body) = descriptors.get(at + 2..at + 6)
        {
            return Some([body[0], body[1], body[2], body[3]]);
        }
        at += 2 + len;
    }
    None
}

fn registration_codec(tag: [u8; 4]) -> Option<(StreamKind, Codec)> {
    let mapped = match &tag {
        b"AC-3" => (StreamKind::Audio, Codec::Ac3),
        b"AC-4" => (StreamKind::Audio, Codec::Other("ac4".into())),
        b"EAC3" => (StreamKind::Audio, Codec::Eac3),
        b"DTS1" | b"DTS2" | b"DTS3" => (StreamKind::Audio, Codec::Dts),
        b"HEVC" => (StreamKind::Video, Codec::Hevc),
        b"VVC " => (StreamKind::Video, Codec::Other("vvc".into())),
        b"VC-1" => (StreamKind::Video, Codec::Vc1),
        b"drac" => (StreamKind::Video, Codec::Other("dirac".into())),
        b"Opus" => (StreamKind::Audio, Codec::Opus),
        b"BSSD" => (StreamKind::Audio, Codec::Other("s302m".into())),
        _ => return None,
    };
    Some(mapped)
}

/// Codec selected by a private-stream descriptor list, in the order the descriptors appear.
///
/// FFmpeg walks the ES descriptor list once and the first descriptor that names a codec
/// wins, so a registration descriptor appearing before an AC-3 descriptor must take
/// precedence (and the other way around).
fn descriptor_codec(descriptors: &[u8]) -> Option<(StreamKind, Codec)> {
    let mut at = 0;
    while at + 2 <= descriptors.len() {
        let tag = descriptors[at];
        let len = descriptors[at + 1] as usize;
        let Some(body) = descriptors.get(at + 2..at + 2 + len) else {
            break;
        };
        let mapped = match tag {
            0x05 if body.len() >= 4 => registration_codec([body[0], body[1], body[2], body[3]]),
            0x6a => Some((StreamKind::Audio, Codec::Ac3)),
            0x7a => Some((StreamKind::Audio, Codec::Eac3)),
            0x7b => Some((StreamKind::Audio, Codec::Dts)),
            // Teletext is recognised but has no decoder; the track is still marked
            // as a subtitle so the player can hide it instead of treating it as audio.
            0x56 => Some((StreamKind::Subtitle, Codec::Other("dvb_teletext".into()))),
            0x59 => Some((StreamKind::Subtitle, Codec::DvbSub)),
            // ARIB caption (STD-B24): data_component_id 0x0008 or 0x0012.
            0xfd if body.len() >= 2
                && matches!(u16::from_be_bytes([body[0], body[1]]), 0x0008 | 0x0012) =>
            {
                Some((StreamKind::Subtitle, Codec::Other("arib_caption".into())))
            }
            _ => None,
        };
        if mapped.is_some() {
            return mapped;
        }
        at += 2 + len;
    }
    None
}

fn stream_map(
    stream_type: u8,
    descriptors: &[u8],
    program_registration: Option<[u8; 4]>,
) -> Option<(StreamKind, Codec)> {
    let registration = registration(descriptors);
    let hdmv = matches!(
        registration,
        Some([b'H', b'D', b'M', b'V'] | [b'H', b'D', b'P', b'R'])
    ) || matches!(
        program_registration,
        Some([b'H', b'D', b'M', b'V'] | [b'H', b'D', b'P', b'R'])
    );
    let mapped = match stream_type {
        0x01 | 0x02 => (StreamKind::Video, Codec::Mpeg2),
        0x03 | 0x04 => (StreamKind::Audio, Codec::Mp2),
        0x0f | 0x1c | 0xcf => (StreamKind::Audio, Codec::Aac),
        0x11 => (StreamKind::Audio, Codec::Aac),
        0x10 => (StreamKind::Video, Codec::Mpeg4Asp),
        0x1b | 0x20 | 0xdb => (StreamKind::Video, Codec::H264),
        0x24 => (StreamKind::Video, Codec::Hevc),
        0x42 => (StreamKind::Video, Codec::Other("cavs".into())),
        0xea => (StreamKind::Video, Codec::Vc1),
        0x80 if hdmv => (StreamKind::Audio, Codec::Other("pcm_bluray".into())),
        0x81 | 0xc1 => (StreamKind::Audio, Codec::Ac3),
        0x82 | 0x85 if hdmv => (StreamKind::Audio, Codec::Dts),
        0x83 if hdmv => (StreamKind::Audio, Codec::TrueHd),
        0x84 | 0xa1 if hdmv => (StreamKind::Audio, Codec::Eac3),
        0x86 if hdmv => (StreamKind::Audio, Codec::Dts),
        0x87 | 0xc2 => (StreamKind::Audio, Codec::Eac3),
        0x8a | 0xa2 => (StreamKind::Audio, Codec::Dts),
        0x90 if hdmv => (StreamKind::Subtitle, Codec::Pgs),
        0x92 if hdmv => (
            StreamKind::Subtitle,
            Codec::Other("hdmv_text_subtitle".into()),
        ),
        // Private PES: the codec comes from the descriptor list. FFmpeg probes the
        // payload when no descriptor names it.
        0x06 => descriptor_codec(descriptors)
            .unwrap_or((StreamKind::Audio, Codec::Other("bin_data".into()))),
        // Unregistered Blu-ray private types (some muxers write them in plain TS) are probed.
        _ if matches!(
            stream_type,
            0x80 | 0x82 | 0x83 | 0x84 | 0x85 | 0x90 | 0x92 | 0xa1 | 0xa2
        ) =>
        {
            (StreamKind::Audio, Codec::Other("bin_data".into()))
        }
        _ => return None,
    };
    Some(mapped)
}
