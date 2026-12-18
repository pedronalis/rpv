//! Native Ogg demuxer: pages with CRC and lacing, packets spanning pages, multiplexed and chained
//! bitstreams (each link has its own headers, codec parameters and timeline), granule timestamps
//! for Vorbis, Opus, FLAC, Speex, Theora and VP8, per-link granule bisection and a summed chain duration.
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
    Speex,
    Theora,
    Vp8,
    Unknown,
}

/// Lightweight page metadata without allocating segments or body bytes.
#[derive(Clone, Copy)]
struct PageMeta {
    start: u64,
    end: u64,
    flags: u8,
    granule: i64,
    serial: u32,
    seq: u32,
}

/// One Ogg page, with the CRC already checked.
struct Page {
    start: u64,
    end: u64,
    flags: u8,
    granule: i64,
    serial: u32,
    seq: u32,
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
    /// Speex header packets seen so far (header, then comment).
    speex_seq: u32,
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
    origin: Option<usize>,
    at_start: Option<bool>,
}

/// A complete packet of one page, with the page it started on.
struct Part {
    data: Vec<u8>,
    start: u64,
    end_page: bool,
}

struct Stream {
    /// Public stream index shared by every link with the same parameters.
    index: u32,
    serial: u32,
    /// Logical link this serial belongs to.
    link: usize,
    track: usize,
    read_started: bool,
    info: Option<StreamInfo>,
    kind: Kind,
    parser: Option<vorbis::Parser>,
    headers: Headers,
    header_pending: bool,
    /// Headers were already parsed by the opening scan; later copies are skipped.
    headers_known: bool,
    /// Bytes of a packet continued from the previous page.
    partial: Vec<u8>,
    /// Page where the packet now being assembled started.
    packet_start: u64,
    /// First packet timestamp of the link on the global timeline, in this stream's time base.
    link_start: i64,
    /// Last granule seen while scanning, ignoring pages that carry no granule.
    end_granule: i64,
    lastpts: Option<i64>,
    lastdts: Option<i64>,
    granule: i64,
    eos: bool,
    start_time: Option<i64>,
    pre_skip: u32,
    /// Samples in one Speex packet (frame size times frames per packet).
    speex_packet: i64,
    /// Page where the first data packet of the link starts; earlier pages hold headers.
    data_start: u64,
    cur_dts: i64,
    final_pts: i64,
    final_duration: i64,
    keyframe: bool,
    /// End of the last emitted packet, used to interpolate packets whose page gave no timestamp.
    next_dts: Option<i64>,
    /// Packets whose Ogg page gave no timestamp, held until the next timestamp anchors them.
    unknown: VecDeque<(Packet, i64)>,
}

/// One logical link: every serial that starts at the same BOS boundary, with its byte range and
/// playback length. Chained files put one link after another; multiplexed files put several serials
/// in the same link.
struct Link {
    start: u64,
    end: u64,
    streams: Vec<usize>,
    /// Last granule converted to seconds (what FFmpeg reports as duration for one link).
    meta_end: f64,
    /// Length used to place the next link on the global timeline, without Opus pre-skip.
    duration: f64,
    /// Start of this link on the global timeline, in seconds.
    offset: f64,
    /// The link already produced a data packet, so a later BOS starts a new link even without EOS.
    got_data: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Signature {
    kind: StreamKind,
    codec: Codec,
    time_base: Rational,
    width: u32,
    height: u32,
    sample_rate: u32,
    channels: u16,
}

pub struct OggDemuxer {
    input: Input,
    streams: Vec<Stream>,
    links: Vec<Link>,
    public: Vec<StreamInfo>,
    attached: Vec<(StreamInfo, Packet)>,
    attachments: Vec<Attachment>,
    position: u64,
    data_offset: u64,
    pending: VecDeque<Queued>,
    last_extradata: Option<Vec<u8>>,
    last_segment: Option<(usize, bool)>,
    duration: Option<Duration>,
}

const MAX_STREAMS: usize = 1024;
const MAX_PACKET: usize = 64 * 1024 * 1024;
const MAX_TOTAL_PARTIAL: usize = 64 * 1024 * 1024;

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
    /// The first link's extradata lives in `StreamInfo`; later links are handed as packet side data,
    /// which is how a player learns that the codec parameters changed.
    pub fn packet_extradata(&self) -> Option<&[u8]> {
        self.last_extradata.as_deref()
    }
    /// Number of logical links in this physical file (one for a non-chained stream).
    pub fn link_count(&self) -> usize {
        self.links.len()
    }
    /// Byte ranges of the logical links, in file order.
    pub fn link_ranges(&self) -> Vec<(u64, u64)> {
        self.links
            .iter()
            .map(|link| (link.start, link.end))
            .collect()
    }
    /// Total playback length of all links, in seconds. The demuxer also reports it as `duration`.
    pub fn chain_seconds(&self) -> Option<f64> {
        self.duration.map(|duration| duration.as_secs_f64())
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
            links: vec![],
            public: vec![],
            attached: vec![],
            attachments: vec![],
            position: 0,
            data_offset: 0,
            pending: VecDeque::new(),
            last_extradata: None,
            last_segment: None,
            duration: None,
        };
        if this.input.len <= (2 << 20) || !this.try_fast_scan()? {
            this.reset_catalog();
            this.scan()?;
        }
        if this.public.is_empty() {
            return Err(if this.has_unsupported_streams() {
                Error::Unsupported("Ogg stream codec".into())
            } else {
                invalid("no supported Ogg streams")
            });
        }
        this.duration = this.total_duration();
        Ok(this)
    }
    fn reset_catalog(&mut self) {
        self.streams.clear();
        self.links.clear();
        self.public.clear();
        self.attached.clear();
        self.attachments.clear();
        self.pending.clear();
        self.last_extradata = None;
        self.last_segment = None;
        self.data_offset = 0;
        self.position = 0;
    }
    /// Fast open for unchained files > 2 MiB: parses link-0 headers, verifies continuity at the
    /// midpoint and scans the tail for ending granules, falling back to `scan()` on any ambiguity.
    fn try_fast_scan(&mut self) -> Result<bool> {
        let head_limit = self.input.len.min(512 << 10);
        let mut at = 0u64;
        let mut link = Link {
            start: 0,
            end: 0,
            streams: vec![],
            meta_end: 0.0,
            duration: 0.0,
            offset: 0.0,
            got_data: false,
        };
        let mut first_data: Option<u64> = None;
        let mut head_seq: Vec<(u32, u32, i64)> = Vec::new();
        while at < head_limit {
            let page = match read_page(&mut self.input, at) {
                Ok(Some(page)) => page,
                Ok(None) | Err(Error::Eof) => return Ok(false),
                Err(e) => return Err(e),
            };
            at = page.end;
            let bos = page.flags & FLAG_BOS != 0;
            if bos && link.got_data {
                return Ok(false);
            }
            if page.flags & FLAG_EOS != 0 {
                return Ok(false);
            }
            if self.streams.is_empty() {
                link.start = page.start;
            }
            let Some(index) = self.stream_at(page.serial, 0, &page) else {
                return Ok(false);
            };
            {
                let st = &mut self.streams[index];
                st.granule = page.granule;
                if page.granule != NO_GRANULE {
                    st.end_granule = page.granule;
                }
            }
            if let Some(entry) = head_seq.iter_mut().find(|e| e.0 == page.serial) {
                entry.1 = page.seq;
            }
            if self.streams[index].header_pending {
                let parts = self.split_page(index, &page);
                for (i, part) in parts.iter().enumerate() {
                    if self.streams[index].kind == Kind::Unknown {
                        self.detect(index, &part.data);
                    }
                    let still_header =
                        self.header_packet(index, &part.data, &page, i + 1 == parts.len())?;
                    if still_header {
                        continue;
                    }
                    if self.streams[index].header_pending {
                        self.streams[index].data_start = part.start;
                        self.streams[index].header_pending = false;
                        self.streams[index].headers_known = true;
                    }
                    if first_data.is_none() {
                        first_data = Some(part.start);
                    }
                }
            } else if first_data.is_none() {
                first_data = Some(page.start);
            }
            link.end = page.end;
            if !link.streams.contains(&index) {
                link.streams.push(index);
                head_seq.push((page.serial, page.seq, page.granule));
            }
            if let Some(entry) = head_seq.iter_mut().find(|e| e.0 == page.serial) {
                entry.1 = page.seq;
                if page.granule != NO_GRANULE {
                    entry.2 = page.granule;
                }
            }
            if !self.streams[index].header_pending {
                link.got_data = true;
            }
            if link.got_data && self.streams.iter().all(|s| !s.header_pending) {
                break;
            }
        }
        if self.streams.is_empty()
            || !link.got_data
            || self
                .streams
                .iter()
                .any(|s| s.header_pending || s.kind == Kind::Unknown)
        {
            return Ok(false);
        }
        let data_start = first_data.unwrap_or(at);
        let tail_start = self.input.len.saturating_sub(256 << 10).max(at);
        // Probe near the midpoint for unexpected BOS/EOS/serials.
        let mid_probe = at + (tail_start.saturating_sub(at)) / 2;
        if mid_probe > at && mid_probe < tail_start {
            let mut pos = mid_probe;
            let limit = (mid_probe + (128 << 10)).min(tail_start);
            let mut mid_hits = 0usize;
            while pos < limit && mid_hits < 8 {
                let Ok(Some(meta)) = read_page_meta(&mut self.input, pos) else {
                    break;
                };
                pos = meta.end;
                if meta.flags & (FLAG_BOS | FLAG_EOS) != 0 {
                    return Ok(false);
                }
                let Some(h) = head_seq.iter_mut().find(|e| e.0 == meta.serial) else {
                    return Ok(false);
                };
                if meta.seq <= h.1
                    || (meta.granule != NO_GRANULE && h.2 != NO_GRANULE && meta.granule < h.2)
                {
                    return Ok(false);
                }
                h.1 = meta.seq;
                if meta.granule != NO_GRANULE {
                    h.2 = meta.granule;
                }
                mid_hits += 1;
            }
            if mid_hits == 0 {
                return Ok(false);
            }
        }
        // Scan the tail window without allocating segments/body bytes.
        let mut pos = tail_start;
        let mut tail_seen: Vec<(u32, u32, i64, bool)> = head_seq
            .iter()
            .map(|&(serial, seq, g)| (serial, seq, g, false))
            .collect();
        let mut last_end = at;
        while pos < self.input.len {
            let meta = match read_page_meta(&mut self.input, pos) {
                Ok(Some(meta)) => meta,
                Ok(None) | Err(Error::Eof) => break,
                Err(_) => return Ok(false),
            };
            pos = meta.end;
            last_end = meta.end;
            if meta.flags & FLAG_BOS != 0 {
                return Ok(false);
            }
            let Some(entry) = tail_seen.iter_mut().find(|e| e.0 == meta.serial) else {
                return Ok(false);
            };
            if meta.seq <= entry.1 {
                return Ok(false);
            }
            if meta.granule != NO_GRANULE {
                if entry.2 != NO_GRANULE && meta.granule < entry.2 {
                    return Ok(false);
                }
                entry.2 = meta.granule;
            }
            entry.1 = meta.seq;
            entry.3 = true;
        }
        if !tail_seen.iter().all(|e| e.3 && e.2 >= 0) {
            return Ok(false);
        }
        for &(serial, _, end_g, _) in &tail_seen {
            if let Some(st) = self.streams.iter_mut().find(|s| s.serial == serial) {
                st.end_granule = end_g;
            }
        }
        link.end = last_end.max(at);
        self.finish_link(link);
        self.data_offset = data_start;
        self.position = self.data_offset;
        self.assign_public();
        self.collect_pictures_all();
        self.reset_reading_state();
        Ok(true)
    }
    /// One pass over every page: builds the links, parses each link's headers and records the last
    /// granule of every serial. Chained duration needs all links, so a tail-only scan is not enough.
    fn scan(&mut self) -> Result<()> {
        let mut at = 0u64;
        let mut pending_link: Option<Link> = None;
        let mut first_data: Option<u64> = None;
        while at < self.input.len {
            let meta = match read_page_meta(&mut self.input, at) {
                Ok(Some(meta)) => meta,
                Ok(None) | Err(Error::Eof) => break,
                Err(e) => return Err(e),
            };
            let bos = meta.flags & FLAG_BOS != 0;
            let starts_link = match &pending_link {
                None => true,
                Some(link) => {
                    bos && (link.got_data
                        || link.streams.iter().all(|&index| self.streams[index].eos))
                }
            };
            let link_index = self.links.len();
            let existing = if starts_link {
                None
            } else {
                self.streams
                    .iter()
                    .position(|s| s.serial == meta.serial && s.link == link_index)
            };
            let need_body = existing.is_none_or(|idx| self.streams[idx].header_pending);
            if !need_body {
                at = meta.end;
                let index = existing.unwrap();
                {
                    let st = &mut self.streams[index];
                    st.granule = meta.granule;
                    if meta.granule != NO_GRANULE {
                        st.end_granule = meta.granule;
                    }
                    st.eos = meta.flags & FLAG_EOS != 0;
                }
                if first_data.is_none() {
                    first_data = Some(meta.start);
                }
                if let Some(link) = pending_link.as_mut() {
                    link.end = meta.end;
                    if !link.streams.contains(&index) {
                        link.streams.push(index);
                    }
                    link.got_data = true;
                }
                continue;
            }
            let page = match read_page(&mut self.input, meta.start) {
                Ok(Some(page)) => page,
                Ok(None) | Err(Error::Eof) => break,
                Err(e) => return Err(e),
            };
            at = page.end;
            let bos = page.flags & FLAG_BOS != 0;
            let starts_link = match &pending_link {
                None => true,
                Some(link) => {
                    bos && (link.got_data
                        || link.streams.iter().all(|&index| self.streams[index].eos))
                }
            };
            if starts_link {
                if let Some(link) = pending_link.take() {
                    self.finish_link(link);
                }
                if self.links.len() + usize::from(pending_link.is_some()) >= MAX_STREAMS {
                    return Err(invalid("too many Ogg links"));
                }
                pending_link = Some(Link {
                    start: page.start,
                    end: page.end,
                    streams: vec![],
                    meta_end: 0.0,
                    duration: 0.0,
                    offset: 0.0,
                    got_data: false,
                });
            }
            let link_index = self.links.len();
            let Some(index) = self.stream_at(page.serial, link_index, &page) else {
                return Err(invalid("too many Ogg streams"));
            };
            {
                let st = &mut self.streams[index];
                st.granule = page.granule;
                if page.granule != NO_GRANULE {
                    st.end_granule = page.granule;
                }
                st.eos = page.flags & FLAG_EOS != 0;
            }
            if self.streams[index].header_pending {
                let parts = self.split_page(index, &page);
                for (i, part) in parts.iter().enumerate() {
                    if self.streams[index].kind == Kind::Unknown {
                        self.detect(index, &part.data);
                    }
                    let still_header =
                        self.header_packet(index, &part.data, &page, i + 1 == parts.len())?;
                    if still_header {
                        continue;
                    }
                    if self.streams[index].header_pending {
                        self.streams[index].data_start = part.start;
                        self.streams[index].header_pending = false;
                        self.streams[index].headers_known = true;
                        if self.streams[index].link > 0
                            && self.streams[index].headers.pending.is_none()
                            && let Some(info) = self.streams[index].info.as_ref()
                            && !info.extradata.is_empty()
                        {
                            self.streams[index].headers.pending = Some(info.extradata.clone());
                        }
                    }
                    if first_data.is_none() {
                        first_data = Some(part.start);
                    }
                }
            } else if first_data.is_none() {
                // Data pages only need their granule for the link duration; assembling every
                // packet here would copy the whole file before playback starts.
                first_data = Some(page.start);
            }
            if let Some(link) = pending_link.as_mut() {
                link.end = page.end;
                if !link.streams.contains(&index) {
                    link.streams.push(index);
                }
                if !self.streams[index].header_pending {
                    link.got_data = true;
                }
            }
        }
        if let Some(link) = pending_link.take() {
            self.finish_link(link);
        }
        self.data_offset = first_data.unwrap_or(self.input.len);
        self.position = self.data_offset;
        self.assign_public();
        self.collect_pictures_all();
        self.reset_reading_state();
        Ok(())
    }
    fn stream_at(&mut self, serial: u32, link: usize, page: &Page) -> Option<usize> {
        if let Some(index) = self
            .streams
            .iter()
            .position(|stream| stream.serial == serial && stream.link == link)
        {
            return Some(index);
        }
        if self.streams.len() >= MAX_STREAMS {
            return None;
        }
        let kind = kind_of(&page.body);
        let mut info = (kind != Kind::Unknown).then(|| new_info(0, kind));
        if let Some(info) = info.as_mut()
            && kind == Kind::Flac
            && page.body.len() > 8
        {
            info.sample_rate = 0;
        }
        let index = self.streams.len();
        self.streams.push(Stream {
            index: 0,
            serial,
            link,
            track: 0,
            read_started: false,
            info,
            kind,
            parser: None,
            headers: Headers::default(),
            header_pending: true,
            headers_known: false,
            partial: vec![],
            packet_start: page.start,
            link_start: 0,
            end_granule: NO_GRANULE,
            lastpts: None,
            lastdts: None,
            granule: page.granule,
            eos: page.flags & FLAG_EOS != 0,
            start_time: None,
            pre_skip: 0,
            speex_packet: 0,
            data_start: 0,
            cur_dts: 0,
            final_pts: NO_PTS,
            final_duration: 0,
            keyframe: false,
            next_dts: None,
            unknown: VecDeque::new(),
        });
        Some(index)
    }
    fn finish_link(&mut self, mut link: Link) {
        for &index in &link.streams {
            let st = &mut self.streams[index];
            let Some(info) = st.info.as_ref() else {
                continue;
            };
            let tb = info.time_base;
            if tb.num <= 0 || tb.den <= 0 || st.end_granule == NO_GRANULE {
                continue;
            }
            let pts = gptopts(st, st.end_granule as u64);
            if pts < 0 {
                continue;
            }
            let seconds = pts as f64 * tb.num as f64 / tb.den as f64;
            if seconds.is_finite() && (0.0..1e12).contains(&seconds) {
                link.meta_end = link.meta_end.max(seconds);
            }
            let presented = if st.kind == Kind::Opus {
                (st.end_granule.saturating_sub(st.pre_skip as i64)).max(0)
            } else {
                pts
            };
            let seconds = presented as f64 * tb.num as f64 / tb.den as f64;
            if seconds.is_finite() && (0.0..1e12).contains(&seconds) {
                link.duration = link.duration.max(seconds);
            }
        }
        if !link.streams.is_empty() {
            self.links.push(link);
        }
    }
    fn assign_public(&mut self) {
        let mut seen: Vec<(Signature, usize, u32)> = Vec::new();
        self.public.clear();
        for link in &self.links {
            let mut used: Vec<u32> = Vec::new();
            let mut kinds = [0usize; 3];
            for &index in &link.streams {
                let st = &mut self.streams[index];
                let info = match st.info.clone() {
                    Some(info) => info,
                    None => continue,
                };
                let slot = match info.kind {
                    StreamKind::Video => 0,
                    StreamKind::Audio => 1,
                    StreamKind::Subtitle => 2,
                };
                let track = kinds[slot];
                kinds[slot] += 1;
                st.track = track;
                let wanted = signature_of(&info);
                let public = match seen.iter().find(|(signature, group, public)| {
                    *signature == wanted && *group == track && !used.contains(public)
                }) {
                    Some((_, _, public)) => *public,
                    None => {
                        let public = self.public.len() as u32;
                        seen.push((wanted, track, public));
                        let mut info = info;
                        info.index = public;
                        self.public.push(info);
                        public
                    }
                };
                used.push(public);
                st.index = public;
                st.info.as_mut().unwrap().index = public;
            }
        }
        let mut offset = 0.0f64;
        for link in &mut self.links {
            link.offset = offset;
            offset += link.duration;
        }
        for st in &mut self.streams {
            let link = self.links.get(st.link).map_or(0.0, |link| link.offset);
            let tb = st
                .info
                .as_ref()
                .map(|info| info.time_base)
                .unwrap_or(Rational { num: 1, den: 1 });
            st.link_start = to_ticks(link, tb);
        }
        self.public.sort_by_key(|info| info.index);
    }
    fn total_duration(&self) -> Option<Duration> {
        match self.links.len() {
            0 => None,
            1 => {
                let seconds = self.links[0].meta_end;
                (seconds > 0.0).then(|| Duration::from_secs_f64(seconds))
            }
            _ => {
                let total: f64 = self.links.iter().map(|link| link.duration).sum();
                (total > 0.0).then(|| Duration::from_secs_f64(total))
            }
        }
    }
    fn reset_reading_state(&mut self) {
        for st in &mut self.streams {
            st.partial.clear();
            st.unknown.clear();
            st.read_started = false;
            st.lastpts = Some(0);
            st.lastdts = None;
            st.granule = NO_GRANULE;
            st.eos = false;
            st.packet_start = self.data_offset;
            st.final_pts = NO_PTS;
            st.final_duration = 0;
            st.cur_dts = 0;
            st.keyframe = false;
            st.next_dts = None;
            if let Some(parser) = &mut st.parser {
                parser.reset();
            }
        }
    }
    /// Moves pictures found in a comment header onto their own streams and queues their packets.
    fn collect_pictures_all(&mut self) {
        for index in 0..self.streams.len() {
            self.collect_pictures(index);
        }
    }
    fn collect_pictures(&mut self, index: usize) {
        let pictures = std::mem::take(&mut self.streams[index].headers.pictures);
        let base = self.public.len() as u32;
        for (offset, picture) in pictures.into_iter().enumerate() {
            let index = base + offset as u32;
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
            // The public catalog already coalesces matching tracks across links.
            // Append the picture without rebuilding it from internal serials.
            self.public.push(info.clone());
            self.attached.push((info, packet.clone()));
            self.pending.push_back(Queued {
                packet,
                extradata: None,
                origin: None,
                at_start: None,
            });
        }
    }
    /// Identifies a stream whose first page started in the middle of a packet.
    fn detect(&mut self, index: usize, data: &[u8]) {
        let kind = kind_of(data);
        if kind == Kind::Unknown {
            return;
        }
        let st = &mut self.streams[index];
        st.kind = kind;
        st.info = Some(new_info(0, kind));
    }
    /// Splits one page into complete packets, keeping a trailing partial packet for the next page.
    fn split_page(&mut self, index: usize, page: &Page) -> Vec<Part> {
        // All packet assemblers share one budget, so many truncated links cannot each hold the
        // per-packet limit at the same time and multiply it by the stream count.
        let other: usize = self
            .streams
            .iter()
            .enumerate()
            .filter(|(position, _)| *position != index)
            .map(|(_, stream)| stream.partial.len())
            .sum();
        let budget = MAX_TOTAL_PARTIAL.saturating_sub(other);
        let st = &mut self.streams[index];
        if page.flags & FLAG_CONT == 0 {
            st.partial.clear();
            st.packet_start = page.start;
        }
        let mut out = Vec::new();
        let mut offset = 0usize;
        let mut discard = page.flags & FLAG_CONT != 0 && st.partial.is_empty();
        let mut current = std::mem::take(&mut st.partial);
        let mut too_big = false;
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
            if current.len().saturating_add(segment) > MAX_PACKET.min(budget) {
                current.clear();
                too_big = true;
            } else {
                current.extend_from_slice(&page.body[offset..end]);
            }
            offset = end;
            if segment < 255 {
                if !too_big {
                    out.push(Part {
                        data: std::mem::take(&mut current),
                        start: st.packet_start,
                        end_page: false,
                    });
                } else {
                    current.clear();
                    too_big = false;
                }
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
            Kind::Speex => speex_header(st, data),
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
        // Speex comment packets have no signature; the header pages come before the data.
        let speex_header_page = st.kind == Kind::Speex && page.start < st.data_start;
        if st.headers_known && (is_header_packet(st.kind, data) || speex_header_page) {
            return Ok(());
        }
        if st.header_pending {
            let still_header = match st.kind {
                Kind::Vorbis => vorbis_header(st, data)?,
                Kind::Opus => opus_header(st, data, page.flags & FLAG_BOS != 0)?,
                Kind::Flac => flac_header(st, data)?,
                Kind::Speex => speex_header(st, data)?,
                Kind::Theora => theora_header(st, data)?,
                Kind::Vp8 => vp8_header(st, data)?,
                Kind::Unknown => true,
            };
            if still_header {
                self.collect_pictures(index);
                return Ok(());
            }
            st.header_pending = false;
            st.headers_known = true;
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
                Kind::Speex => speex_packet(st, &ctx),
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
                if let Some(value) = pts.as_mut() {
                    *value = value.saturating_add(st.link_start);
                }
                if let Some(value) = dts.as_mut() {
                    *value = value.saturating_add(st.link_start);
                }
                // Granule conversion may mark a different packet; the frame header is authoritative.
                let keyframe = match st.kind {
                    Kind::Theora => data.first().is_some_and(|b| b & 0x40 == 0),
                    Kind::Vp8 => data.first().is_some_and(|b| b & 1 == 0),
                    _ => true,
                };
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
                    origin: Some(index),
                    at_start: None,
                });
            }
            st.next_dts = Some(pts.saturating_add(duration.max(0)));
            self.pending.extend(held);
            self.pending.push_back(Queued {
                packet,
                extradata,
                origin: Some(index),
                at_start: None,
            });
        } else if duration > 0 {
            self.streams[index].unknown.push_back((packet, duration));
        } else {
            self.pending.push_back(Queued {
                packet,
                extradata,
                origin: Some(index),
                at_start: None,
            });
        }
    }
    fn flush_unknown(&mut self) {
        for (index, st) in self.streams.iter_mut().enumerate() {
            let mut at = st.link_start;
            for (mut packet, d) in st.unknown.drain(..) {
                packet.pts = Some(at);
                packet.dts = Some(at);
                at = at.saturating_add(d.max(1));
                self.pending.push_back(Queued {
                    packet,
                    extradata: None,
                    origin: Some(index),
                    at_start: None,
                });
            }
        }
    }
    fn link_at(&self, position: u64) -> usize {
        self.links
            .iter()
            .position(|link| position < link.end)
            .unwrap_or_else(|| self.links.len().saturating_sub(1))
    }
    fn read_page_packets(&mut self, page: Page) -> Result<()> {
        let link = self.link_at(page.start);
        let Some(index) = self.stream_at(page.serial, link, &page) else {
            return Ok(());
        };
        {
            let st = &mut self.streams[index];
            st.granule = page.granule;
            st.eos = page.flags & FLAG_EOS != 0;
        }
        let parts = self.split_page(index, &page);
        for (i, part) in parts.iter().enumerate() {
            if self.streams[index].kind == Kind::Unknown {
                self.detect(index, &part.data);
            }
            self.data_packet(index, &part.data, &parts[i + 1..], &page, part.end_page)?;
        }
        Ok(())
    }
    /// Bisects pages inside one link by granule and returns the page start before the target.
    fn bisect(&mut self, target: i64, link: usize, stream: usize) -> u64 {
        let (mut lo, mut hi) = match self.links.get(link) {
            Some(link) => (link.start, link.end),
            None => (self.data_offset, self.input.len),
        };
        let mut best = lo;
        let serial = self.streams[stream].serial;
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
            while page.serial != serial && at < hi {
                match read_page(&mut self.input, at) {
                    Ok(Some(next)) => {
                        at = next.end;
                        page = next;
                    }
                    _ => break,
                }
            }
            if page.serial != serial || page.granule < 0 {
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
    fn reset_at(&mut self, position: u64, link: usize) {
        let at_start = position <= self.links.get(link).map_or(0, |link| link.start);
        for st in &mut self.streams {
            st.partial.clear();
            st.unknown.clear();
            st.lastpts = at_start.then_some(0);
            st.read_started = position > self.links[st.link].start;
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
        self.last_segment = None;
    }

    fn pop_packet(&mut self) -> Option<Packet> {
        let queued = self.pending.pop_front()?;
        self.last_extradata = queued.extradata;
        self.last_segment = queued.origin.map(|index| {
            let first = queued.at_start.unwrap_or(!self.streams[index].read_started);
            self.streams[index].read_started = true;
            (index, first)
        });
        Some(queued.packet)
    }
}

fn signature_of(info: &StreamInfo) -> Signature {
    Signature {
        kind: info.kind,
        codec: info.codec.clone(),
        time_base: info.time_base,
        width: info.width,
        height: info.height,
        sample_rate: info.sample_rate,
        channels: info.channels,
    }
}

fn is_header_packet(kind: Kind, data: &[u8]) -> bool {
    match kind {
        Kind::Vorbis => data.first().is_some_and(|byte| byte & 1 != 0 && *byte <= 5),
        Kind::Opus => data.starts_with(b"OpusHead") || data.starts_with(b"OpusTags"),
        Kind::Flac => data.starts_with(b"\x7fFLAC") || data.first().is_some_and(|b| b & 0x7f == 4),
        Kind::Theora => data.first().is_some_and(|byte| byte & 0x80 != 0),
        Kind::Vp8 => data.len() >= 6 && data[0] == 0x4f && matches!(data[5], 1 | 2),
        Kind::Speex => data.starts_with(b"Speex   "),
        Kind::Unknown => false,
    }
}

fn to_ticks(seconds: f64, tb: Rational) -> i64 {
    if tb.num <= 0 || tb.den <= 0 || !seconds.is_finite() {
        return 0;
    }
    let ticks = (seconds * tb.den as f64 / tb.num as f64).round();
    if ticks.is_finite() && ticks >= i64::MIN as f64 && ticks <= i64::MAX as f64 {
        ticks as i64
    } else {
        0
    }
}

impl Demuxer for OggDemuxer {
    fn has_stream_segments(&self) -> bool {
        self.links.len() > 1
    }
    fn packet_stream_info(&self, selected: u32) -> Option<PacketStreamInfo<'_>> {
        let (index, at_start) = self.last_segment?;
        let current = &self.streams[index];
        let info = current.info.as_ref()?;
        let chosen = self.streams.iter().find(|s| {
            s.index == selected && s.info.as_ref().is_some_and(|i| i.kind == info.kind)
        })?;
        if chosen.track != current.track {
            return None;
        }
        Some(PacketStreamInfo {
            epoch: index as u64,
            info,
            at_start,
        })
    }
    fn streams(&self) -> &[StreamInfo] {
        &self.public
    }
    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
    fn attached_picture(&self, stream: u32) -> Option<&[u8]> {
        self.attached
            .iter()
            .find(|(info, _)| info.index == stream)
            .map(|(_, packet)| packet.data.as_slice())
    }
    fn duration(&self) -> Option<Duration> {
        self.duration
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(packet) = self.pop_packet() {
                return Ok(Some(packet));
            }
            if self.position >= self.input.len {
                self.flush_unknown();
                if let Some(packet) = self.pop_packet() {
                    return Ok(Some(packet));
                }
                self.last_segment = None;
                self.last_extradata = None;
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
        let seconds = to.as_secs_f64();
        let link = self
            .links
            .iter()
            .position(|link| seconds < link.offset + link.duration)
            .unwrap_or_else(|| self.links.len().saturating_sub(1));
        if self.links.is_empty() {
            return Err(Error::Unsupported("seek without a media stream".into()));
        }
        let stream = self.links[link]
            .streams
            .iter()
            .copied()
            .find(|&index| {
                self.streams[index]
                    .info
                    .as_ref()
                    .is_some_and(|info| info.kind == StreamKind::Video)
            })
            .or_else(|| {
                self.links[link].streams.iter().copied().find(|&index| {
                    self.streams[index]
                        .info
                        .as_ref()
                        .is_some_and(|info| info.kind == StreamKind::Audio)
                })
            })
            .ok_or_else(|| Error::Unsupported("seek without a media stream".into()))?;
        let tb = self.streams[stream]
            .info
            .as_ref()
            .map(|info| info.time_base)
            .unwrap_or(Rational { num: 1, den: 1 });
        if tb.num <= 0 || tb.den <= 0 {
            return Err(Error::Invalid("invalid time base".into()));
        }
        let global_target = to_ticks(seconds, tb);
        let local_target = global_target.saturating_sub(self.streams[stream].link_start);
        if local_target <= 0 {
            self.reset_at(self.links[link].start, link);
            return Ok(());
        }
        let keyframe_only = matches!(mode, SeekMode::Keyframe)
            && self.streams[stream]
                .info
                .as_ref()
                .is_some_and(|i| i.kind == StreamKind::Video);
        let mut position = self.bisect(local_target, link, stream);
        if keyframe_only {
            // Granules locate the preceding intra frame without decoding for Theora and VP8.
            // Start bisection one frame earlier so its complete page is retained.
            let mut anchor = self.links[link].start;
            let stream_kind = self.streams[stream].kind;
            if matches!(stream_kind, Kind::Theora | Kind::Vp8) {
                let mut cursor = position;
                while cursor < self.links[link].end {
                    let Some(page) = read_page_meta(&mut self.input, cursor)? else {
                        break;
                    };
                    cursor = page.end;
                    if page.serial == self.streams[stream].serial && page.granule >= 0 {
                        let key = match stream_kind {
                            Kind::Theora => {
                                let params = self.streams[stream].headers.theora;
                                (page.granule as u64 >> params.shift) as i64
                                    + i64::from(params.version < 0x030201)
                                    - 1
                            }
                            Kind::Vp8 => {
                                let g = page.granule as u64;
                                let pts = (g >> 32) as i64 - i64::from((g >> 30) & 3 == 0);
                                let dist = ((g >> 3) & 0x07ff_ffff) as i64;
                                pts.saturating_sub(dist)
                            }
                            _ => unreachable!(),
                        };
                        anchor = self.bisect(key.saturating_sub(1), link, stream);
                        break;
                    }
                }
            }
            position = anchor;
        }
        self.reset_at(position, link);
        let public = self.streams[stream].index;
        while let Some(packet) = self.read_packet()? {
            let at_target = packet.stream == public
                && if keyframe_only {
                    packet.keyframe
                } else {
                    packet.pts.is_some_and(|pts| pts >= global_target)
                };
            if at_target {
                self.pending.push_front(Queued {
                    packet,
                    extradata: self.last_extradata.take(),
                    origin: self.last_segment.map(|(index, _)| index),
                    at_start: self.last_segment.map(|(_, first)| first),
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
        Kind::Speex => Codec::Other("speex".into()),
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
    } else if data.starts_with(b"Speex   ") {
        Kind::Speex
    } else {
        Kind::Unknown
    }
}

fn find_oggs(input: &mut Input, from: u64) -> Result<Option<u64>> {
    let mut search = from;
    while search + 4 <= input.len {
        if input.read_slice(search, 4)? == b"OggS" {
            return Ok(Some(search));
        }
        let take = (input.len - search).min(MAX_PAGE) as usize;
        let chunk = input.read_slice(search, take)?;
        if let Some(found) = chunk.windows(4).position(|window| window == b"OggS") {
            return Ok(Some(search + found as u64));
        }
        if search + take as u64 >= input.len {
            return Ok(None);
        }
        search += (take - 3) as u64;
    }
    Ok(None)
}

type VerifiedPage = (PageMeta, [u8; 255], usize, usize);

fn verify_and_decode_page(input: &mut Input, at: u64) -> Result<Option<VerifiedPage>> {
    let mut search = at;
    while let Some(start) = find_oggs(input, search)? {
        if start + 27 > input.len {
            return Err(Error::Eof);
        }
        let header: [u8; 27] = input.read_exact_array(start)?;
        let version = header[4];
        let count = header[26] as usize;
        let tail_len = 27u64 + count as u64;
        if start + tail_len > input.len {
            return Err(Error::Eof);
        }
        let mut segs = [0u8; 255];
        segs[..count].copy_from_slice(input.read_slice(start + 27, count)?);
        let body_len: usize = segs[..count].iter().map(|&v| v as usize).sum();
        if start + tail_len + body_len as u64 > input.len {
            return Err(Error::Eof);
        }
        let stored = u32::from_le_bytes(header[22..26].try_into().unwrap());
        let mut header_zeroed = header;
        header_zeroed[22..26].fill(0);
        let mut crc = crc32_update(0, &header_zeroed);
        crc = crc32_update(crc, &segs[..count]);
        let body_slice = input.read_slice(start + tail_len, body_len)?;
        crc = crc32_update(crc, body_slice);
        if crc != stored || version != 0 {
            search = start + 4;
            continue;
        }
        let granule = i64::from_le_bytes(header[6..14].try_into().unwrap());
        let serial = u32::from_le_bytes(header[14..18].try_into().unwrap());
        let seq = u32::from_le_bytes(header[18..22].try_into().unwrap());
        return Ok(Some((
            PageMeta {
                start,
                end: start + tail_len + body_len as u64,
                flags: header[5],
                granule,
                serial,
                seq,
            },
            segs,
            count,
            body_len,
        )));
    }
    Ok(None)
}

fn read_page_meta(input: &mut Input, at: u64) -> Result<Option<PageMeta>> {
    Ok(verify_and_decode_page(input, at)?.map(|(meta, _, _, _)| meta))
}

fn read_page(input: &mut Input, at: u64) -> Result<Option<Page>> {
    let Some((meta, segs, count, body_len)) = verify_and_decode_page(input, at)? else {
        return Ok(None);
    };
    let tail_start = meta.start + 27;
    let body_start = tail_start + count as u64;
    let body = input.read(body_start, body_len as u64)?;
    Ok(Some(Page {
        start: meta.start,
        end: meta.end,
        flags: meta.flags,
        granule: meta.granule,
        serial: meta.serial,
        seq: meta.seq,
        segments: segs[..count].to_vec(),
        body,
    }))
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut value = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 0x8000_0000 != 0 {
                (value << 1) ^ 0x04c1_1db7
            } else {
                value << 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

const fn crc_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    tables[0] = crc_table();
    let mut t = 1usize;
    while t < 8 {
        let mut i = 0usize;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = (prev << 8) ^ tables[0][(prev >> 24) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
}

const CRC_TABLES: [[u32; 256]; 8] = crc_tables();

fn crc32_update(mut crc: u32, mut data: &[u8]) -> u32 {
    while let Some((chunk, rest)) = data.split_first_chunk::<8>() {
        let a = crc ^ u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let b = u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = CRC_TABLES[7][(a >> 24) as usize]
            ^ CRC_TABLES[6][((a >> 16) & 0xff) as usize]
            ^ CRC_TABLES[5][((a >> 8) & 0xff) as usize]
            ^ CRC_TABLES[4][(a & 0xff) as usize]
            ^ CRC_TABLES[3][(b >> 24) as usize]
            ^ CRC_TABLES[2][((b >> 16) & 0xff) as usize]
            ^ CRC_TABLES[1][((b >> 8) & 0xff) as usize]
            ^ CRC_TABLES[0][(b & 0xff) as usize];
        data = rest;
    }
    for &byte in data {
        crc = (crc << 8) ^ CRC_TABLES[0][(((crc >> 24) as u8) ^ byte) as usize];
    }
    crc
}

#[cfg(test)]
fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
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
            if data.len() < 16 || &data[1..7] != b"vorbis" {
                return Err(invalid("truncated Vorbis comment header"));
            }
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
            if st.link > 0 {
                // FFmpeg hands a chained Vorbis link as three big-endian 16-bit lengths.
                st.headers.pending = Some(chained_extradata(&st.headers.packets));
            }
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
    if st.link > 0 {
        st.headers.pending = Some(data.to_vec());
    }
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

/// The Speex header packet, then the comment packet; like FFmpeg, packets after these two
/// are data even when the header announces extra headers.
fn speex_header(st: &mut Stream, data: &[u8]) -> Result<bool> {
    match st.headers.speex_seq {
        0 => {
            if data.len() < 68 || !data.starts_with(b"Speex   ") {
                return Err(invalid("invalid Speex header"));
            }
            let field = |at: usize| i32::from_le_bytes(data[at..at + 4].try_into().unwrap());
            let rate = field(36);
            let channels = field(48);
            let (size, frames) = (field(56), field(64));
            if rate <= 0 {
                return Err(invalid("invalid Speex sample rate"));
            }
            if !(1..=2).contains(&channels) {
                return Err(invalid("invalid Speex channel count"));
            }
            if size < 0
                || frames < 0
                || i64::from(size) * i64::from(frames) > i64::from(i32::MAX / 256)
            {
                return Err(invalid("invalid Speex packet size"));
            }
            st.speex_packet = i64::from(size) * i64::from(frames.max(1));
            if let Some(info) = st.info.as_mut() {
                info.codec = Codec::Other("speex".into());
                info.kind = StreamKind::Audio;
                set_audio(info, rate as u32, channels as u16);
                info.extradata = data.to_vec();
            }
            if st.link > 0 {
                st.headers.pending = Some(data.to_vec());
            }
        }
        1 => metadata(st, data),
        _ => return Ok(false),
    }
    st.headers.speex_seq += 1;
    Ok(true)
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
        if st.link > 0 {
            st.headers.pending = Some(stream.to_vec());
        }
        set_audio(info, rate, channels);
    } else if kind == 4 {
        if data.len() < 12 {
            return Err(invalid("truncated FLAC comment header"));
        }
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
            if w > 0 && h > 0 && w <= width && h <= height {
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

/// FFmpeg's Speex timing: every packet lasts the header's packet size, the first page's
/// granule fixes the start, and the last packet of the final page takes what the granule
/// leaves.
fn speex_packet(st: &mut Stream, ctx: &Ctx<'_>) -> (bool, i64) {
    let size = st.speex_packet;
    let earlier = size.saturating_mul(ctx.remaining.len() as i64);
    if ctx.eos
        && ctx.granule > 0
        && let Some(last) = st.lastpts
    {
        st.final_duration = ctx.granule.saturating_sub(last).saturating_sub(earlier);
    }
    if st.lastpts == Some(0) && ctx.granule > 0 {
        let start = ctx.granule.saturating_sub(earlier.saturating_add(size));
        st.lastpts = Some(start);
        st.lastdts = Some(start);
    }
    let duration = if ctx.eos && ctx.page_end && st.final_duration != 0 {
        st.final_duration
    } else {
        size
    };
    (false, duration)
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
    st.keyframe = data.first().is_some_and(|first| first & 0x40 == 0);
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
        st.keyframe = first & 1 == 0;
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
