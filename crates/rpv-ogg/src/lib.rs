//! Native Ogg demuxer: pages with CRC and lacing, packets spanning pages, multiplexed and chained
//! bitstreams, granule timestamps for Vorbis, Opus, FLAC, Theora and VP8, and granule bisection.
//!
//! Damaged input degrades instead of failing: a page with a bad CRC is skipped, a cut-off page ends
//! the stream after the packets already complete, and an unknown codec's packets are ignored.
#![forbid(unsafe_code)]
use rpv_core::container::{Input, invalid};
use rpv_core::*;
use std::{collections::VecDeque, path::Path, time::Duration};
#[cfg(test)]
mod tests;
mod vorbis;

const MAX_PAGE: u64 = 65_307;
const FLAG_CONT: u8 = 1;
const FLAG_BOS: u8 = 2;
const FLAG_EOS: u8 = 4;
const NO_GRANULE: i64 = -1;
const NO_PTS: i64 = i64::MIN;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Vorbis,
    Opus,
    Flac,
    Theora,
    Vp8,
    Unknown,
}

/// One Ogg page, with the CRC already checked.
struct Page {
    start: u64,
    end: u64,
    flags: u8,
    granule: i64,
    serial: u32,
    segments: Vec<u8>,
    body: Vec<u8>,
}

/// Header accumulator for one link of one bitstream.
#[derive(Default)]
struct Headers {
    packets: Vec<Vec<u8>>,
    need_comments: bool,
    pictures: Vec<Picture>,
    theora: TheoraParams,
    /// Extradata of a chained link, waiting for the first data packet of that link.
    pending: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Default)]
struct TheoraParams {
    version: u32,
    shift: u32,
    mask: u64,
}

/// An attached picture decoded from a Vorbis comment, exposed as its own video stream.
struct Picture {
    codec: String,
    width: u32,
    height: u32,
    title: Option<String>,
    data: Vec<u8>,
}

/// A packet ready for the caller, with any extradata that arrived with it.
struct Queued {
    packet: Packet,
    extradata: Option<Vec<u8>>,
}

/// A complete packet of one page, with the page it started on.
struct Part {
    data: Vec<u8>,
    start: u64,
    end_page: bool,
}

struct Stream {
    index: u32,
    serial: u32,
    info: Option<StreamInfo>,
    kind: Kind,
    parser: Option<vorbis::Parser>,
    headers: Headers,
    header_pending: bool,
    /// Bytes of a packet continued from the previous page.
    partial: Vec<u8>,
    /// Page where the packet now being assembled started.
    packet_start: u64,
    lastpts: Option<i64>,
    lastdts: Option<i64>,
    granule: i64,
    eos: bool,
    start_time: Option<i64>,
    pre_skip: u32,
    cur_dts: i64,
    final_pts: i64,
    final_duration: i64,
    keyframe: bool,
    /// End of the last emitted packet, used to interpolate packets whose page gave no timestamp.
    next_dts: Option<i64>,
    /// Packets whose Ogg page gave no timestamp, held until the next timestamp anchors them.
    unknown: VecDeque<(Packet, i64)>,
}

pub struct OggDemuxer {
    input: Input,
    streams: Vec<Stream>,
    public: Vec<StreamInfo>,
    attached: Vec<(StreamInfo, Packet)>,
    attachments: Vec<Attachment>,
    position: u64,
    data_offset: u64,
    pending: VecDeque<Queued>,
    last_extradata: Option<Vec<u8>>,
    duration: Option<Duration>,
}

impl OggDemuxer {
    /// Allows a player to preserve the full catalog through its fallback demuxer.
    pub fn has_unsupported_streams(&self) -> bool {
        self.streams
            .iter()
            .any(|stream| stream.kind == Kind::Unknown)
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::parse(Input::open(path)?)
    }
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::parse(Input::memory(bytes))
    }
    /// Extradata of a chained link, valid for the packet returned by the last `read_packet` call.
    /// The first link's extradata lives in `StreamInfo`; FFmpeg hands later links as packet side data.
    pub fn packet_extradata(&self) -> Option<&[u8]> {
        self.last_extradata.as_deref()
    }
    fn parse(mut input: Input) -> Result<Self> {
        if input.len < 27 {
            return Err(invalid("too short for an Ogg page"));
        }
        let first = read_page(&mut input, 0)?.ok_or_else(|| invalid("missing Ogg page"))?;
        if first.start != 0 {
            return Err(invalid("not an Ogg stream"));
        }
        let mut this = Self {
            input,
            streams: vec![],
            public: vec![],
            attached: vec![],
            attachments: vec![],
            position: 0,
            data_offset: 0,
            pending: VecDeque::new(),
            last_extradata: None,
            duration: None,
        };
        this.scan_headers()?;
        if this.public.is_empty() {
            return Err(if this.has_unsupported_streams() {
                Error::Unsupported("Ogg stream codec".into())
            } else {
                invalid("no supported Ogg streams")
            });
        }
        this.duration = this.scan_duration();
        Ok(this)
    }
    /// Reads pages until a stream reaches its first data packet, then rewinds to that page.
    fn scan_headers(&mut self) -> Result<()> {
        let mut at = 0u64;
        let mut data_offset = 0u64;
        let mut found = false;
        while at < self.input.len && !found {
            let page = match read_page(&mut self.input, at) {
                Ok(Some(page)) => page,
                Ok(None) | Err(Error::Eof) => break,
                Err(e) => return Err(e),
            };
            at = page.end;
            self.attach_serial(&page);
            let parts = self.split_page(&page);
            for (i, part) in parts.iter().enumerate() {
                let Some(index) = self.streams.iter().position(|s| s.serial == page.serial) else {
                    continue;
                };
                if !self.streams[index].header_pending {
                    continue;
                }
                if self.streams[index].kind == Kind::Unknown {
                    self.detect(index, &part.data);
                }
                if !self.header_packet(index, &part.data, &page, i + 1 == parts.len())? {
                    data_offset = part.start;
                    self.streams[index].header_pending = false;
                    self.collect_pictures(index);
                    found = true;
                    break;
                }
                self.collect_pictures(index);
            }
        }
        for st in &mut self.streams {
            st.partial.clear();
            st.unknown.clear();
            st.lastpts = Some(0);
            st.lastdts = None;
            st.granule = NO_GRANULE;
            st.eos = false;
            st.packet_start = data_offset;
            st.next_dts = None;
            st.final_pts = NO_PTS;
            st.final_duration = 0;
            st.cur_dts = 0;
            st.keyframe = false;
        }
        self.data_offset = data_offset;
        self.position = data_offset;
        self.rebuild_public();
        Ok(())
    }
    fn rebuild_public(&mut self) {
        self.public = self
            .streams
            .iter()
            .filter_map(|s| s.info.clone())
            .chain(self.attached.iter().map(|(info, _)| info.clone()))
            .collect();
        self.public.sort_by_key(|info| info.index);
    }
    /// Moves pictures found in a comment header onto their own streams and queues their packets.
    fn collect_pictures(&mut self, index: usize) {
        let pictures = std::mem::take(&mut self.streams[index].headers.pictures);
        for picture in pictures {
            let index = (self.streams.len() + self.attached.len()) as u32;
            let mut info = new_info(index, Kind::Vp8);
            info.codec = Codec::Other(picture.codec);
            info.kind = StreamKind::Video;
            info.width = picture.width;
            info.height = picture.height;
            info.title = picture.title;
            info.time_base = Rational {
                num: 1,
                den: 90_000,
            };
            let packet = Packet {
                stream: index,
                pts: None,
                dts: None,
                duration: None,
                keyframe: true,
                data: picture.data,
            };
            self.attached.push((info, packet.clone()));
            self.pending.push_back(Queued {
                packet,
                extradata: None,
            });
        }
        self.rebuild_public();
    }
    /// Creates the internal stream for a new serial, or replaces the sole stream on a chained link.
    fn attach_serial(&mut self, page: &Page) {
        if let Some(index) = self.streams.iter().position(|s| s.serial == page.serial) {
            self.streams[index].granule = page.granule;
            self.streams[index].eos = page.flags & FLAG_EOS != 0;
            return;
        }
        let kind = kind_of(&page.body);
        if self.streams.len() == 1
            && !self.streams[0].header_pending
            && kind != Kind::Unknown
            && kind == self.streams[0].kind
        {
            let st = &mut self.streams[0];
            st.serial = page.serial;
            st.partial.clear();
            // Timestamps continue across links; only the codec headers start again.
            st.headers = Headers {
                need_comments: true,
                ..Headers::default()
            };
            st.parser = None;
            st.header_pending = true;
            st.granule = page.granule;
            st.eos = page.flags & FLAG_EOS != 0;
            st.packet_start = page.start;
            return;
        }
        let index = (self.streams.len() + self.attached.len()) as u32;
        let mut st = Stream {
            index,
            serial: page.serial,
            info: None,
            kind,
            parser: None,
            headers: Headers::default(),
            header_pending: true,
            partial: vec![],
            packet_start: page.start,
            lastpts: None,
            lastdts: None,
            granule: page.granule,
            eos: page.flags & FLAG_EOS != 0,
            start_time: None,
            pre_skip: 0,
            cur_dts: 0,
            final_pts: NO_PTS,
            final_duration: 0,
            keyframe: false,
            next_dts: None,
            unknown: VecDeque::new(),
        };
        if kind != Kind::Unknown {
            st.info = Some(new_info(index, kind));
        }
        self.streams.push(st);
        self.rebuild_public();
    }
    /// Identifies a stream whose first page started in the middle of a packet.
    fn detect(&mut self, index: usize, data: &[u8]) {
        let kind = kind_of(data);
        if kind == Kind::Unknown {
            return;
        }
        let st = &mut self.streams[index];
        st.kind = kind;
        st.info = Some(new_info(st.index, kind));
        if kind == Kind::Flac && data.len() > 8 {
            st.pre_skip = 0;
        }
        self.rebuild_public();
    }
    /// Splits one page into complete packets, keeping a trailing partial packet for the next page.
    fn split_page(&mut self, page: &Page) -> Vec<Part> {
        let Some(index) = self.streams.iter().position(|s| s.serial == page.serial) else {
            return vec![];
        };
        let st = &mut self.streams[index];
        if page.flags & FLAG_CONT == 0 {
            st.partial.clear();
            st.packet_start = page.start;
        }
        let mut out = Vec::new();
        let mut offset = 0usize;
        let mut discard = page.flags & FLAG_CONT != 0 && st.partial.is_empty();
        let mut current = std::mem::take(&mut st.partial);
        for &segment in &page.segments {
            let segment = segment as usize;
            let end = offset + segment;
            if discard {
                if segment < 255 {
                    discard = false;
                    st.packet_start = page.start;
                }
                offset = end;
                continue;
            }
            current.extend_from_slice(&page.body[offset..end]);
            offset = end;
            if segment < 255 {
                out.push(Part {
                    data: std::mem::take(&mut current),
                    start: st.packet_start,
                    end_page: false,
                });
                st.packet_start = page.start;
            }
        }
        if discard {
            st.partial.clear();
            st.packet_start = page.start;
        } else {
            st.partial = current;
        }
        if let Some(last) = out.last_mut() {
            last.end_page = true;
        }
        out
    }
    fn header_packet(
        &mut self,
        index: usize,
        data: &[u8],
        page: &Page,
        page_end: bool,
    ) -> Result<bool> {
        let st = &mut self.streams[index];
        match st.kind {
            Kind::Vorbis => vorbis_header(st, data),
            Kind::Opus => opus_header(st, data, page.flags & FLAG_BOS != 0),
            Kind::Flac => flac_header(st, data),
            Kind::Theora => theora_header(st, data),
            Kind::Vp8 => vp8_header(st, data),
            Kind::Unknown => {
                let _ = (page_end, page);
                Ok(true)
            }
        }
    }
    /// Handles one complete packet in the data section.
    fn data_packet(
        &mut self,
        index: usize,
        data: &[u8],
        remaining: &[Part],
        page: &Page,
        page_end: bool,
    ) -> Result<()> {
        let st = &mut self.streams[index];
        if st.header_pending {
            let still_header = match st.kind {
                Kind::Vorbis => vorbis_header(st, data)?,
                Kind::Opus => opus_header(st, data, page.flags & FLAG_BOS != 0)?,
                Kind::Flac => flac_header(st, data)?,
                Kind::Theora => theora_header(st, data)?,
                Kind::Vp8 => vp8_header(st, data)?,
                Kind::Unknown => true,
            };
            if still_header {
                self.collect_pictures(index);
                return Ok(());
            }
            st.header_pending = false;
        }
        let ctx = Ctx {
            granule: page.granule,
            eos: page.flags & FLAG_EOS != 0,
            page_end,
            remaining,
        };
        let (skip, duration, stream_index, keyframe, extradata, pts, dts) = {
            let st = &mut self.streams[index];
            let (skip, duration) = match st.kind {
                Kind::Vorbis => vorbis_packet(st, data, &ctx)?,
                Kind::Opus => opus_packet(st, data, &ctx)?,
                Kind::Flac => flac_packet(st, data),
                Kind::Theora => theora_packet(st, data, &ctx),
                Kind::Vp8 => vp8_packet(st, data, &ctx),
                Kind::Unknown => return Ok(()),
            };
            if skip {
                (true, 0, st.index, false, None, None, None)
            } else {
                let (mut pts, mut dts) = calc_pts(st, page_end);
                if pts.is_none() {
                    pts = dts;
                }
                if pts.is_some() && dts.is_none() {
                    dts = pts;
                }
                let keyframe = st.keyframe || !matches!(st.kind, Kind::Theora | Kind::Vp8);
                (
                    false,
                    duration,
                    st.index,
                    keyframe,
                    st.headers.pending.take(),
                    pts,
                    dts,
                )
            }
        };
        self.collect_pictures(index);
        if skip {
            return Ok(());
        }
        self.queue_packet(
            index,
            Packet {
                stream: stream_index,
                pts,
                dts,
                duration: (duration > 0).then_some(duration),
                keyframe,
                data: data.to_vec(),
            },
            duration,
            extradata,
        );
        Ok(())
    }
    fn queue_packet(
        &mut self,
        index: usize,
        packet: Packet,
        duration: i64,
        extradata: Option<Vec<u8>>,
    ) {
        let mut held = Vec::new();
        let mut packet = packet;
        if packet.pts.is_none()
            && let Some(next) = self.streams[index].next_dts
        {
            packet.pts = Some(next);
            if packet.dts.is_none() {
                packet.dts = packet.pts;
            }
        }
        if let Some(pts) = packet.pts {
            let st = &mut self.streams[index];
            let fallback = if duration > 0 { duration } else { 1 };
            let total: i64 = st
                .unknown
                .iter()
                .map(|(_, d)| if *d > 0 { *d } else { fallback })
                .sum();
            let mut at = pts.saturating_sub(total);
            for (mut old, d) in st.unknown.drain(..) {
                old.pts = Some(at);
                old.dts = Some(at);
                at = at.saturating_add(if d > 0 { d } else { fallback });
                held.push(Queued {
                    packet: old,
                    extradata: None,
                });
            }
            st.next_dts = Some(pts.saturating_add(duration.max(0)));
            self.pending.extend(held);
            self.pending.push_back(Queued { packet, extradata });
        } else if duration > 0 {
            self.streams[index].unknown.push_back((packet, duration));
        } else {
            self.pending.push_back(Queued { packet, extradata });
        }
    }
    fn flush_unknown(&mut self) {
        for st in &mut self.streams {
            let mut at = 0i64;
            for (mut packet, d) in st.unknown.drain(..) {
                packet.pts = Some(at);
                packet.dts = Some(at);
                at = at.saturating_add(d.max(1));
                self.pending.push_back(Queued {
                    packet,
                    extradata: None,
                });
            }
        }
    }
    fn read_page_packets(&mut self, page: Page) -> Result<()> {
        self.attach_serial(&page);
        let parts = self.split_page(&page);
        for (i, part) in parts.iter().enumerate() {
            let Some(index) = self.streams.iter().position(|s| s.serial == page.serial) else {
                continue;
            };
            if self.streams[index].kind == Kind::Unknown {
                self.detect(index, &part.data);
            }
            self.data_packet(index, &part.data, &parts[i + 1..], &page, part.end_page)?;
        }
        Ok(())
    }
    fn scan_duration(&mut self) -> Option<Duration> {
        let len = self.input.len;
        let start = len.saturating_sub(MAX_PAGE);
        let mut at = start;
        let mut last = vec![None; self.streams.len()];
        while at < len {
            let Ok(Some(page)) = read_page(&mut self.input, at) else {
                break;
            };
            at = page.end;
            if let Some(index) = self.streams.iter().position(|s| s.serial == page.serial)
                && page.granule != NO_GRANULE
            {
                last[index] = Some(page.granule);
            }
        }
        let mut best: Option<Duration> = None;
        for (index, granule) in last.into_iter().enumerate() {
            let Some(granule) = granule else { continue };
            let st = &mut self.streams[index];
            let pts = gptopts(st, granule as u64);
            let tb = st
                .info
                .as_ref()
                .map(|i| i.time_base)
                .unwrap_or(Rational { num: 1, den: 1 });
            if tb.num <= 0 || tb.den <= 0 || pts < 0 {
                continue;
            }
            let seconds = pts as f64 * tb.num as f64 / tb.den as f64;
            if seconds.is_finite() && (0.0..1e12).contains(&seconds) {
                let d = Duration::from_secs_f64(seconds);
                best = Some(best.map_or(d, |b| b.max(d)));
            }
        }
        best
    }
    /// Bisects page positions by granule and positions the reader before the target.
    fn bisect(&mut self, target: i64, stream: usize) -> u64 {
        let mut lo = self.data_offset;
        let mut hi = self.input.len;
        let mut best = self.data_offset;
        while hi.saturating_sub(lo) > 4096 {
            let mid = lo + (hi - lo) / 2;
            let mut page = match read_page(&mut self.input, mid) {
                Ok(Some(page)) => page,
                _ => {
                    hi = mid;
                    continue;
                }
            };
            let mut at = page.end;
            while page.serial != self.streams[stream].serial && at < hi {
                match read_page(&mut self.input, at) {
                    Ok(Some(next)) => {
                        at = next.end;
                        page = next;
                    }
                    _ => break,
                }
            }
            if page.serial != self.streams[stream].serial || page.granule < 0 {
                hi = mid;
                continue;
            }
            let pts = gptopts(&mut self.streams[stream], page.granule as u64);
            if pts <= target {
                best = page.start;
                lo = page.end;
            } else {
                hi = mid;
            }
        }
        best
    }
    fn reset_at(&mut self, position: u64) {
        for st in &mut self.streams {
            st.partial.clear();
            st.unknown.clear();
            st.lastpts = (position <= self.data_offset).then_some(0);
            st.lastdts = None;
            st.granule = NO_GRANULE;
            st.eos = false;
            st.packet_start = position;
            st.final_pts = NO_PTS;
            st.final_duration = 0;
            st.cur_dts = 0;
            st.keyframe = false;
            st.next_dts = None;
            st.headers.pending = None;
            if let Some(parser) = &mut st.parser {
                parser.reset();
            }
        }
        self.position = position;
        self.pending.clear();
        self.last_extradata = None;
    }
}

impl Demuxer for OggDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.public
    }
    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
    fn duration(&self) -> Option<Duration> {
        self.duration
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(queued) = self.pending.pop_front() {
                self.last_extradata = queued.extradata;
                return Ok(Some(queued.packet));
            }
            if self.position >= self.input.len {
                self.flush_unknown();
                if let Some(queued) = self.pending.pop_front() {
                    self.last_extradata = queued.extradata;
                    return Ok(Some(queued.packet));
                }
                return Ok(None);
            }
            match read_page(&mut self.input, self.position) {
                Ok(Some(page)) => {
                    self.position = page.end;
                    self.read_page_packets(page)?;
                }
                Ok(None) | Err(Error::Eof) => {
                    self.position = self.input.len;
                }
                Err(e) => return Err(e),
            }
        }
    }
    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        let Some((index, tb)) = self
            .streams
            .iter()
            .position(|s| s.info.as_ref().is_some_and(|i| i.kind == StreamKind::Video))
            .or_else(|| {
                self.streams
                    .iter()
                    .position(|s| s.info.as_ref().is_some_and(|i| i.kind == StreamKind::Audio))
            })
            .map(|i| {
                (
                    i,
                    self.streams[i]
                        .info
                        .as_ref()
                        .map(|info| info.time_base)
                        .unwrap_or(Rational { num: 1, den: 1 }),
                )
            })
        else {
            return Err(Error::Unsupported("seek without a media stream".into()));
        };
        if tb.num <= 0 || tb.den <= 0 {
            return Err(Error::Invalid("invalid time base".into()));
        }
        let target =
            (to.as_nanos() as i128 * tb.den as i128 / tb.num as i128 / 1_000_000_000) as i64;
        let position = self.bisect(target, index);
        self.reset_at(position);
        let keyframe_only = matches!(mode, SeekMode::Keyframe)
            && self.public.iter().any(|i| i.kind == StreamKind::Video);
        while let Some(packet) = self.read_packet()? {
            let at_target = packet.stream == self.streams[index].index
                && packet.pts.is_some_and(|pts| pts >= target)
                && (!keyframe_only || packet.keyframe);
            if at_target {
                self.pending.push_front(Queued {
                    packet,
                    extradata: None,
                });
                break;
            }
        }
        Ok(())
    }
}

struct Ctx<'a> {
    granule: i64,
    eos: bool,
    page_end: bool,
    remaining: &'a [Part],
}

fn new_info(index: u32, kind: Kind) -> StreamInfo {
    let codec = match kind {
        Kind::Vorbis => Codec::Vorbis,
        Kind::Opus => Codec::Opus,
        Kind::Flac => Codec::Flac,
        Kind::Theora => Codec::Theora,
        Kind::Vp8 => Codec::Vp8,
        Kind::Unknown => Codec::Other("unknown".into()),
    };
    let stream_kind = match kind {
        Kind::Theora | Kind::Vp8 => StreamKind::Video,
        Kind::Unknown => StreamKind::Audio,
        _ => StreamKind::Audio,
    };
    StreamInfo {
        index,
        kind: stream_kind,
        codec,
        time_base: Rational { num: 1, den: 1000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: vec![],
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    }
}

fn kind_of(data: &[u8]) -> Kind {
    if data.starts_with(b"OpusHead") {
        Kind::Opus
    } else if data.starts_with(b"\x01vorbis") {
        Kind::Vorbis
    } else if data.starts_with(b"\x7fFLAC") {
        Kind::Flac
    } else if data.starts_with(b"\x80theora") {
        Kind::Theora
    } else if data.starts_with(b"OVP80") {
        Kind::Vp8
    } else {
        Kind::Unknown
    }
}

fn read_page(input: &mut Input, at: u64) -> Result<Option<Page>> {
    let mut search = at;
    while search < input.len {
        let take = (input.len - search).min(MAX_PAGE);
        let chunk = input.read(search, take)?;
        let Some(found) = chunk.windows(4).position(|window| window == b"OggS") else {
            return Ok(None);
        };
        let start = search + found as u64;
        if start + 27 > input.len {
            return Err(Error::Eof);
        }
        let header = input.read(start, 27)?;
        let version = header[4];
        let count = header[26] as usize;
        let tail_len = 27usize + count;
        if start + tail_len as u64 > input.len {
            return Err(Error::Eof);
        }
        let tail = input.read(start + 27, count as u64)?;
        let body_len: usize = tail.iter().map(|&v| v as usize).sum();
        if start + tail_len as u64 + body_len as u64 > input.len {
            return Err(Error::Eof);
        }
        let body = input.read(start + tail_len as u64, body_len as u64)?;
        let mut crc_bytes = Vec::with_capacity(tail_len + body_len);
        crc_bytes.extend_from_slice(&header);
        crc_bytes[22..26].fill(0);
        crc_bytes.extend_from_slice(&tail);
        crc_bytes.extend_from_slice(&body);
        let stored = u32::from_le_bytes(header[22..26].try_into().unwrap());
        if crc32(&crc_bytes) != stored {
            search = start + 4;
            continue;
        }
        if version != 0 {
            search = start + 4;
            continue;
        }
        let granule = i64::from_le_bytes(header[6..14].try_into().unwrap());
        let serial = u32::from_le_bytes(header[14..18].try_into().unwrap());
        return Ok(Some(Page {
            start,
            end: start + tail_len as u64 + body_len as u64,
            flags: header[5],
            granule,
            serial,
            segments: tail,
            body,
        }));
    }
    Ok(None)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in data {
        crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn set_audio(info: &mut StreamInfo, rate: u32, channels: u16) {
    if rate == 0 {
        return;
    }
    info.sample_rate = rate;
    info.channels = channels;
    info.time_base = Rational {
        num: 1,
        den: rate as i64,
    };
}

fn metadata(st: &mut Stream, data: &[u8]) {
    if data.len() < 8 {
        return;
    }
    let vendor = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let mut at = 4usize.saturating_add(vendor);
    if at + 4 > data.len() {
        return;
    }
    let count = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    at += 4;
    for _ in 0..count.min(100_000) {
        if at + 4 > data.len() {
            break;
        }
        let len = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        at += 4;
        let Some(item) = data.get(at..at.saturating_add(len)) else {
            break;
        };
        at += len;
        let Some(equal) = item.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = String::from_utf8_lossy(&item[..equal]).to_ascii_uppercase();
        let value = String::from_utf8_lossy(&item[equal + 1..]).into_owned();
        if key == "METADATA_BLOCK_PICTURE" {
            if let Some(picture) = decode_picture(&value) {
                st.headers.pictures.push(picture);
            }
            continue;
        }
        let Some(info) = st.info.as_mut() else {
            continue;
        };
        match key.as_str() {
            "TITLE" => info.title = Some(value),
            "LANGUAGE" => info.language = Some(value),
            _ => (),
        }
    }
}

fn decode_picture(value: &str) -> Option<Picture> {
    let data = base64(value)?;
    if data.len() < 34 {
        return None;
    }
    let be = |at: usize| -> Option<u32> {
        Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
    };
    let mut at = 0usize;
    let _kind = be(at)?;
    at += 4;
    let mime_len = be(at)? as usize;
    at += 4;
    let mime = data.get(at..at.checked_add(mime_len)?)?;
    at += mime_len;
    let desc_len = be(at)? as usize;
    at += 4;
    let desc = data.get(at..at.checked_add(desc_len)?)?;
    at += desc_len;
    let width = be(at)?;
    let height = be(at + 4)?;
    at += 16;
    let data_len = be(at)? as usize;
    at += 4;
    let pixels = data.get(at..at.checked_add(data_len)?)?;
    let codec = match mime {
        b"image/jpeg" | b"image/jpg" => "mjpeg",
        b"image/png" => "png",
        b"image/gif" => "gif",
        b"image/bmp" => "bmp",
        b"image/webp" => "webp",
        b"image/tiff" => "tiff",
        _ => return None,
    };
    let title = (!desc.is_empty()).then(|| String::from_utf8_lossy(desc).into_owned());
    Some(Picture {
        codec: codec.into(),
        width,
        height,
        title,
        data: pixels.to_vec(),
    })
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        } as u32;
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn lace(out: &mut Vec<u8>, mut len: usize) {
    while len >= 255 {
        out.push(255);
        len -= 255;
    }
    out.push(len as u8);
}

fn xiph_extradata(headers: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![2];
    lace(&mut out, headers[0].len());
    lace(&mut out, headers[1].len());
    for packet in headers {
        out.extend_from_slice(packet);
    }
    out
}

fn chained_extradata(headers: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for packet in headers {
        out.extend_from_slice(&(packet.len() as u16).to_be_bytes());
        out.extend_from_slice(packet);
    }
    out
}

fn trim_comment(packet: &mut Vec<u8>) {
    if packet.len() < 11 {
        return;
    }
    let vendor = u32::from_le_bytes(packet[7..11].try_into().unwrap()) as usize;
    let new_len = 7 + 4 + vendor + 4 + 1;
    if new_len >= 16 && new_len < packet.len() {
        packet[new_len - 5..new_len - 1].fill(0);
        packet[new_len - 1] = 1;
        packet.truncate(new_len);
    }
}

fn vorbis_header(st: &mut Stream, data: &[u8]) -> Result<bool> {
    if data.is_empty() {
        return Ok(false);
    }
    let packet_type = data[0];
    if packet_type & 1 == 0 {
        return Ok(false);
    }
    if packet_type > 5 {
        return Ok(true);
    }
    match packet_type {
        1 => {
            if data.len() != 30 || &data[1..7] != b"vorbis" {
                return Err(invalid("invalid Vorbis identification header"));
            }
            let channels = data[11] as u16;
            let rate = u32::from_le_bytes(data[12..16].try_into().unwrap());
            if let Some(info) = st.info.as_mut() {
                set_audio(info, rate, channels);
            }
            st.headers.packets = vec![data.to_vec()];
        }
        3 => {
            if st.headers.packets.is_empty() {
                return Err(invalid("Vorbis comment before identification"));
            }
            metadata(st, &data[7..]);
            let mut packet = data.to_vec();
            trim_comment(&mut packet);
            if st.headers.packets.len() >= 2 {
                st.headers.packets[1] = packet;
            } else {
                st.headers.packets.push(packet);
            }
        }
        5 => {
            if st.headers.packets.len() < 2 {
                return Err(invalid("Vorbis setup before comment"));
            }
            if st.headers.packets.len() >= 3 {
                st.headers.packets[2] = data.to_vec();
            } else {
                st.headers.packets.push(data.to_vec());
            }
            let extradata = xiph_extradata(&st.headers.packets);
            if let Some(info) = st.info.as_mut() {
                info.extradata = extradata.clone();
            }
            st.parser = Some(vorbis::Parser::new(&extradata)?);
            st.headers.packets.clear();
        }
        _ => (),
    }
    Ok(true)
}

fn parse_opus(st: &mut Stream, data: &[u8]) -> Result<()> {
    if data.len() < 19 || data[8] & 0xf0 != 0 {
        return Err(invalid("invalid OpusHead"));
    }
    let channels = data[9] as u16;
    let pre_skip = u16::from_le_bytes([data[10], data[11]]) as u32;
    let Some(info) = st.info.as_mut() else {
        return Ok(());
    };
    info.codec = Codec::Opus;
    info.kind = StreamKind::Audio;
    set_audio(info, 48_000, channels);
    info.extradata = data.to_vec();
    st.pre_skip = pre_skip;
    st.headers.need_comments = true;
    Ok(())
}

fn opus_header(st: &mut Stream, data: &[u8], bos: bool) -> Result<bool> {
    if bos && data.starts_with(b"OpusHead") {
        parse_opus(st, data)?;
        return Ok(true);
    }
    if st.headers.need_comments {
        if data.len() < 8 || !data.starts_with(b"OpusTags") {
            return Err(invalid("missing OpusTags"));
        }
        metadata(st, &data[8..]);
        st.headers.need_comments = false;
        return Ok(true);
    }
    Ok(false)
}

fn flac_header(st: &mut Stream, data: &[u8]) -> Result<bool> {
    if data.first() == Some(&0xff) {
        return Ok(false);
    }
    if data.is_empty() {
        return Ok(false);
    }
    let kind = data[0] & 0x7f;
    if st.info.is_none() {
        return Ok(true);
    }
    if kind == 0x7f {
        if data.len() < 17 + 34 {
            return Err(invalid("truncated FLAC stream info"));
        }
        let stream = &data[17..51];
        let rate =
            ((stream[10] as u32) << 12) | ((stream[11] as u32) << 4) | (stream[12] as u32 >> 4);
        let channels = ((stream[12] >> 1) & 7) as u16 + 1;
        if rate == 0 {
            return Err(invalid("invalid FLAC sample rate"));
        }
        let info = st.info.as_mut().unwrap();
        info.codec = Codec::Flac;
        info.kind = StreamKind::Audio;
        info.extradata = stream.to_vec();
        set_audio(info, rate, channels);
    } else if kind == 4 {
        metadata(st, &data[4..]);
    }
    Ok(true)
}

struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl Bits<'_> {
    fn read(&mut self, count: usize) -> Option<u32> {
        if count > 32 || self.bit + count > self.data.len() * 8 {
            return None;
        }
        let mut value = 0u32;
        for _ in 0..count {
            let byte = self.data[self.bit >> 3];
            value = (value << 1) | ((byte >> (7 - (self.bit & 7))) & 1) as u32;
            self.bit += 1;
        }
        Some(value)
    }
    fn skip(&mut self, count: usize) {
        self.bit = (self.bit + count).min(self.data.len() * 8);
    }
}

fn theora_header(st: &mut Stream, data: &[u8]) -> Result<bool> {
    if data.is_empty() || data[0] & 0x80 == 0 {
        return Ok(false);
    }
    let Some(info) = st.info.as_mut() else {
        return Ok(true);
    };
    if data[0] == 0x80 {
        let mut bits = Bits { data, bit: 0 };
        bits.skip(7 * 8);
        let version = bits
            .read(24)
            .ok_or_else(|| invalid("truncated Theora header"))?;
        if version < 0x030100 {
            return Err(Error::Unsupported("old Theora bitstream".into()));
        }
        let mut width = bits
            .read(16)
            .ok_or_else(|| invalid("truncated Theora header"))?
            << 4;
        let mut height = bits
            .read(16)
            .ok_or_else(|| invalid("truncated Theora header"))?
            << 4;
        if version >= 0x030400 {
            bits.skip(100);
        }
        if version >= 0x030200 {
            let w = bits
                .read(24)
                .ok_or_else(|| invalid("truncated Theora header"))?;
            let h = bits
                .read(24)
                .ok_or_else(|| invalid("truncated Theora header"))?;
            if w <= width
                && w > width.saturating_sub(16)
                && h <= height
                && h > height.saturating_sub(16)
            {
                width = w;
                height = h;
            }
            bits.skip(16);
        }
        let den = bits.read(32).unwrap_or(0);
        let num = bits.read(32).unwrap_or(0);
        let (num, den) = if num > 0 && den > 0 {
            (num, den)
        } else {
            (1, 25)
        };
        bits.skip(24 + 24);
        if version >= 0x030200 {
            bits.skip(38);
        }
        if version >= 0x0304000 {
            bits.skip(2);
        }
        let shift = bits.read(5).unwrap_or(0).min(31);
        st.headers.theora = TheoraParams {
            version,
            shift,
            mask: (1u64 << shift) - 1,
        };
        info.codec = Codec::Theora;
        info.kind = StreamKind::Video;
        info.width = width;
        info.height = height;
        info.time_base = Rational {
            num: num as i64,
            den: den as i64,
        };
    }
    info.extradata
        .extend_from_slice(&(data.len() as u16).to_be_bytes());
    info.extradata.extend_from_slice(data);
    Ok(true)
}

fn vp8_header(st: &mut Stream, data: &[u8]) -> Result<bool> {
    if data.len() < 7 || data[0] != 0x4f {
        return Ok(false);
    }
    if st.info.is_none() {
        return Ok(true);
    }
    match data[5] {
        1 => {
            if data.len() < 26 {
                return Err(invalid("truncated VP8 header"));
            }
            let info = st.info.as_mut().unwrap();
            info.codec = Codec::Vp8;
            info.kind = StreamKind::Video;
            info.width = u16::from_be_bytes([data[8], data[9]]) as u32;
            info.height = u16::from_be_bytes([data[10], data[11]]) as u32;
            let num = u32::from_be_bytes(data[18..22].try_into().unwrap());
            let den = u32::from_be_bytes(data[22..26].try_into().unwrap());
            if num > 0 && den > 0 {
                info.time_base = Rational {
                    num: den as i64,
                    den: num as i64,
                };
            }
        }
        2 => metadata(st, &data[7..]),
        _ => return Ok(true),
    }
    Ok(true)
}

fn opus_duration(data: &[u8]) -> Result<i64> {
    let Some(&toc) = data.first() else {
        return Err(invalid("empty Opus packet"));
    };
    let config = toc >> 3;
    let count = toc & 3;
    let frame = if config < 12 {
        (960 * (config as i64 & 3)).max(480)
    } else if config < 16 {
        480 << (config & 1)
    } else {
        120 << (config & 3)
    };
    let frames = if count == 3 {
        let Some(&second) = data.get(1) else {
            return Err(invalid("truncated Opus frame count"));
        };
        (second & 0x3f) as i64
    } else if count != 0 {
        2
    } else {
        1
    };
    Ok(frame * frames)
}

fn vorbis_packet(st: &mut Stream, data: &[u8], ctx: &Ctx<'_>) -> Result<(bool, i64)> {
    let Some(parser) = st.parser.as_mut() else {
        return Ok((true, 0));
    };
    if st.lastpts.is_none_or(|pts| pts == 0) && !ctx.eos && ctx.granule >= 0 {
        parser.reset();
        let mut duration = 0i64;
        for packet in
            std::iter::once(data).chain(ctx.remaining.iter().map(|part| part.data.as_slice()))
        {
            let mut flags = 0;
            match parser.frame(packet, &mut flags) {
                Ok(value) => duration += value as i64,
                Err(_) => {
                    duration = ctx.granule;
                    break;
                }
            }
        }
        st.lastpts = Some(ctx.granule.saturating_sub(duration));
        st.lastdts = st.lastpts;
        if ctx.granule == 0 && duration != 0 {
            st.lastpts = None;
            st.lastdts = None;
        }
        if st.start_time.is_none() {
            st.start_time = Some(st.lastpts.unwrap_or(0).max(0));
        }
        st.final_pts = NO_PTS;
        st.final_duration = 0;
        parser.reset();
    }
    let mut duration = 0i64;
    let mut skip = false;
    if !data.is_empty() {
        let mut flags = 0;
        duration = parser.frame(data, &mut flags).unwrap_or(0) as i64;
        if flags & vorbis::HEADER != 0 {
            if let Some(info) = st.info.as_mut()
                && data.len() == 30
            {
                let rate = u32::from_le_bytes(data[12..16].try_into().unwrap());
                set_audio(info, rate, data[11] as u16);
            }
            if st.headers.packets.is_empty() {
                st.headers.packets.push(data.to_vec());
            } else {
                st.headers.packets[0] = data.to_vec();
            }
            skip = true;
        }
        if flags & vorbis::COMMENT != 0 {
            metadata(st, data.get(7..).unwrap_or_default());
            if st.headers.packets.len() >= 2 {
                st.headers.packets[1] = data.to_vec();
            } else {
                st.headers.packets.push(data.to_vec());
            }
            skip = true;
        }
        if flags & vorbis::SETUP != 0 {
            if st.headers.packets.len() >= 3 {
                st.headers.packets[2] = data.to_vec();
            } else {
                st.headers.packets.push(data.to_vec());
            }
            skip = true;
        }
        if flags != 0 && st.headers.packets.len() >= 3 {
            let extradata = chained_extradata(&st.headers.packets);
            st.headers.pending = Some(extradata.clone());
            st.parser = Some(vorbis::Parser::new(&extradata)?);
            st.headers.packets.clear();
        }
    }
    if ctx.eos {
        if st.lastpts.is_some() {
            st.final_pts = st.lastpts.unwrap_or(0);
            st.final_duration = 0;
        }
        if ctx.page_end
            && st.final_pts != NO_PTS
            && ctx.granule >= st.final_pts.saturating_add(st.final_duration)
        {
            duration = ctx
                .granule
                .saturating_sub(st.final_pts)
                .saturating_sub(st.final_duration);
        }
        st.final_duration = st.final_duration.saturating_add(duration);
    }
    Ok((skip, duration))
}

fn opus_packet(st: &mut Stream, data: &[u8], ctx: &Ctx<'_>) -> Result<(bool, i64)> {
    if data.is_empty() {
        return Ok((true, 0));
    }
    if data.starts_with(b"OpusHead") {
        parse_opus(st, data)?;
        return Ok((true, 0));
    }
    if data.starts_with(b"OpusTags") {
        metadata(st, &data[8..]);
        st.headers.need_comments = false;
        return Ok((true, 0));
    }
    if st.lastpts.is_none_or(|pts| pts == 0) && !ctx.eos {
        let mut duration = opus_duration(data)?;
        for part in ctx.remaining {
            duration += opus_duration(&part.data)?;
        }
        st.lastpts = Some(ctx.granule.saturating_sub(duration));
        st.lastdts = st.lastpts;
    }
    let mut duration = opus_duration(data)?;
    if let Some(pts) = st.lastpts {
        st.cur_dts = pts - st.pre_skip as i64;
        st.lastdts = Some(st.cur_dts);
        st.lastpts = Some(st.cur_dts);
    }
    st.cur_dts += duration;
    if ctx.eos && ctx.page_end {
        let skip = st
            .cur_dts
            .saturating_sub(ctx.granule)
            .saturating_add(st.pre_skip as i64)
            .min(duration);
        if skip > 0 {
            duration = (duration - skip).max(1);
        }
    }
    Ok((false, duration))
}

fn flac_packet(st: &mut Stream, data: &[u8]) -> (bool, i64) {
    if data.starts_with(b"\x7fFLAC") {
        if data.len() >= 17 + 34 {
            st.headers.pending = Some(data[17..51].to_vec());
        }
        return (true, 0);
    }
    if data.first().is_some_and(|byte| byte & 0x7f == 4) {
        if data.len() >= 4 {
            metadata(st, &data[4..]);
        }
        return (true, 0);
    }
    (false, flac_duration(data))
}

fn flac_duration(data: &[u8]) -> i64 {
    if data.len() < 6 || data[0] != 0xff || data[1] & 0xfe != 0xf8 {
        return 0;
    }
    let code = (data[2] >> 4) & 0x0f;
    let base = match code {
        1 => 192,
        2..=5 => 576 << (code - 2),
        8..=15 => 256 << (code - 8),
        _ => 0,
    };
    if base != 0 {
        return base;
    }
    let first = data[4];
    let extra = if first & 0x80 == 0 {
        0
    } else {
        (first.leading_ones() as usize).saturating_sub(1)
    };
    let at = 4 + extra + 1;
    match code {
        6 => data.get(at).map_or(0, |v| *v as i64 + 1),
        7 => data
            .get(at..at + 2)
            .map_or(0, |v| u16::from_be_bytes([v[0], v[1]]) as i64 + 1),
        _ => 0,
    }
}

fn theora_packet(st: &mut Stream, data: &[u8], ctx: &Ctx<'_>) -> (bool, i64) {
    if st.lastpts.is_none_or(|pts| pts == 0) && !ctx.eos {
        let duration = 1i64.saturating_add(ctx.remaining.len() as i64);
        let pts = gptopts(st, ctx.granule as u64).saturating_sub(duration);
        st.lastpts = Some(pts);
        st.lastdts = Some(pts);
        if st.start_time.is_none() {
            st.start_time = Some(pts);
        }
    }
    if let Some(&first) = data.first() {
        st.keyframe = first & 0x40 != 0;
    }
    (false, 1)
}

fn vp8_packet(st: &mut Stream, data: &[u8], ctx: &Ctx<'_>) -> (bool, i64) {
    let duration = |packet: &[u8]| {
        packet
            .first()
            .map_or(0, |first| i64::from((first >> 4) & 1))
    };
    if st.lastpts.is_none_or(|pts| pts == 0) && !ctx.eos {
        let total = duration(data).saturating_add(
            ctx.remaining
                .iter()
                .map(|part| duration(&part.data))
                .sum::<i64>(),
        );
        let pts = gptopts(st, ctx.granule as u64).saturating_sub(total);
        st.lastpts = Some(pts);
        st.lastdts = Some(pts);
        if st.start_time.is_none() {
            st.start_time = Some(pts);
        }
    }
    let current = duration(data);
    if let Some(&first) = data.first() {
        st.keyframe = first & 1 != 0;
    }
    (false, current)
}

fn gptopts(st: &mut Stream, granule: u64) -> i64 {
    match st.kind {
        Kind::Theora => {
            let params = st.headers.theora;
            let mut iframe = granule >> params.shift;
            let pframe = granule & params.mask;
            if params.version < 0x030201 {
                iframe = iframe.saturating_add(1);
            }
            if pframe == 0 {
                st.keyframe = true;
            }
            iframe.saturating_add(pframe) as i64
        }
        Kind::Vp8 => {
            let invisible = (granule >> 30) & 3 == 0;
            let pts = (granule >> 32) as i64 - i64::from(invisible);
            if (granule >> 3) & 0x07ff_ffff == 0 {
                st.keyframe = true;
            }
            pts
        }
        _ => {
            if granule > i64::MAX as u64 {
                NO_PTS
            } else {
                granule as i64
            }
        }
    }
}

fn calc_pts(st: &mut Stream, page_end: bool) -> (Option<i64>, Option<i64>) {
    let pts = st.lastpts.take();
    let dts = st.lastdts.take();
    if page_end && st.granule != NO_GRANULE {
        let granule = st.granule;
        st.granule = NO_GRANULE;
        let value = gptopts(st, granule as u64);
        if value != NO_PTS {
            st.lastpts = Some(value);
            st.lastdts = Some(value);
        }
    }
    (pts, dts)
}
