//! Elementary-stream framing, equivalent to the FFmpeg full parsers the
//! bridge runs for every program-stream track.
//!
//! The demuxer itself hands out PES payloads; FFmpeg's `av_read_frame` passes
//! each payload through the codec parser and returns whole frames instead.
//! Packet boundaries, timestamps and keyframe flags are therefore defined by
//! the parsers, and this module reproduces them:
//!
//! - MPEG-1/2 video uses `mpeg1_find_frame_end`'s state machine, including its
//!   field-picture handling, and stamps a frame with the PES that contains its
//!   picture start code;
//! - MPEG audio, AC-3, E-AC-3, DTS and ADTS are split at codec frame
//!   boundaries with one-frame lookahead where the reference parser needs the
//!   next header;
//! - DVD subpictures are reassembled from the SPU length prefix and can span
//!   several PES packets.

/// One finished packet: bytes, PTS, DTS and duration in 90 kHz ticks.
pub type Frame = (Vec<u8>, Option<i64>, Option<i64>, Option<i64>);

/// A byte range of the buffered elementary stream that came from one PES.
#[derive(Clone, Copy, Debug)]
struct Segment {
    start: usize,
    end: usize,
    pts: Option<i64>,
    dts: Option<i64>,
    /// Timestamp already given to an earlier frame.
    consumed: bool,
}

/// MPEG-1/2 video frame splitter.
pub struct VideoSplitter {
    buf: Vec<u8>,
    segments: Vec<Segment>,
    /// Next byte to examine.
    scan: usize,
    /// Last four start-code bytes, like `ParseContext::state`.
    state: u32,
    /// `frame_start_found` of `mpeg1_find_frame_end`: 0..=4.
    frame_start_found: i32,
    /// Timestamp of the frame whose picture start code was last seen.
    picture_ts: (Option<i64>, Option<i64>),
}

impl VideoSplitter {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            segments: Vec::new(),
            scan: 0,
            state: 0,
            frame_start_found: 0,
            picture_ts: (None, None),
        }
    }

    pub fn feed(&mut self, data: &[u8], pts: Option<i64>, dts: Option<i64>, out: &mut Vec<Frame>) {
        let start = self.buf.len();
        let end = start + data.len();
        self.segments.push(Segment {
            start,
            end,
            pts,
            dts,
            consumed: false,
        });
        self.buf.extend_from_slice(data);
        self.drain(out);
    }

    pub fn finish(&mut self, out: &mut Vec<Frame>) {
        if !self.buf.is_empty() {
            let data = std::mem::take(&mut self.buf);
            let (pts, dts) = self.picture_ts;
            out.push((data, pts, dts, None));
        }
        self.segments.clear();
        self.scan = 0;
        self.state = 0;
        self.frame_start_found = 0;
        self.picture_ts = (None, None);
    }

    fn drain(&mut self, out: &mut Vec<Frame>) {
        while let Some(end) = self.find_frame_end() {
            let frame = self.buf[..end].to_vec();
            let (pts, dts) = self.picture_ts;
            self.picture_ts = (None, None);
            self.state = u32::MAX;
            self.frame_start_found = 0;
            self.buf.drain(..end);
            self.scan = 0;
            for segment in &mut self.segments {
                segment.start = segment.start.saturating_sub(end);
                segment.end = segment.end.saturating_sub(end);
            }
            self.segments.retain(|segment| segment.end > 0);
            out.push((frame, pts, dts, None));
        }
    }

    /// Position of the next `00 00 01 XX`, returning the index of `XX`.
    fn next_code(&self, from: usize) -> Option<usize> {
        let mut at = from;
        while at + 3 < self.buf.len() {
            if self.buf[at] == 0 && self.buf[at + 1] == 0 && self.buf[at + 2] == 1 {
                return Some(at + 3);
            }
            at += 1;
        }
        None
    }

    fn set_picture_ts(&mut self, position: usize) {
        self.picture_ts = (None, None);
        // `ff_fetch_timestamp`: the newest PES timestamp that started at or before
        // this picture and was not consumed yet, even when its PES ended earlier
        // (a sequence header closing the PES with the picture start in the next).
        let found = self
            .segments
            .iter()
            .rposition(|s| !s.consumed && s.start <= position && s.dts.is_some());
        if let Some(index) = found {
            self.picture_ts = (self.segments[index].pts, self.segments[index].dts);
        }
        // Timestamps older than this picture can no longer belong to a later one.
        for segment in &mut self.segments {
            if segment.start <= position {
                segment.consumed = true;
            }
        }
    }

    /// `mpeg1_find_frame_end` from `mpegvideo_parser.c`, over the buffered bytes.
    fn find_frame_end(&mut self) -> Option<usize> {
        let n = self.buf.len();
        let mut i = self.scan;
        while i < n {
            if self.frame_start_found & 1 != 0 {
                let byte = self.buf[i];
                if self.state == 0x1b5 && (byte & 0xf0) != 0x80 {
                    self.frame_start_found -= 1;
                } else if self.state == 0x1b7 {
                    if byte & 3 == 3 {
                        self.frame_start_found = 0;
                    } else {
                        self.frame_start_found = (self.frame_start_found + 1) & 3;
                    }
                }
                self.state = self.state.wrapping_add(1);
                i += 1;
            } else {
                let Some(code) = self.next_code(i) else {
                    self.scan = n.saturating_sub(3);
                    return None;
                };
                self.state = 0x100 | u32::from(self.buf[code]);
                i = code;
                if self.frame_start_found == 0 && (0x101..=0x1af).contains(&self.state) {
                    i += 1;
                    self.frame_start_found = 4;
                }
                if self.state == 0x1b7 {
                    self.frame_start_found = 0;
                    self.state = u32::MAX;
                    self.scan = i + 1;
                    return Some(i + 1);
                }
                if self.frame_start_found == 2 && self.state == 0x1b3 {
                    self.frame_start_found = 0;
                }
                if self.frame_start_found < 4 && self.state == 0x1b5 {
                    self.frame_start_found += 1;
                }
                if self.frame_start_found == 4
                    && (self.state & 0xffff_ff00) == 0x100
                    && !(0x101..=0x1af).contains(&self.state)
                {
                    self.frame_start_found = 0;
                    self.state = u32::MAX;
                    self.scan = i;
                    return Some(i.saturating_sub(3));
                }
                if self.frame_start_found == 0 && self.state == 0x100 {
                    self.set_picture_ts(i.saturating_sub(3));
                }
                i += 1;
            }
        }
        self.scan = i;
        None
    }
}

impl Default for VideoSplitter {
    fn default() -> Self {
        Self::new()
    }
}

/// Audio codecs that FFmpeg splits at frame boundaries inside a PES packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ac3,
    Eac3,
    Adts,
    MpegAudio,
    Dts,
}

impl Kind {
    pub fn for_codec(codec: &rpv_core::Codec) -> Option<Self> {
        use rpv_core::Codec;
        match codec {
            Codec::Ac3 => Some(Self::Ac3),
            Codec::Eac3 => Some(Self::Eac3),
            Codec::Aac => Some(Self::Adts),
            Codec::Mp3 | Codec::Mp2 => Some(Self::MpegAudio),
            Codec::Dts => Some(Self::Dts),
            Codec::Other(name) if name == "mp1" || name == "mp2" => Some(Self::MpegAudio),
            _ => None,
        }
    }
}

fn header_len(kind: Kind) -> usize {
    match kind {
        Kind::Ac3 | Kind::Eac3 => 6,
        Kind::Adts => 7,
        Kind::MpegAudio => 4,
        Kind::Dts => 8,
    }
}

/// Splitter with the one-frame lookahead of FFmpeg's audio parsers.
pub struct AudioSplitter {
    kind: Kind,
    buf: Vec<u8>,
    ts: (Option<i64>, Option<i64>),
    incoming: Option<(usize, Option<i64>, Option<i64>)>,
    next_ts: Option<i64>,
}

impl AudioSplitter {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            buf: Vec::new(),
            ts: (None, None),
            incoming: None,
            next_ts: None,
        }
    }

    pub fn feed(&mut self, data: &[u8], pts: Option<i64>, dts: Option<i64>, out: &mut Vec<Frame>) {
        let at = self.buf.len();
        if at == 0 {
            self.ts = (pts, dts);
        } else {
            self.incoming = Some((at, pts, dts));
        }
        self.buf.extend_from_slice(data);
        self.drain(out);
    }

    pub fn finish(&mut self, out: &mut Vec<Frame>) {
        if !self.buf.is_empty() {
            let data = std::mem::take(&mut self.buf);
            let duration = frame_duration(self.kind, &data);
            let (pts, dts) = match self.ts.0 {
                Some(pts) => (Some(pts), Some(pts)),
                None => (self.next_ts, self.next_ts),
            };
            out.push((data, pts, dts, duration));
        }
        self.ts = (None, None);
        self.incoming = None;
        self.next_ts = None;
    }

    fn drain(&mut self, out: &mut Vec<Frame>) {
        loop {
            while self.buf.len() >= 4 && !sync(self.kind, &self.buf) {
                self.buf.remove(0);
                self.shift_incoming(1);
                self.ts = (None, None);
            }
            let hlen = header_len(self.kind);
            if self.buf.len() < hlen {
                return;
            }
            let Some(size) = frame_size(self.kind, &self.buf) else {
                self.buf.remove(0);
                self.shift_incoming(1);
                self.ts = (None, None);
                continue;
            };
            if size < hlen {
                self.buf.remove(0);
                self.shift_incoming(1);
                self.ts = (None, None);
                continue;
            }
            if needs_next_header(self.kind) {
                if self.buf.len() < size + hlen {
                    return;
                }
                if !sync(self.kind, &self.buf[size..]) {
                    self.buf.remove(0);
                    self.shift_incoming(1);
                    self.ts = (None, None);
                    continue;
                }
            } else if self.buf.len() < size {
                return;
            }
            let frame: Vec<u8> = self.buf.drain(..size).collect();
            let duration = frame_duration(self.kind, &frame);
            let (pts, dts) = match self.ts.0 {
                Some(pts) => (Some(pts), Some(pts)),
                None => (self.next_ts, self.next_ts),
            };
            if let (Some(pts), Some(duration)) = (pts, duration)
                && duration > 0
            {
                self.next_ts = Some(pts.saturating_add(duration));
            }
            out.push((frame, pts, dts, duration));
            self.shift_incoming(size);
            self.ts = match self.incoming {
                Some((0, pts, dts)) => {
                    self.incoming = None;
                    (pts, dts)
                }
                _ => (None, None),
            };
        }
    }

    fn shift_incoming(&mut self, n: usize) {
        // A PES that began inside the bytes just consumed holds the start of
        // the next frame, so its timestamp belongs to that frame.
        if let Some((at, pts, dts)) = self.incoming {
            self.incoming = Some((at.saturating_sub(n), pts, dts));
        }
    }
}

fn needs_next_header(kind: Kind) -> bool {
    matches!(kind, Kind::Ac3 | Kind::Eac3 | Kind::Dts)
}

fn sync(kind: Kind, b: &[u8]) -> bool {
    if b.len() < 4 {
        return false;
    }
    match kind {
        Kind::Ac3 | Kind::Eac3 => b[0] == 0x0b && b[1] == 0x77,
        Kind::Adts => b[0] == 0xff && (b[1] & 0xf6) == 0xf0,
        Kind::MpegAudio => b[0] == 0xff && (b[1] & 0xe0) == 0xe0,
        Kind::Dts => matches!(
            &b[..4],
            [0x7f, 0xfe, 0x80, 0x01]
                | [0xfe, 0x7f, 0x01, 0x80]
                | [0x1f, 0xff, 0xe8, 0x00]
                | [0xff, 0x1f, 0x00, 0xe8]
        ),
    }
}

fn frame_size(kind: Kind, b: &[u8]) -> Option<usize> {
    match kind {
        Kind::Ac3 => ac3_size(b),
        Kind::Eac3 => eac3_size(b),
        Kind::Adts => adts_size(b),
        Kind::MpegAudio => mpeg_audio_size(b),
        Kind::Dts => dca_size(b),
    }
}

const AC3_BITRATES: [u32; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];

fn eac3_size(b: &[u8]) -> Option<usize> {
    if b.len() < 6 || b[0] != 0x0b || b[1] != 0x77 {
        return None;
    }
    let size = ((((b[2] & 7) as usize) << 8) | b[3] as usize).checked_add(1)? * 2;
    (size >= 8).then_some(size)
}

fn ac3_size(b: &[u8]) -> Option<usize> {
    if b.len() < 6 || b[0] != 0x0b || b[1] != 0x77 {
        return None;
    }
    let fscod = (b[4] >> 6) & 3;
    if fscod == 3 {
        return None;
    }
    let code = (b[4] & 0x3f) as usize;
    if code > 37 {
        return None;
    }
    let bitrate = AC3_BITRATES[code >> 1] as u64;
    let sample_rate = [48_000u64, 44_100, 32_000][fscod as usize];
    let numerator = bitrate * 1000 * 1536;
    let denominator = sample_rate * 16;
    let mut words = numerator / denominator;
    if code & 1 == 1 && !numerator.is_multiple_of(denominator) {
        words += 1;
    }
    usize::try_from(words * 2).ok()
}

fn adts_size(b: &[u8]) -> Option<usize> {
    if b.len() < 7 || b[0] != 0xff || (b[1] & 0xf6) != 0xf0 {
        return None;
    }
    let size = (((b[3] & 3) as usize) << 11) | ((b[4] as usize) << 3) | ((b[5] >> 5) as usize);
    (size >= 7).then_some(size)
}

const MPA_BITRATES: [[u32; 15]; 5] = [
    [
        0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
    ],
    [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ],
    [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ],
    [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
    ],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];

fn mpeg_audio_size(b: &[u8]) -> Option<usize> {
    if b.len() < 4 || b[0] != 0xff || (b[1] & 0xe0) != 0xe0 {
        return None;
    }
    let version = (b[1] >> 3) & 3;
    let layer = (b[1] >> 1) & 3;
    let bitrate_index = (b[2] >> 4) as usize;
    let rate_index = ((b[2] >> 2) & 3) as usize;
    let padding = ((b[2] >> 1) & 1) as usize;
    if version == 1 || layer == 0 || bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    let table = match (version, layer) {
        (_, 3) if version == 3 => 0,
        (_, 2) if version == 3 => 1,
        (_, 1) if version == 3 => 2,
        (_, 3) => 3,
        _ => 4,
    };
    let bitrate = MPA_BITRATES[table][bitrate_index] as usize * 1000;
    let sample_rate = match version {
        3 => [44_100, 48_000, 32_000][rate_index],
        2 => [22_050, 24_000, 16_000][rate_index],
        _ => [11_025, 12_000, 8_000][rate_index],
    };
    let size = match layer {
        3 => (12 * bitrate / sample_rate + padding) * 4,
        1 if version != 3 => 72 * bitrate / sample_rate + padding,
        _ => 144 * bitrate / sample_rate + padding,
    };
    (size >= 4).then_some(size)
}

fn dca_size(b: &[u8]) -> Option<usize> {
    if b.len() < 8 || !sync(Kind::Dts, b) {
        return None;
    }
    if b[0] == 0x7f && b[1] == 0xfe && b[2] == 0x80 && b[3] == 0x01 {
        let size =
            (((b[5] & 0x03) as usize) << 12) | ((b[6] as usize) << 4) | ((b[7] as usize) >> 4);
        return Some(size + 1);
    }
    None
}

fn frame_duration(kind: Kind, b: &[u8]) -> Option<i64> {
    let (samples, rate) = match kind {
        Kind::Ac3 => {
            let fscod = (b.get(4)? >> 6) & 3;
            let rate = [48_000i64, 44_100, 32_000].get(fscod as usize).copied()?;
            (1536, rate)
        }
        Kind::Eac3 => {
            let fscod = (b.get(4)? >> 6) & 3;
            let rate = [48_000i64, 44_100, 32_000].get(fscod as usize).copied()?;
            let blocks = [1i64, 2, 3, 6][((b.get(4)? >> 4) & 3) as usize];
            (blocks * 256, rate)
        }
        Kind::Adts => {
            let index = ((b.get(2)? >> 2) & 0x0f) as usize;
            const RATES: [i64; 13] = [
                96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000,
                11_025, 8_000, 7_350,
            ];
            (1024, *RATES.get(index)?)
        }
        Kind::MpegAudio => {
            let version = (b.get(1)? >> 3) & 3;
            let layer = (b.get(1)? >> 1) & 3;
            let rate_index = ((b.get(2)? >> 2) & 3) as usize;
            let rate = match version {
                3 => [44_100i64, 48_000, 32_000][rate_index],
                2 => [22_050, 24_000, 16_000][rate_index],
                _ => [11_025, 12_000, 8_000][rate_index],
            };
            let samples = match layer {
                3 => 384,
                1 if version != 3 => 576,
                _ => 1152,
            };
            (samples, rate)
        }
        Kind::Dts => {
            let blocks = ((((b.get(4)? & 1) as i64) << 6) | ((b.get(5)? & 0xfc) as i64 >> 2)) + 1;
            let code = ((b.get(8)? >> 2) & 0x0f) as usize;
            const RATES: [i64; 16] = [
                0, 8_000, 16_000, 32_000, 0, 0, 11_025, 22_050, 44_100, 0, 0, 12_000, 24_000,
                48_000, 96_000, 192_000,
            ];
            let rate = *RATES.get(code)?;
            if rate == 0 {
                return None;
            }
            (blocks * 32, rate)
        }
    };
    Some(samples * 90_000 / rate)
}

/// Reassembles DVD subpictures from their SPU length prefix.
pub struct SubtitleSplitter {
    packet: Vec<u8>,
    need: usize,
    have: usize,
    pts: (Option<i64>, Option<i64>),
}

impl SubtitleSplitter {
    pub fn new() -> Self {
        Self {
            packet: Vec::new(),
            need: 0,
            have: 0,
            pts: (None, None),
        }
    }

    pub fn feed(&mut self, data: &[u8], pts: Option<i64>, dts: Option<i64>, out: &mut Vec<Frame>) {
        let mut at = 0;
        while at < data.len() {
            if self.need == 0 {
                let rest = &data[at..];
                if rest.len() < 2 || (rest.len() < 6 && u16::from_be_bytes([rest[0], rest[1]]) == 0)
                {
                    return;
                }
                let mut need = usize::from(u16::from_be_bytes([rest[0], rest[1]]));
                if need == 0 {
                    need = u32::from_be_bytes([rest[2], rest[3], rest[4], rest[5]]) as usize;
                }
                // A corrupt length must not allocate unbounded memory; FFmpeg
                // allocates the declared size, a player cannot risk it.
                if need == 0 || need > 8 << 20 {
                    return;
                }
                self.packet.clear();
                self.need = need;
                self.have = 0;
                self.pts = (pts, dts);
            }
            let take = (self.need - self.have).min(data.len() - at);
            self.packet.extend_from_slice(&data[at..at + take]);
            self.have += take;
            at += take;
            if self.have >= self.need {
                let packet = std::mem::take(&mut self.packet);
                out.push((packet, self.pts.0, self.pts.1, None));
                self.need = 0;
                self.have = 0;
                self.pts = (None, None);
            }
        }
    }

    pub fn finish(&mut self, _out: &mut Vec<Frame>) {
        // FFmpeg's dvdsub parser emits only complete SPUs; a partial one at EOF
        // is dropped.
        self.packet.clear();
        self.need = 0;
        self.have = 0;
        self.pts = (None, None);
    }
}

impl Default for SubtitleSplitter {
    fn default() -> Self {
        Self::new()
    }
}
