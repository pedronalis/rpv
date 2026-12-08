//! Native Matroska/EBML demuxer with bounded streaming reads.
//!
//! Damaged input degrades instead of failing: a cut-off file plays up to the cut, a track with an
//! unsupported feature is dropped alone, and a corrupt block is skipped or resynchronised past.
use rpv_core::{container::*, *};
use std::{collections::VecDeque, path::Path, time::Duration};
mod codec;
mod color;
mod reorder;
#[cfg(test)]
mod tests;

const EBML: u64 = 0x1a45dfa3;
const SEGMENT: u64 = 0x18538067;
const SEEK_HEAD: u64 = 0x114d9b74;
const INFO: u64 = 0x1549a966;
const TRACKS: u64 = 0x1654ae6b;
const ATTACHMENTS: u64 = 0x1941a469;
const CUES: u64 = 0x1c53bb6b;
const CLUSTER: u64 = 0x1f43b675;
const CHAPTERS: u64 = 0x1043a770;
const TAGS: u64 = 0x1254c367;
const TIMESTAMP: u64 = 0xe7;
/// Any of these ends an unknown-size cluster.
const LEVEL1: [u64; 8] = [
    SEEK_HEAD,
    INFO,
    TRACKS,
    ATTACHMENTS,
    CUES,
    CLUSTER,
    CHAPTERS,
    TAGS,
];
/// A frame that inflates past this is treated as corrupt.
const MAX_INFLATED: usize = 64 << 20;
/// Attachment bytes kept in memory; attachments past this budget are skipped.
const MAX_ATTACHMENTS: usize = 512 << 20;
/// Block additions kept in memory for one block; past this budget they are dropped.
const MAX_ADDITIONS: usize = 16 << 20;

enum Encoding {
    Strip(Vec<u8>),
    Zlib,
}
struct Track {
    video_metadata: Option<rpv_core::video_metadata::FrameMetadata>,
    dolby_vision_profile: Option<u8>,
    display_shape: Option<[u32; 2]>,
    codec_id: String,
    audio_coding: AudioCoding,
    number: u64,
    info: StreamInfo,
    default_ns: u64,
    delay_ns: u64,
    seek_pre_roll_ns: u64,
    /// Rate the codec frames are counted in (SamplingFrequency; SBR doubles only the output rate).
    core_rate: u32,
    reorder: usize,
    pts: Vec<i64>,
    /// Content encodings applied to every frame, in decoding order.
    encodings: Vec<Encoding>,
}
impl Track {
    fn delay_ticks(&self, scale: u64) -> i64 {
        ((self.delay_ns as i128 + scale as i128 / 2) / scale as i128) as i64
    }
}
/// One `BlockMore` of a `BlockAdditions` element, in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockAddition {
    /// `BlockAddID`; defaults to 1 (opaque data) when the file omits it.
    pub id: u64,
    pub data: Vec<u8>,
}
struct Queued {
    packet: Packet,
    additions: Vec<BlockAddition>,
    /// `DiscardPadding` of the block, in nanoseconds.
    discard_ns: Option<u64>,
}
#[derive(Clone, Copy)]
struct Cluster {
    end: u64,
    time: i64,
}
pub struct MkvDemuxer {
    input: Input,
    tracks: Vec<Track>,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    chapters: Vec<Chapter>,
    segment_start: u64,
    segment_end: u64,
    first_cluster: u64,
    /// (time, track number, absolute cluster position) from Cues, filtered to the seek track.
    cues: Vec<(i64, u64, u64)>,
    /// Cluster (time, position) list, built only when a seek finds no usable Cues.
    index: Option<Vec<(i64, u64)>>,
    /// Stream whose keyframes anchor seeking: the first video track, else the first audio track.
    seek_stream: Option<u32>,
    scale: u64,
    duration: Option<Duration>,
    /// First audio or video timestamp of the first cluster, in ticks, when above zero.
    start: Option<i64>,
    /// Next top-level element to read once the current cluster is done.
    top: u64,
    cluster: Option<Cluster>,
    cursor: u64,
    pending: VecDeque<Queued>,
    /// Additions of the packet returned by the last `read_packet` call.
    last_additions: Vec<BlockAddition>,
    /// `DiscardPadding` of the packet returned by the last `read_packet` call, in nanoseconds.
    last_discard_ns: Option<u64>,
    /// After a seek without Cues: drop seek-stream packets until its next keyframe.
    need_key: bool,
    only_track: Option<u64>,
    scan_until: Option<i64>,
}
/// Reads an element header; a declared size running past `end` is clamped and reported as truncated.
fn header(input: &mut Input, at: u64, end: u64) -> Result<(Element, bool)> {
    if at >= end {
        return Err(Error::Eof);
    }
    let data = input.read(at, (end - at).min(12))?;
    let mut cursor = 0;
    let (id, id_len) = vint(&data, &mut cursor, true)?;
    if id_len > 4 {
        return Err(invalid("EBML ID exceeds four bytes"));
    }
    let (size, size_len) = vint(&data, &mut cursor, false)?;
    let unknown = size == (1u64 << (7 * size_len)) - 1;
    let data_at = at + cursor as u64;
    let declared = data_at.checked_add(size).filter(|&e| e <= end);
    let truncated = !unknown && declared.is_none();
    Ok((
        Element {
            id,
            data: data_at.min(end),
            end: declared.filter(|_| !unknown).unwrap_or(end),
            unknown,
        },
        truncated,
    ))
}
impl MkvDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::parse(Input::open(path)?)
    }
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::parse(Input::memory(bytes))
    }
    /// Rewinds a subtitle-only scan; other blocks are skipped before reading their payloads.
    pub fn subtitle_only(&mut self, index: u32, through: Duration) -> Result<()> {
        let track = self
            .tracks
            .iter()
            .find(|t| t.info.index == index && t.info.kind == StreamKind::Subtitle)
            .ok_or_else(|| invalid("subtitle scan stream index"))?;
        self.only_track = Some(track.number);
        self.subtitle_until(through);
        self.top = self.first_cluster;
        self.cluster = None;
        self.cursor = 0;
        self.pending.clear();
        self.need_key = false;
        self.last_additions.clear();
        self.last_discard_ns = None;
        Ok(())
    }
    /// Advances the time limit of a subtitle scan without losing its current position.
    pub fn subtitle_until(&mut self, through: Duration) {
        if self.only_track.is_none() {
            return;
        }
        let delay = self
            .only_track
            .and_then(|number| self.tracks.iter().find(|t| t.number == number))
            .map_or(0, |t| t.delay_ticks(self.scale).max(0));
        // A block can precede its cluster timestamp by 32768 ticks, plus CodecDelay.
        self.scan_until = Some(
            ((through.as_nanos() / self.scale as u128).min(i64::MAX as u128) as i64)
                .saturating_add(32768)
                .saturating_add(delay),
        );
    }
    fn selected_block(&mut self, e: Element) -> bool {
        let Some(selected) = self.only_track else {
            return true;
        };
        let mut at = e.data;
        while at < e.end {
            let block = if e.id == 0xa3 {
                e
            } else {
                let Ok((child, truncated)) = header(&mut self.input, at, e.end) else {
                    return false;
                };
                if truncated || child.unknown || child.end <= at {
                    return false;
                }
                at = child.end;
                if child.id != 0xa1 {
                    continue;
                }
                child
            };
            let Ok(bytes) = self.input.read(block.data, (block.end - block.data).min(8)) else {
                return false;
            };
            return vint(&bytes, &mut 0, false).is_ok_and(|(number, _)| number == selected);
        }
        false
    }
    /// Original CodecID, preserving the distinct WebVTT packet layouts.
    pub fn codec_id(&self, index: u32) -> Option<&str> {
        self.tracks
            .iter()
            .find(|t| t.info.index == index)
            .map(|t| t.codec_id.as_str())
    }
    /// `BlockAdditions` of the packet returned by the last `read_packet` call.
    ///
    /// The additions travel beside the core `Packet`, whose contract is shared by every container.
    /// They are empty for a plain `SimpleBlock` and cleared by seeking.
    pub fn block_additions(&self) -> &[BlockAddition] {
        &self.last_additions
    }
    /// `DiscardPadding` of the packet returned by the last `read_packet` call, in nanoseconds.
    ///
    /// Opus (and other codecs with a precise sample grid) use it to cut the last frame at the
    /// exact sample the encoder intended; the value is not part of the shared `Packet`.
    pub fn discard_padding_ns(&self) -> Option<u64> {
        self.last_discard_ns
    }
    /// `CodecDelay` of a track, in nanoseconds. Matroska already applies it to packet
    /// timestamps, so this accessor is for diagnostics and container parity.
    pub fn codec_delay_ns(&self, stream: u32) -> Option<u64> {
        self.tracks
            .iter()
            .find(|track| track.info.index == stream)
            .map(|track| track.delay_ns)
            .filter(|delay| *delay > 0)
    }
    /// `SeekPreRoll` of a track, in nanoseconds. It tells the player how far before a seek
    /// target it must start feeding a codec with inter-frame dependencies.
    pub fn seek_pre_roll_ns(&self, stream: u32) -> Option<u64> {
        self.tracks
            .iter()
            .find(|track| track.info.index == stream)
            .map(|track| track.seek_pre_roll_ns)
            .filter(|roll| *roll > 0)
    }
    fn parse(mut input: Input) -> Result<Self> {
        let len = input.len;
        let (head, truncated) = header(&mut input, 0, len)?;
        if head.id != EBML || head.unknown || truncated {
            return Err(invalid("missing EBML header"));
        }
        let bytes = input.read(head.data, head.end - head.data)?;
        if !elements(&bytes)?
            .iter()
            .any(|(id, data)| *id == 0x4282 && ["matroska", "webm"].contains(&text(data).as_str()))
        {
            return Err(invalid("not Matroska/WebM"));
        }
        let mut at = head.end;
        // A Segment declared larger than the file (download cut short) is read up to the end.
        let segment = loop {
            let (e, _) = header(&mut input, at, len)?;
            if e.id == SEGMENT {
                break e;
            }
            if e.unknown || e.end <= at {
                return Err(invalid("missing Segment"));
            }
            at = e.end;
        };
        let mut this = Self {
            input,
            tracks: vec![],
            streams: vec![],
            attachments: vec![],
            chapters: vec![],
            segment_start: segment.data,
            segment_end: segment.end,
            first_cluster: segment.end,
            cues: vec![],
            index: None,
            seek_stream: None,
            scale: 1_000_000,
            duration: None,
            start: None,
            top: segment.end,
            cluster: None,
            cursor: 0,
            pending: VecDeque::new(),
            last_additions: vec![],
            last_discard_ns: None,
            need_key: false,
            only_track: None,
            scan_until: None,
        };
        let mut meta = Meta::default();
        // Read the metadata in front of the first cluster; the clusters themselves are never scanned here.
        let mut at = segment.data;
        while at < this.segment_end {
            let Ok((e, truncated)) = header(&mut this.input, at, this.segment_end) else {
                break;
            };
            if e.id == CLUSTER {
                this.first_cluster = at;
                break;
            }
            if truncated || e.unknown {
                break;
            }
            this.top_level(at, e, &mut meta)?;
            at = e.end;
        }
        // Cues, and often Attachments, sit after the clusters: reach them through the SeekHead.
        let mut i = 0;
        while let Some(&(id, position)) = meta.seeks.get(i) {
            i += 1;
            let Some(at) = this
                .segment_start
                .checked_add(position)
                .filter(|&p| p < this.segment_end)
            else {
                continue;
            };
            if meta.visited.contains(&at) || (id != SEEK_HEAD && meta.done.contains(&id)) {
                continue;
            }
            let Ok((e, truncated)) = header(&mut this.input, at, this.segment_end) else {
                continue;
            };
            if e.id == id && !truncated && !e.unknown {
                this.top_level(at, e, &mut meta)?;
            }
        }
        if this.tracks.is_empty() {
            return Err(invalid("no tracks"));
        }
        if let Some(ticks) = meta.duration_ticks {
            let seconds = ticks * this.scale as f64 / 1e9;
            if (0.0..1e12).contains(&seconds) {
                this.duration = Some(Duration::from_secs_f64(seconds));
            }
        }
        let gcd = gcd(this.scale, 1_000_000_000) as i64;
        for track in &mut this.tracks {
            track.info.time_base = Rational {
                num: this.scale as i64 / gcd,
                den: 1_000_000_000 / gcd,
            };
            track.reorder = reorder::depth(&track.info.codec, &track.info.extradata)
                .unwrap_or(0)
                .min(16);
        }
        this.streams = this.tracks.iter().map(|t| t.info.clone()).collect();
        let anchor = [StreamKind::Video, StreamKind::Audio]
            .iter()
            .find_map(|kind| this.tracks.iter().find(|t| t.info.kind == *kind));
        if let Some(track) = anchor {
            this.seek_stream = Some(track.info.index);
            let number = track.number;
            if this.cues.iter().any(|c| c.1 == number) {
                this.cues.retain(|c| c.1 == number);
            }
        }
        this.cues.sort_unstable_by_key(|c| c.0);
        this.top = this.first_cluster;
        this.start = this.first_ticks().filter(|&ticks| ticks > 0);
        if let (Some(start), Some(duration)) = (this.start_time(), this.duration)
            && this.duration_is_end_time(duration)
        {
            this.duration = Some(duration.saturating_sub(start));
        }
        Ok(this)
    }
    /// Muxers disagree on `Duration` when the clock does not start at zero: FFmpeg writes
    /// the end time, mkvmerge (`--split ... --link`, `--sync`) the length. Cue times are on
    /// the absolute clock, so a Duration that reaches the last cue is an end time; one that
    /// falls short of it, or a file without Cues, is a length, as FFmpeg reads it.
    fn duration_is_end_time(&self, duration: Duration) -> bool {
        self.cues.last().is_some_and(|&(time, _, _)| {
            duration.as_nanos() >= time.max(0) as u128 * self.scale as u128
        })
    }
    /// FFmpeg's `start_time`: the earliest audio or video block of the first cluster. A
    /// `CodecDelay` moves the packet earlier but its priming is never heard, so, as in FFmpeg,
    /// the block time itself is where sound starts. Only block headers are read.
    fn first_ticks(&mut self) -> Option<i64> {
        let (cluster, _) = header(&mut self.input, self.first_cluster, self.segment_end).ok()?;
        if cluster.id != CLUSTER {
            return None;
        }
        let mut wanted: Vec<u64> = self
            .tracks
            .iter()
            .filter(|t| matches!(t.info.kind, StreamKind::Video | StreamKind::Audio))
            .map(|t| t.number)
            .collect();
        let (mut time, mut first, mut at) = (0i64, None::<i64>, cluster.data);
        for _ in 0..256 {
            if wanted.is_empty() {
                break;
            }
            let Ok((e, truncated)) = header(&mut self.input, at, cluster.end) else {
                break;
            };
            if LEVEL1.contains(&e.id) || truncated || e.unknown || e.end <= at {
                break;
            }
            at = e.end;
            let block = match e.id {
                TIMESTAMP => {
                    time = uint(&self.input.read(e.data, e.end - e.data).ok()?).ok()? as i64;
                    continue;
                }
                0xa3 => e,
                0xa0 => {
                    let mut child_at = e.data;
                    let mut found = None;
                    while child_at < e.end {
                        let Ok((child, bad)) = header(&mut self.input, child_at, e.end) else {
                            break;
                        };
                        if bad || child.unknown || child.end <= child_at {
                            break;
                        }
                        child_at = child.end;
                        if child.id == 0xa1 {
                            found = Some(child);
                            break;
                        }
                    }
                    let Some(block) = found else {
                        continue;
                    };
                    block
                }
                _ => continue,
            };
            let Ok(bytes) = self
                .input
                .read(block.data, (block.end - block.data).min(11))
            else {
                break;
            };
            let mut cursor = 0;
            let Ok((number, _)) = vint(&bytes, &mut cursor, false) else {
                continue;
            };
            let Some(rel) = bytes.get(cursor..cursor + 2) else {
                continue;
            };
            let Some(position) = wanted.iter().position(|&n| n == number) else {
                continue;
            };
            wanted.swap_remove(position);
            let pts = time + i16::from_be_bytes([rel[0], rel[1]]) as i64;
            first = Some(first.map_or(pts, |f| f.min(pts)));
        }
        first
    }
    /// Handles one metadata element; only Info and Tracks are essential, the rest degrade silently.
    fn top_level(&mut self, at: u64, e: Element, meta: &mut Meta) -> Result<()> {
        meta.visited.push(at);
        if e.id != SEEK_HEAD {
            if meta.done.contains(&e.id) {
                return Ok(());
            }
            meta.done.push(e.id);
        }
        match e.id {
            SEEK_HEAD => {
                let Ok(data) = self.input.read(e.data, e.end - e.data) else {
                    return Ok(());
                };
                for (id, seek) in elements(&data).unwrap_or_default() {
                    if id != 0x4dbb || meta.seeks.len() >= 256 {
                        continue;
                    }
                    let mut target = None;
                    let mut position = None;
                    for (id, value) in elements(seek).unwrap_or_default() {
                        match id {
                            0x53ab => target = uint(value).ok(),
                            0x53ac => position = uint(value).ok(),
                            _ => (),
                        }
                    }
                    if let (Some(target), Some(position)) = (target, position)
                        && [SEEK_HEAD, INFO, TRACKS, ATTACHMENTS, CUES, CHAPTERS].contains(&target)
                    {
                        meta.seeks.push((target, position));
                    }
                }
            }
            INFO => {
                let data = self.input.read(e.data, e.end - e.data)?;
                for (id, value) in elements(&data)? {
                    match id {
                        0x2ad7b1 => self.scale = uint(value)?,
                        0x4489 => meta.duration_ticks = float(value).ok(),
                        _ => (),
                    }
                }
                if self.scale == 0 || self.scale > 1_000_000_000 {
                    return Err(invalid("invalid timecode scale"));
                }
            }
            TRACKS => {
                let data = self.input.read(e.data, e.end - e.data)?;
                for (id, entry) in elements(&data)? {
                    if id != 0xae || self.tracks.len() >= 256 {
                        continue;
                    }
                    // A track that cannot be read or decoded is dropped; the others still play.
                    let Ok(Some(mut track)) = parse_track(entry) else {
                        continue;
                    };
                    if track.number == 0 || self.tracks.iter().any(|t| t.number == track.number) {
                        continue;
                    }
                    track.info.index = self.tracks.len() as u32;
                    self.tracks.push(track);
                }
            }
            ATTACHMENTS => self.read_attachments(e),
            CHAPTERS => {
                if e.end - e.data <= MAX_ELEMENT
                    && let Ok(data) = self.input.read(e.data, e.end - e.data)
                {
                    self.chapters = read_chapters(&data);
                }
            }
            CUES => {
                if let Ok(data) = self.input.read(e.data, e.end - e.data) {
                    let _ = self.read_cues(&data);
                }
            }
            _ => (),
        }
        Ok(())
    }
    /// Reads each attached file on its own, so one oversized attachment cannot hide the fonts.
    fn read_attachments(&mut self, e: Element) {
        let mut total: usize = self.attachments.iter().map(|a| a.data.len()).sum();
        let mut at = e.data;
        while at < e.end {
            let Ok((file, truncated)) = header(&mut self.input, at, e.end) else {
                break;
            };
            if truncated || file.unknown {
                break;
            }
            at = file.end;
            let size = file.end - file.data;
            if file.id != 0x61a7 || size > MAX_ELEMENT || total + size as usize > MAX_ATTACHMENTS {
                continue;
            }
            let Ok(data) = self.input.read(file.data, size) else {
                continue;
            };
            let Ok(children) = elements(&data) else {
                continue;
            };
            let mut attachment = Attachment {
                name: String::new(),
                mime: String::new(),
                data: vec![],
            };
            for (id, value) in children {
                match id {
                    0x466e => attachment.name = text(value),
                    0x4660 => attachment.mime = text(value),
                    0x465c => attachment.data = value.to_vec(),
                    _ => (),
                }
            }
            total += attachment.data.len();
            self.attachments.push(attachment);
        }
    }
    fn read_cues(&mut self, data: &[u8]) -> Result<()> {
        for (id, point) in elements(data)? {
            if id != 0xbb {
                continue;
            }
            let mut time = None;
            let mut positions = vec![];
            for (id, value) in elements(point)? {
                match id {
                    0xb3 => time = Some(uint(value)? as i64),
                    0xb7 => {
                        let (mut track, mut position) = (0, None);
                        for (id, value) in elements(value)? {
                            match id {
                                0xf7 => track = uint(value)?,
                                0xf1 => position = Some(uint(value)?),
                                _ => (),
                            }
                        }
                        if let Some(position) = position {
                            positions.push((track, position));
                        }
                    }
                    _ => (),
                }
            }
            let Some(time) = time else { continue };
            for (track, position) in positions {
                if let Some(at) = self
                    .segment_start
                    .checked_add(position)
                    .filter(|&p| p < self.segment_end)
                {
                    self.cues.push((time, track, at));
                }
            }
        }
        Ok(())
    }
    fn block(
        &mut self,
        data: &[u8],
        time: i64,
        key: bool,
        duration: Option<u64>,
        additions: &[BlockAddition],
        discard_ns: Option<u64>,
    ) -> Result<()> {
        let mut at = 0;
        let (number, _) = vint(data, &mut at, false)?;
        if self.only_track.is_some_and(|selected| selected != number) {
            return Ok(());
        }
        let rel = i16::from_be_bytes(take(data, &mut at, 2)?.try_into().unwrap()) as i64;
        let flags = take(data, &mut at, 1)?[0];
        let sizes = lacing(data, &mut at, (flags >> 1) & 3)?;
        // Blocks of a dropped or undeclared track are skipped, not fatal.
        let Some(track) = self.tracks.iter_mut().find(|t| t.number == number) else {
            return Ok(());
        };
        let base = time
            .checked_add(rel)
            .ok_or_else(|| invalid("timestamp overflow"))?;
        let delay = track.delay_ticks(self.scale);
        let count = sizes.len() as i128;
        let block_duration = duration.map(|d| d as i128).or_else(|| {
            (track.default_ns > 0).then(|| track.default_ns as i128 * count / self.scale as i128)
        });
        // Without any duration, later laces are timed by the frame lengths their own headers declare.
        let mut running = Some(0i64);
        for (lace, size) in sizes.into_iter().enumerate() {
            let payload = take(data, &mut at, size)?;
            let mut bytes = decode(&track.encodings, payload)?;
            if track.codec_id.starts_with("A_WAVPACK4")
                && let Some(blocks) = wavpack_blocks(&bytes, &track.info.extradata)
            {
                bytes = blocks;
            }
            let lace = lace as i128;
            let (offset, explicit) = match block_duration {
                Some(d) => {
                    let start = d * lace / count;
                    (Some(start), Some(d * (lace + 1) / count - start))
                }
                None => (running.map(i128::from), None),
            };
            let explicit = explicit
                .map(i64::try_from)
                .transpose()
                .map_err(|_| invalid("lace duration overflow"))?;
            let duration = explicit.or_else(|| packet_duration(track, &bytes, self.scale));
            if block_duration.is_none() {
                running = running.zip(duration).and_then(|(o, d)| o.checked_add(d));
            }
            let pts = offset
                .map(|o| i64::try_from(base as i128 + o - delay as i128))
                .transpose()
                .map_err(|_| invalid("timestamp overflow"))?;
            let dts = match pts {
                Some(pts) if track.info.kind == StreamKind::Video && track.reorder > 0 => {
                    track.pts.push(pts);
                    track.pts.sort_unstable();
                    (track.pts.len() > track.reorder).then(|| track.pts.remove(0))
                }
                pts => pts,
            };
            self.pending.push_back(Queued {
                packet: Packet {
                    stream: track.info.index,
                    pts,
                    dts,
                    duration,
                    keyframe: key || flags & 0x80 != 0,
                    data: bytes,
                },
                additions: additions.to_vec(),
                // A block with laces is one packet per lace; the padding trims its last frame.
                discard_ns: (lace + 1 == count).then_some(discard_ns).flatten(),
            });
        }
        Ok(())
    }
    /// Moves to the next plausible cluster at or after `from`; past the last one, the stream ends.
    fn resync(&mut self, from: u64) {
        self.cluster = None;
        let mut at = from;
        while at + 4 <= self.input.len {
            let n = (self.input.len - at).min(1 << 16);
            let Ok(chunk) = self.input.read(at, n) else {
                break;
            };
            for i in 0..chunk.len().saturating_sub(3) {
                if chunk[i..i + 4] == [0x1f, 0x43, 0xb6, 0x75]
                    && self.plausible_cluster(at + i as u64)
                {
                    self.top = at + i as u64;
                    return;
                }
            }
            if n < 4 {
                break;
            }
            at += n - 3;
        }
        self.top = self.input.len;
    }
    /// Muxers write the cluster Timestamp first; requiring it filters out ID bytes inside payloads.
    fn plausible_cluster(&mut self, at: u64) -> bool {
        let len = self.input.len;
        matches!(header(&mut self.input, at, len), Ok((e, _)) if e.id == CLUSTER
            && matches!(header(&mut self.input, e.data, e.end), Ok((c, false)) if c.id == TIMESTAMP))
    }
    fn is_cluster(&mut self, at: u64) -> bool {
        matches!(header(&mut self.input, at, self.segment_end), Ok((e, _)) if e.id == CLUSTER)
    }
    /// Cluster list for files without Cues; the walk happens once, at the first seek that needs it.
    fn index(&mut self) -> &[(i64, u64)] {
        if self.index.is_none() {
            let mut list = vec![];
            let mut at = self.first_cluster;
            while at < self.segment_end && list.len() < 1_000_000 {
                let Ok((e, _)) = header(&mut self.input, at, self.segment_end) else {
                    break;
                };
                if e.id != CLUSTER {
                    if e.unknown || e.end <= at {
                        break;
                    }
                    at = e.end;
                    continue;
                }
                let (mut time, mut end, mut child) = (0, e.end, e.data);
                while child < e.end {
                    let Ok((c, _)) = header(&mut self.input, child, e.end) else {
                        break;
                    };
                    if LEVEL1.contains(&c.id) {
                        end = child;
                        break;
                    }
                    if c.id == TIMESTAMP {
                        time = self
                            .input
                            .read(c.data, c.end - c.data)
                            .ok()
                            .and_then(|v| uint(&v).ok())
                            .unwrap_or(0) as i64;
                        if !e.unknown {
                            break;
                        }
                    }
                    if c.unknown {
                        break;
                    }
                    child = c.end;
                }
                list.push((time, at));
                if end <= at {
                    break;
                }
                at = end;
            }
            self.index = Some(list);
        }
        self.index.as_deref().unwrap_or_default()
    }
}
#[derive(Default)]
struct Meta {
    seeks: Vec<(u64, u64)>,
    visited: Vec<u64>,
    done: Vec<u64>,
    duration_ticks: Option<f64>,
}
impl Demuxer for MkvDemuxer {
    fn video_metadata(&self, stream: u32) -> Option<rpv_core::video_metadata::FrameMetadata> {
        self.tracks
            .iter()
            .find(|t| t.info.index == stream)?
            .video_metadata
    }
    fn display_shape(&self, stream: u32) -> Option<[u32; 2]> {
        self.tracks
            .iter()
            .find(|t| t.info.index == stream)?
            .display_shape
    }
    fn dolby_vision_profile(&self, stream: u32) -> Option<u8> {
        self.tracks
            .iter()
            .find(|t| t.info.index == stream)?
            .dolby_vision_profile
    }
    fn audio_coding(&self, stream: u32) -> AudioCoding {
        self.tracks
            .iter()
            .find(|track| track.info.index == stream)
            .map(|track| track.audio_coding)
            .unwrap_or_default()
    }
    fn audio_trim(&self, stream: u32) -> Option<rpv_core::AudioTrim> {
        let track = self
            .tracks
            .iter()
            .find(|track| track.info.index == stream)?;
        // OpusHead already carries pre-skip. Other codecs need CodecDelay
        // forwarded separately from the timestamp offset applied by the demuxer.
        if track.info.kind != StreamKind::Audio
            || track.info.codec == Codec::Opus
            || track.delay_ns == 0
        {
            return None;
        }
        let samples = (u128::from(track.delay_ns) * u128::from(track.info.sample_rate)
            + 500_000_000)
            / 1_000_000_000;
        Some(rpv_core::AudioTrim {
            start: samples.min(u128::from(u64::MAX)) as u64,
            end: None,
        })
    }

    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
    fn chapters(&self) -> &[Chapter] {
        &self.chapters
    }
    fn duration(&self) -> Option<Duration> {
        self.duration
    }
    fn start_time(&self) -> Option<Duration> {
        self.start
            .map(|ticks| Duration::from_nanos((ticks as u64).saturating_mul(self.scale)))
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(queued) = self.pending.pop_front() {
                let packet = queued.packet;
                if self.need_key && Some(packet.stream) == self.seek_stream {
                    if !packet.keyframe {
                        continue;
                    }
                    self.need_key = false;
                }
                self.last_additions = queued.additions;
                self.last_discard_ns = queued.discard_ns;
                return Ok(Some(packet));
            }
            let Some(mut cluster) = self.cluster else {
                if self.top >= self.segment_end {
                    self.last_additions.clear();
                    self.last_discard_ns = None;
                    return Ok(None);
                }
                match header(&mut self.input, self.top, self.segment_end) {
                    Ok((e, _)) if e.id == CLUSTER => {
                        self.cluster = Some(Cluster {
                            end: e.end,
                            time: 0,
                        });
                        self.cursor = e.data;
                        self.top = e.end;
                    }
                    Ok((e, _)) if !e.unknown => self.top = e.end,
                    Ok((e, _)) => self.resync(e.data),
                    Err(_) => self.resync(self.top + 1),
                }
                continue;
            };
            if self.cursor >= cluster.end {
                self.cluster = None;
                continue;
            }
            let at = self.cursor;
            let (e, truncated) = match header(&mut self.input, at, cluster.end) {
                Ok(h) => h,
                Err(_) => {
                    self.resync(at + 1);
                    continue;
                }
            };
            if LEVEL1.contains(&e.id) {
                // An unknown-size cluster ends where the next top-level element starts.
                self.cluster = None;
                self.top = at;
                continue;
            }
            if truncated || e.unknown {
                self.resync(e.data);
                continue;
            }
            self.cursor = e.end;
            if self.only_track.is_some() && matches!(e.id, 0xa3 | 0xa0) && !self.selected_block(e) {
                continue;
            }
            let Ok(data) = self.input.read(e.data, e.end - e.data) else {
                self.resync(e.data);
                continue;
            };
            // A malformed block loses only itself: the cursor is already past it.
            match e.id {
                TIMESTAMP => {
                    if let Ok(time) = uint(&data) {
                        cluster.time = time as i64;
                        if self.scan_until.is_some_and(|until| cluster.time > until) {
                            self.cluster = Some(cluster);
                            self.cursor = at;
                            self.last_additions.clear();
                            self.last_discard_ns = None;
                            return Ok(None);
                        }
                        self.cluster = Some(cluster);
                    }
                }
                0xa3 => {
                    let _ = self.block(&data, cluster.time, false, None, &[], None);
                }
                0xa0 => {
                    let Ok(children) = elements(&data) else {
                        continue;
                    };
                    let key = !children.iter().any(|(id, _)| *id == 0xfb);
                    let duration = children
                        .iter()
                        .find(|(id, _)| *id == 0x9b)
                        .and_then(|(_, v)| uint(v).ok());
                    // DiscardPadding is a signed nanosecond count at the end of the block.
                    let discard_ns = children
                        .iter()
                        .find(|(id, _)| *id == 0x75a2)
                        .and_then(|(_, v)| signed(v))
                        .filter(|&ns| ns > 0)
                        .map(|ns| ns as u64);
                    if let Some((_, block)) = children.iter().find(|(id, _)| *id == 0xa1) {
                        let additions = parse_additions(&children);
                        let _ =
                            self.block(block, cluster.time, key, duration, &additions, discard_ns);
                    }
                }
                _ => (),
            }
        }
    }
    fn packet_discard_padding(&self) -> Option<u64> {
        self.last_discard_ns
    }
    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let ticks = (to.as_nanos() / self.scale as u128).min(i64::MAX as u128) as i64;
        let cue = self
            .cues
            .iter()
            .rev()
            .find(|c| c.0 <= ticks)
            .or(self.cues.first())
            .map(|c| c.2);
        let (target, need_key) = match cue {
            Some(at) if self.is_cluster(at) => (at, false),
            _ => {
                let first = self.first_cluster;
                let index = self.index();
                let at = index
                    .iter()
                    .rev()
                    .find(|c| c.0 <= ticks)
                    .or(index.first())
                    .map_or(first, |c| c.1);
                (at, true)
            }
        };
        self.top = target;
        self.cluster = None;
        self.pending.clear();
        self.last_additions.clear();
        self.last_discard_ns = None;
        self.need_key = need_key && self.seek_stream.is_some();
        for track in &mut self.tracks {
            track.pts.clear();
        }
        Ok(())
    }
}
/// Reads an EBML signed integer (two's complement in its declared width).
/// Chapters of the edition marked default, else the first edition: the top-level atoms that are
/// neither hidden nor disabled, named by the first string of their first `ChapterDisplay`.
/// Times are nanoseconds on the segment clock, whatever the `TimestampScale`.
fn read_chapters(data: &[u8]) -> Vec<Chapter> {
    let editions: Vec<&[u8]> = elements(data)
        .unwrap_or_default()
        .into_iter()
        .filter(|(id, _)| *id == 0x45b9)
        .map(|(_, body)| body)
        .collect();
    let flag = |body: &[u8], wanted: u64| {
        elements(body)
            .unwrap_or_default()
            .iter()
            .find(|(id, _)| *id == wanted)
            .and_then(|(_, value)| uint(value).ok())
    };
    let Some(edition) = editions
        .iter()
        .find(|e| flag(e, 0x45db) == Some(1))
        .or(editions.first())
    else {
        return vec![];
    };
    let mut chapters = Vec::new();
    for (id, atom) in elements(edition).unwrap_or_default() {
        if id != 0xb6 || chapters.len() >= 4096 {
            continue;
        }
        let (mut start, mut end, mut name) = (None, None, None);
        let (mut hidden, mut enabled) = (false, true);
        for (id, value) in elements(atom).unwrap_or_default() {
            match id {
                0x91 => start = uint(value).ok(),
                0x92 => end = uint(value).ok(),
                0x98 => hidden = uint(value).is_ok_and(|v| v != 0),
                0x4598 => enabled = uint(value).map_or(true, |v| v != 0),
                0x80 if name.is_none() => {
                    name = elements(value)
                        .unwrap_or_default()
                        .iter()
                        .find(|(id, _)| *id == 0x85)
                        .map(|(_, s)| text(s));
                }
                _ => (),
            }
        }
        let Some(start) = start.filter(|_| !hidden && enabled) else {
            continue;
        };
        chapters.push(Chapter {
            start: Duration::from_nanos(start),
            end: end.filter(|&e| e > start).map(Duration::from_nanos),
            name: name.unwrap_or_default(),
        });
    }
    chapters.sort_by_key(|c| c.start);
    chapters
}

fn signed(data: &[u8]) -> Option<i64> {
    if data.is_empty() || data.len() > 8 {
        return None;
    }
    let mut value = if data[0] & 0x80 != 0 { -1i64 } else { 0 };
    for &byte in data {
        value = (value << 8) | i64::from(byte);
    }
    Some(value)
}

/// Collects the `BlockMore` payloads of one `BlockGroup`; broken additions cost only themselves.
fn parse_additions(children: &[(u64, &[u8])]) -> Vec<BlockAddition> {
    let mut additions = vec![];
    let mut total = 0usize;
    for (id, data) in children {
        if *id != 0x75a1 {
            continue;
        }
        let Ok(more) = elements(data) else {
            continue;
        };
        for (id, body) in more {
            if id != 0xa6 {
                continue;
            }
            let Ok(fields) = elements(body) else {
                continue;
            };
            let mut addition = BlockAddition {
                id: 1,
                data: vec![],
            };
            for (id, value) in fields {
                match id {
                    0xee => addition.id = uint(value).unwrap_or(1),
                    0xa5 => addition.data = value.to_vec(),
                    _ => (),
                }
            }
            if addition.data.is_empty() {
                continue;
            }
            total = total.saturating_add(addition.data.len());
            if total > MAX_ADDITIONS {
                return additions;
            }
            additions.push(addition);
        }
    }
    additions
}
fn parse_track(entry: &[u8]) -> Result<Option<Track>> {
    let mut video_metadata = None;
    let mut dolby_vision_profile = None;
    // DisplayWidth, DisplayHeight, DisplayUnit (0 pixels, 1 cm, 2 inches, 3 aspect ratio, 4 unknown).
    let (mut display_w, mut display_h, mut display_unit) = (0, 0, 0);
    let mut info = StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec: Codec::Other(String::new()),
        time_base: Rational { num: 1, den: 1000 },
        language: Some("eng".into()),
        title: None,
        default: true,
        forced: false,
        extradata: vec![],
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    };
    let (mut number, mut kind, mut default_ns, mut delay_ns) = (0, 0, 0, 0);
    let mut seek_pre_roll_ns = 0;
    // Matroska defaults: 8 kHz, one channel.
    let (mut codec_id, mut rate, mut output_rate, mut bit_depth) = (String::new(), 8000.0, None, 0);
    let mut encodings = vec![];
    for (id, value) in elements(entry)? {
        match id {
            0xd7 => number = uint(value)?,
            0x83 => kind = uint(value)?,
            0x86 => codec_id = text(value),
            0x63a2 => info.extradata = value.to_vec(),
            0x23e383 => default_ns = uint(value)?,
            0x56aa => delay_ns = uint(value)?,
            0x56bb => seek_pre_roll_ns = uint(value)?,
            0x22b59c | 0x22b59d => {
                let language = text(value);
                info.language = (language != "und").then_some(language);
            }
            0x536e => info.title = Some(text(value)),
            0x88 => info.default = uint(value)? != 0,
            0x55aa => info.forced = uint(value)? != 0,
            0xe0 => {
                for (id, value) in elements(value)? {
                    match id {
                        0xb0 => {
                            info.width = u32::try_from(uint(value)?)
                                .map_err(|_| invalid("width overflow"))?
                        }
                        0x55b0 => video_metadata = Some(color::parse(value)?),
                        0xba => {
                            info.height = u32::try_from(uint(value)?)
                                .map_err(|_| invalid("height overflow"))?
                        }
                        // A malformed shape falls back to square pixels, not a lost track.
                        0x54b0 => display_w = uint(value).unwrap_or(0),
                        0x54ba => display_h = uint(value).unwrap_or(0),
                        0x54b2 => display_unit = uint(value).unwrap_or(4),
                        _ => (),
                    }
                }
            }
            0xe1 => {
                for (id, value) in elements(value)? {
                    match id {
                        0xb5 => rate = float(value)?,
                        0x78b5 => output_rate = Some(float(value)?),
                        0x9f => {
                            info.channels = u16::try_from(uint(value)?)
                                .map_err(|_| invalid("channel count overflow"))?
                        }
                        0x6264 => bit_depth = uint(value)?,
                        _ => (),
                    }
                }
            }
            0x41e4 => {
                // BlockAdditionMapping: detect Dolby Vision configuration record (`dvcC`/`dvvC`/`dvwC`).
                let (mut add_type, mut extra) = (0u64, &[][..]);
                for (id, value) in elements(value)? {
                    match id {
                        0x41e7 => add_type = uint(value).unwrap_or(0),
                        0x41ed => extra = value,
                        _ => (),
                    }
                }
                if matches!(add_type, 0x6476_6343 | 0x6476_7643 | 0x6476_7743)
                    && extra.len() >= 4
                {
                    dolby_vision_profile = Some((extra[2] >> 1) & 0x7f);
                }
            }
            0x6d80 => {
                for (id, encoding) in elements(value)? {
                    if id != 0x6240 {
                        continue;
                    }
                    let (mut order, mut scope, mut encoding_type, mut algorithm, mut settings) =
                        (0, 1, 0, 0, vec![]);
                    for (id, value) in elements(encoding)? {
                        match id {
                            0x5031 => order = uint(value)?,
                            0x5032 => scope = uint(value)?,
                            0x5033 => encoding_type = uint(value)?,
                            0x5035 => encoding_type = 1,
                            0x5034 => {
                                for (id, value) in elements(value)? {
                                    match id {
                                        0x4254 => algorithm = uint(value)?,
                                        0x4255 => settings = value.to_vec(),
                                        _ => (),
                                    }
                                }
                            }
                            _ => (),
                        }
                    }
                    // Encrypted frames, bzlib and LZO cannot be decoded here: drop just this track.
                    let encoding = match (encoding_type, algorithm) {
                        (0, 0) => Encoding::Zlib,
                        (0, 3) => Encoding::Strip(settings),
                        _ => return Ok(None),
                    };
                    encodings.push((order, scope, encoding));
                }
            }
            _ => (),
        }
    }
    info.kind = match kind {
        1 => StreamKind::Video,
        2 => StreamKind::Audio,
        17 => StreamKind::Subtitle,
        _ => return Ok(None),
    };
    // The highest ContentEncodingOrder was applied last, so it is undone first.
    encodings.sort_by_key(|e| std::cmp::Reverse(e.0));
    for (_, scope, encoding) in &encodings {
        if scope & 2 != 0 {
            info.extradata = decode(std::slice::from_ref(encoding), &info.extradata)?;
        }
    }
    let encodings = encodings
        .into_iter()
        .filter(|e| e.1 & 1 != 0)
        .map(|e| e.2)
        .collect();
    let mut core_rate = 0;
    if info.kind == StreamKind::Audio {
        if !(1.0..=768000.0).contains(&rate) {
            return Ok(None);
        }
        core_rate = rate as u32;
        // Matches FFmpeg: the stream reports the output rate, which SBR doubles.
        info.sample_rate = output_rate
            .filter(|r| (1.0..=768000.0).contains(r))
            .map_or(core_rate, |r| r as u32);
        info.channels = info.channels.max(1);
    }
    let audio_coding =
        if info.kind == StreamKind::Audio && codec_id == "A_MS/ACM" && info.extradata.len() >= 14 {
            AudioCoding {
                block_align: u32::from(u16::from_le_bytes(
                    info.extradata[12..14].try_into().unwrap(),
                )),
                bit_rate: u64::from(u32::from_le_bytes(
                    info.extradata[8..12].try_into().unwrap(),
                )) * 8,
                // FFmpeg reads WAVEFORMATEX `wBitsPerSample`, or assumes 8 without it.
                bits_per_sample: info
                    .extradata
                    .get(14..16)
                    .map_or(8, |b| u32::from(u16::from_le_bytes([b[0], b[1]]))),
            }
        } else {
            AudioCoding::default()
        };
    let (codec, extradata) = codec::resolve(
        &codec_id,
        &info.extradata,
        core_rate,
        info.sample_rate,
        info.channels,
        bit_depth,
    );
    info.codec = codec;
    if let Some(extradata) = extradata {
        info.extradata = extradata;
    }
    // Only the ratio counts, whatever the unit, except an unknown one.
    let display_shape = match (u32::try_from(display_w), u32::try_from(display_h)) {
        (Ok(w), Ok(h)) if info.kind == StreamKind::Video && display_unit != 4 && w > 0 && h > 0 => {
            Some([w, h])
        }
        _ => None,
    };
    Ok(Some(Track {
        video_metadata,
        dolby_vision_profile,
        display_shape,
        codec_id,
        audio_coding,
        number,
        info,
        default_ns,
        delay_ns,
        seek_pre_roll_ns,
        core_rate,
        reorder: 0,
        pts: vec![],
        encodings,
    }))
}
fn decode(encodings: &[Encoding], payload: &[u8]) -> Result<Vec<u8>> {
    let mut data = payload.to_vec();
    for encoding in encodings {
        data = match encoding {
            Encoding::Strip(prefix) => [prefix.as_slice(), &data].concat(),
            Encoding::Zlib => {
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data, MAX_INFLATED)
                    .map_err(|_| invalid("corrupt zlib frame"))?
            }
        };
    }
    Ok(data)
}
/// Rebuilds the complete WavPack blocks of one frame from Matroska's stripped form, as
/// FFmpeg's reader does: the sample count once, then per block its flags, checksum and, when
/// the frame holds several blocks, their size. Malformed frames are left for the decoder to
/// reject.
fn wavpack_blocks(data: &[u8], extradata: &[u8]) -> Option<Vec<u8>> {
    let version = extradata.get(..2)?;
    let le32 = |data: &[u8]| u32::from_le_bytes(data[..4].try_into().unwrap());
    let samples = data.get(..4)?;
    if data.len() < 12 {
        return None;
    }
    let mut rest = &data[4..];
    let mut out = Vec::with_capacity(data.len() + 64);
    while rest.len() >= 8 {
        let (flags, crc) = (&rest[..4], &rest[4..8]);
        rest = &rest[8..];
        let size = if le32(flags) & 0x1800 != 0x1800 {
            let size = le32(rest.get(..4)?) as usize;
            rest = &rest[4..];
            size
        } else {
            rest.len()
        };
        let body = rest.get(..size)?;
        out.extend_from_slice(b"wvpk");
        out.extend_from_slice(&(size as u32 + 24).to_le_bytes());
        out.extend_from_slice(version);
        out.extend_from_slice(&[0; 10]);
        out.extend_from_slice(samples);
        out.extend_from_slice(flags);
        out.extend_from_slice(crc);
        out.extend_from_slice(body);
        rest = &rest[size..];
    }
    Some(out)
}
fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}
fn lacing(data: &[u8], at: &mut usize, mode: u8) -> Result<Vec<usize>> {
    if mode == 0 {
        return Ok(vec![data.len() - *at]);
    }
    let count = take(data, at, 1)?[0] as usize + 1;
    let mut sizes = Vec::with_capacity(count);
    if mode == 2 {
        let remaining = data.len() - *at;
        if !remaining.is_multiple_of(count) {
            return Err(invalid("uneven fixed lacing"));
        }
        return Ok(vec![remaining / count; count]);
    }
    if count == 1 {
        return Ok(vec![data.len() - *at]);
    }
    if mode == 1 {
        for _ in 0..count - 1 {
            let mut size = 0usize;
            loop {
                let b = take(data, at, 1)?[0];
                size = size
                    .checked_add(b as usize)
                    .ok_or_else(|| invalid("lace overflow"))?;
                if b != 255 {
                    break;
                }
            }
            sizes.push(size);
        }
    } else {
        let (size, _) = vint(data, at, false)?;
        let mut previous = i64::try_from(size).map_err(|_| invalid("lace overflow"))?;
        sizes.push(previous as usize);
        for _ in 1..count - 1 {
            let (delta, len) = vint(data, at, false)?;
            let bias = (1i64 << (7 * len - 1)) - 1;
            previous = previous
                .checked_add(delta as i64 - bias)
                .filter(|&s| s >= 0)
                .ok_or_else(|| invalid("negative EBML lace"))?;
            sizes.push(previous as usize);
        }
    }
    let sum = sizes
        .iter()
        .try_fold(0usize, |a, &b| a.checked_add(b))
        .ok_or_else(|| invalid("lace overflow"))?;
    sizes.push(
        (data.len() - *at)
            .checked_sub(sum)
            .ok_or_else(|| invalid("laces exceed block"))?,
    );
    Ok(sizes)
}
fn packet_duration(track: &Track, data: &[u8], scale: u64) -> Option<i64> {
    if track.default_ns > 0 {
        return Some((track.default_ns / scale) as i64);
    }
    let (samples, rate) = match track.info.codec {
        Codec::Aac => (1024, track.core_rate),
        Codec::Ac3 | Codec::Eac3 => (1536, track.info.sample_rate),
        Codec::Mp2 => (1152, track.info.sample_rate),
        Codec::Mp3 => {
            // MPEG-1 Layer III frames hold 1152 samples; MPEG-2 and 2.5 hold 576.
            let version = (*data.get(1)? >> 3) & 3;
            (
                if version == 3 { 1152 } else { 576 },
                track.info.sample_rate,
            )
        }
        Codec::Opus => {
            let toc = *data.first()?;
            let config = toc >> 3;
            let per = if config >= 16 {
                120 << (config & 3)
            } else if config >= 12 {
                480 << (config & 1)
            } else {
                [480, 960, 1920, 2880][(config & 3) as usize]
            };
            let count = match toc & 3 {
                0 => 1,
                1 | 2 => 2,
                _ => (*data.get(1)? & 63) as u64,
            };
            (per * count, 48000)
        }
        Codec::Flac => {
            let code = *data.get(2)? >> 4;
            let samples = match code {
                1 => 192,
                2..=5 => 576 << (code - 2),
                8..=15 => 256 << (code - 8),
                6 | 7 => {
                    let first = *data.get(4)?;
                    let len = if first < 128 {
                        1
                    } else {
                        first.leading_ones() as usize
                    };
                    let p = 4 + len;
                    if code == 6 {
                        *data.get(p)? as u64 + 1
                    } else {
                        u16::from_be_bytes(data.get(p..p + 2)?.try_into().ok()?) as u64 + 1
                    }
                }
                _ => return None,
            };
            (samples, track.info.sample_rate)
        }
        _ => return None,
    };
    (rate > 0).then(|| (samples * 1_000_000_000 / rate as u64 / scale) as i64)
}
