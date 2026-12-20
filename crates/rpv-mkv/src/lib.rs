//! Native Matroska/EBML demuxer with bounded streaming reads.
//!
//! Damaged input degrades instead of failing: a cut-off file plays up to the cut, a track with an
//! unsupported feature is dropped alone, and a corrupt block is skipped or resynchronised past.
use rpv_core::{container::*, *};
use std::{collections::VecDeque, path::Path, time::Duration};
mod codec;
mod color;
pub mod linked;
mod reorder;
pub use linked::LinkedMkvDemuxer;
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
#[derive(Clone, Copy, Debug)]
struct Cue {
    time: i64,
    track: u64,
    cluster_pos: u64,
    relative_pos: Option<u64>,
    block_number: Option<u64>,
}
/// One enabled chapter atom from an ordered Matroska edition (`EditionFlagOrdered = 1`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OrderedChapter {
    pub start_ns: u64,
    pub end_ns: Option<u64>,
    pub name: String,
    pub segment_uid: Option<[u8; 16]>,
    pub hidden: bool,
}
pub struct MkvDemuxer {
    input: Input,
    tracks: Vec<Track>,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    chapters: Vec<Chapter>,
    segment_uid: Option<[u8; 16]>,
    prev_uid: Option<[u8; 16]>,
    next_uid: Option<[u8; 16]>,
    ordered_chapters: Option<Vec<OrderedChapter>>,
    segment_start: u64,
    segment_end: u64,
    first_cluster: u64,
    /// Cues filtered to the seek track, sorted by timestamp.
    cues: Vec<Cue>,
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
    block_scratch: Vec<u8>,
    /// After a seek without Cues: drop seek-stream packets until its next keyframe.
    need_key: bool,
    only_track: Option<u64>,
    scan_until: Option<i64>,
    scan_until_byte: Option<u64>,
    cancel: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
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
        Self::parse_inner(Input::open(path)?, false)
    }
    /// Lightweight open for subtitle-only scans: skips attachments, chapters, and tail
    /// duration probes while preserving tracks, Cues, and `start_time`.
    pub fn open_subtitle_only(path: &Path) -> Result<Self> {
        Self::parse_inner(Input::open(path)?, true)
    }
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::parse_inner(Input::memory(bytes), false)
    }
    /// Current byte offset where the next unread cluster or block starts.
    pub fn byte_position(&self) -> u64 {
        self.cluster.map_or(self.top, |_| self.cursor)
    }
    /// Byte offset of the segment's first cluster (or `segment_end` when none exist).
    pub fn first_cluster_pos(&self) -> u64 {
        self.first_cluster
    }
    /// Whether this Matroska container has parsed seek `Cues`.
    pub fn has_cues(&self) -> bool {
        !self.cues.is_empty()
    }
    /// Rewinds a subtitle-only scan; other blocks are skipped before reading their payloads.
    pub fn subtitle_only(&mut self, index: u32, through: Duration) -> Result<()> {
        self.subtitle_only_from(index, Duration::ZERO, through)
    }
    /// Positions a subtitle-only scan near `from` (via Matroska Cues when present) and stops past
    /// `through`; other blocks are skipped before reading their payloads.
    pub fn subtitle_only_from(
        &mut self,
        index: u32,
        from: Duration,
        through: Duration,
    ) -> Result<()> {
        let track = self
            .tracks
            .iter()
            .find(|t| t.info.index == index && t.info.kind == StreamKind::Subtitle)
            .ok_or_else(|| invalid("subtitle scan stream index"))?;
        self.only_track = Some(track.number);
        self.scan_until_byte = None;
        self.subtitle_until(through);
        let from_ticks = (from.as_nanos() / self.scale as u128).min(i64::MAX as u128) as i64;
        let cue_pos = if from_ticks > 0 {
            let idx = self.cues.partition_point(|c| c.time <= from_ticks);
            (idx > 0).then(|| self.cues[idx - 1].cluster_pos)
        } else {
            None
        };
        let start_pos = match cue_pos {
            Some(pos) if self.is_cluster(pos) => pos,
            _ => self.first_cluster,
        };
        self.top = start_pos;
        self.cluster = None;
        self.cursor = 0;
        self.pending.clear();
        self.need_key = false;
        self.last_additions.clear();
        self.last_discard_ns = None;
        Ok(())
    }
    /// Positions a subtitle-only scan near `from` (via Matroska Cues when present) and stops
    /// strictly before byte offset `max_byte`; never reads any cluster or block at or past
    /// `max_byte`.
    pub fn subtitle_only_until_byte(
        &mut self,
        index: u32,
        from: Duration,
        max_byte: u64,
    ) -> Result<()> {
        let track = self
            .tracks
            .iter()
            .find(|t| t.info.index == index && t.info.kind == StreamKind::Subtitle)
            .ok_or_else(|| invalid("subtitle scan stream index"))?;
        self.only_track = Some(track.number);
        self.scan_until = None;
        self.scan_until_byte = Some(max_byte);
        let from_ticks = (from.as_nanos() / self.scale as u128).min(i64::MAX as u128) as i64;
        let cue_pos = if from_ticks > 0 {
            let idx = self.cues.partition_point(|c| c.time <= from_ticks);
            self.cues[..idx]
                .iter()
                .rev()
                .find(|c| c.cluster_pos <= max_byte)
                .map(|c| c.cluster_pos)
        } else {
            None
        };
        let start_pos = match cue_pos {
            Some(pos) if self.is_cluster(pos) => pos,
            _ => self.first_cluster,
        };
        self.top = start_pos;
        self.cluster = None;
        self.cursor = 0;
        self.pending.clear();
        self.need_key = false;
        self.last_additions.clear();
        self.last_discard_ns = None;
        Ok(())
    }
    /// Aborts a long `only_track` scan cleanly when `cancel` advances past `epoch`.
    pub fn set_cancel(&mut self, cancel: std::sync::Arc<std::sync::atomic::AtomicU64>, epoch: u64) {
        self.cancel = Some((cancel, epoch));
    }
    /// Clears any active cancellation token before reusing the demuxer for a later pass.
    pub fn clear_cancel(&mut self) {
        self.cancel = None;
    }
    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|(c, epoch)| c.load(std::sync::atomic::Ordering::Acquire) != *epoch)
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
    pub(crate) fn segment_uid(&self) -> Option<[u8; 16]> {
        self.segment_uid
    }
    pub(crate) fn prev_uid(&self) -> Option<[u8; 16]> {
        self.prev_uid
    }
    pub(crate) fn next_uid(&self) -> Option<[u8; 16]> {
        self.next_uid
    }
    pub(crate) fn ordered_chapters(&self) -> Option<&[OrderedChapter]> {
        self.ordered_chapters.as_deref()
    }
    /// Probes only EBML header + Segment Info to read `SegmentUID`, `PrevUID`, and `NextUID`
    /// without parsing tracks, attachments, cues, or clusters.
    pub(crate) fn probe_segment_ids(path: &Path) -> Result<SegmentUids> {
        let mut input = Input::open(path)?;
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
        let mut seek_info: Vec<u64> = Vec::new();
        let mut pos = segment.data;
        while pos < segment.end {
            let Ok((e, truncated)) = header(&mut input, pos, segment.end) else {
                break;
            };
            if e.id == CLUSTER || truncated || e.unknown {
                break;
            }
            if e.id == INFO {
                let data = input.read(e.data, e.end - e.data)?;
                return parse_info_uids(&data);
            }
            if e.id == SEEK_HEAD
                && let Ok(data) = input.read(e.data, e.end - e.data)
            {
                for (id, seek) in elements(&data).unwrap_or_default() {
                    if id != 0x4dbb || seek_info.len() >= 16 {
                        continue;
                    }
                    let (mut target, mut off) = (None, None);
                    for (id, v) in elements(seek).unwrap_or_default() {
                        match id {
                            0x53ab => target = uint(v).ok(),
                            0x53ac => off = uint(v).ok(),
                            _ => (),
                        }
                    }
                    if target == Some(INFO)
                        && let Some(off) = off
                        && let Some(abs) =
                            segment.data.checked_add(off).filter(|&p| p < segment.end)
                    {
                        seek_info.push(abs);
                    }
                }
            }
            pos = e.end;
        }
        for info_at in seek_info {
            if let Ok((e, false)) = header(&mut input, info_at, segment.end)
                && e.id == INFO
                && !e.unknown
                && let Ok(data) = input.read(e.data, e.end - e.data)
            {
                return parse_info_uids(&data);
            }
        }
        Ok((None, None, None))
    }
    fn parse_inner(mut input: Input, skip_attachments: bool) -> Result<Self> {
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
            segment_uid: None,
            prev_uid: None,
            next_uid: None,
            ordered_chapters: None,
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
            block_scratch: Vec::new(),
            need_key: false,
            only_track: None,
            scan_until: None,
            scan_until_byte: None,
            cancel: None,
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
            this.top_level(at, e, &mut meta, skip_attachments)?;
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
                this.top_level(at, e, &mut meta, skip_attachments)?;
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
            if this.cues.iter().any(|c| c.track == number) {
                this.cues.retain(|c| c.track == number);
            }
        }
        this.cues.sort_unstable_by_key(|c| c.time);
        this.top = this.first_cluster;
        this.start = this.first_ticks().filter(|&ticks| ticks > 0);
        if !skip_attachments
            && let (Some(start), Some(duration)) = (this.start_time(), this.duration)
            && this.duration_is_end_time(duration, start)
        {
            this.duration = Some(duration.saturating_sub(start));
        }
        Ok(this)
    }
    /// Muxers disagree on `Duration` when the clock does not start at zero: FFmpeg writes
    /// the end time, mkvmerge (`--split ... --link`, `--sync`) the length. Measure the actual
    /// last cluster's end timestamp and compare `duration` against `end` vs `end - start`.
    fn duration_is_end_time(&mut self, duration: Duration, start: Duration) -> bool {
        let Some(last_ticks) = self.last_cluster_end_ticks() else {
            return false;
        };
        if last_ticks <= 0 {
            return false;
        }
        let end_ns = (last_ticks as u128).saturating_mul(self.scale as u128);
        let start_ns = start.as_nanos();
        if end_ns < start_ns {
            return false;
        }
        let length_ns = end_ns - start_ns;
        let dur_ns = duration.as_nanos();
        dur_ns.abs_diff(end_ns) < dur_ns.abs_diff(length_ns)
    }
    /// Finds the last cluster in the segment (starting from the last valid cue, else a bounded
    /// tail/cluster scan) and returns the greatest block end timestamp in ticks.
    fn last_cluster_end_ticks(&mut self) -> Option<i64> {
        let mut last_cluster = None;
        for i in (0..self.cues.len()).rev() {
            let pos = self.cues[i].cluster_pos;
            if self.is_cluster(pos) {
                last_cluster = Some(pos);
                break;
            }
        }
        if let Some(start_at) = last_cluster {
            let mut at = start_at;
            for _ in 0..4096 {
                if at >= self.segment_end {
                    break;
                }
                let Ok((e, _)) = header(&mut self.input, at, self.segment_end) else {
                    break;
                };
                if e.id == CLUSTER {
                    last_cluster = Some(at);
                    if e.unknown {
                        let mut child = e.data;
                        let mut next = self.segment_end;
                        for _ in 0..8192 {
                            if child >= e.end {
                                break;
                            }
                            let Ok((c, truncated)) = header(&mut self.input, child, e.end) else {
                                break;
                            };
                            if LEVEL1.contains(&c.id) {
                                next = child;
                                break;
                            }
                            if truncated || c.unknown || c.end <= child {
                                break;
                            }
                            child = c.end;
                        }
                        if next <= at {
                            break;
                        }
                        at = next;
                    } else if e.end > at {
                        at = e.end;
                    } else {
                        break;
                    }
                } else if !e.unknown && e.end > at {
                    at = e.end;
                } else {
                    break;
                }
            }
        } else if self.first_cluster < self.segment_end {
            const SMALL_SEGMENT: u64 = 8 << 20;
            const TAIL_WINDOW: u64 = 4 << 20;
            if self.segment_end - self.first_cluster <= SMALL_SEGMENT {
                let mut at = self.first_cluster;
                for _ in 0..4096 {
                    if at >= self.segment_end {
                        break;
                    }
                    let Ok((e, _)) = header(&mut self.input, at, self.segment_end) else {
                        break;
                    };
                    if e.id == CLUSTER {
                        last_cluster = Some(at);
                        if e.unknown {
                            let mut child = e.data;
                            let mut next = self.segment_end;
                            for _ in 0..8192 {
                                if child >= e.end {
                                    break;
                                }
                                let Ok((c, truncated)) = header(&mut self.input, child, e.end)
                                else {
                                    break;
                                };
                                if LEVEL1.contains(&c.id) {
                                    next = child;
                                    break;
                                }
                                if truncated || c.unknown || c.end <= child {
                                    break;
                                }
                                child = c.end;
                            }
                            if next <= at {
                                break;
                            }
                            at = next;
                        } else if e.end > at {
                            at = e.end;
                        } else {
                            break;
                        }
                    } else if !e.unknown && e.end > at {
                        at = e.end;
                    } else {
                        break;
                    }
                }
            } else {
                let mut at = self
                    .segment_end
                    .saturating_sub(TAIL_WINDOW)
                    .max(self.first_cluster);
                while at + 4 <= self.segment_end {
                    let n = (self.segment_end - at).min(1 << 16);
                    let Ok(chunk) = self.input.read(at, n) else {
                        break;
                    };
                    for i in 0..chunk.len().saturating_sub(3) {
                        if chunk[i..i + 4] == [0x1f, 0x43, 0xb6, 0x75]
                            && self.plausible_cluster(at + i as u64)
                        {
                            last_cluster = Some(at + i as u64);
                        }
                    }
                    if n < 4 {
                        break;
                    }
                    at += n - 3;
                }
            }
        }
        let cluster_at = last_cluster?;
        self.measure_cluster_end(cluster_at)
    }
    fn measure_cluster_end(&mut self, cluster_at: u64) -> Option<i64> {
        let (cluster, _) = header(&mut self.input, cluster_at, self.segment_end).ok()?;
        if cluster.id != CLUSTER {
            return None;
        }
        let (mut time, mut max_end, mut at) = (0i64, None::<i64>, cluster.data);
        for _ in 0..8192 {
            if at >= cluster.end {
                break;
            }
            let Ok((e, truncated)) = header(&mut self.input, at, cluster.end) else {
                break;
            };
            if LEVEL1.contains(&e.id) || truncated || e.unknown || e.end <= at {
                break;
            }
            at = e.end;
            let (block, explicit_dur) = match e.id {
                TIMESTAMP => {
                    let Ok(bytes) = self.input.read(e.data, e.end - e.data) else {
                        continue;
                    };
                    let Ok(raw) = uint(&bytes) else {
                        continue;
                    };
                    if let Ok(t) = i64::try_from(raw) {
                        time = t;
                        max_end = Some(max_end.map_or(t, |m| m.max(t)));
                    }
                    continue;
                }
                0xa3 => (e, None),
                0xa0 => {
                    let mut child_at = e.data;
                    let (mut found, mut dur) = (None, None);
                    while child_at < e.end {
                        let Ok((child, bad)) = header(&mut self.input, child_at, e.end) else {
                            break;
                        };
                        if bad || child.unknown || child.end <= child_at {
                            break;
                        }
                        child_at = child.end;
                        match child.id {
                            0xa1 => found = Some(child),
                            0x9b => {
                                dur = self
                                    .input
                                    .read(child.data, child.end - child.data)
                                    .ok()
                                    .and_then(|v| uint(&v).ok())
                                    .and_then(|v| i64::try_from(v).ok());
                            }
                            _ => (),
                        }
                    }
                    let Some(block) = found else {
                        continue;
                    };
                    (block, dur)
                }
                _ => continue,
            };
            let Ok(bytes) = self
                .input
                .read(block.data, (block.end - block.data).min(13))
            else {
                continue;
            };
            let mut cursor = 0;
            let Ok((number, _)) = vint(&bytes, &mut cursor, false) else {
                continue;
            };
            let Some(rel) = bytes.get(cursor..cursor + 2) else {
                continue;
            };
            let flags = bytes.get(cursor + 2).copied().unwrap_or(0);
            let rel_ticks = i16::from_be_bytes([rel[0], rel[1]]) as i64;
            let Some(pts) = time.checked_add(rel_ticks) else {
                continue;
            };
            let dur = explicit_dur.unwrap_or_else(|| {
                let Some(track) = self.tracks.iter().find(|t| t.number == number) else {
                    return 0;
                };
                if track.default_ns == 0 {
                    return 0;
                }
                let count = if (flags >> 1) & 3 != 0 {
                    bytes.get(cursor + 3).map_or(1u64, |&c| c as u64 + 1)
                } else {
                    1
                };
                ((track.default_ns as u128 * count as u128) / self.scale as u128)
                    .min(i64::MAX as u128) as i64
            });
            let end = pts.saturating_add(dur.max(0));
            max_end = Some(max_end.map_or(end, |m| m.max(end)));
        }
        max_end
    }
    /// FFmpeg's `start_time`: the earliest audio or video block at the start of the stream,
    /// inspecting up to `reorder + 1` (capped at 16) blocks per track so B-frames do not
    /// inflate the start timestamp. A `CodecDelay` moves the packet earlier but its priming
    /// is never heard, so, as in FFmpeg, the block time itself is where sound starts.
    fn first_ticks(&mut self) -> Option<i64> {
        let mut wanted: Vec<(u64, usize)> = self
            .tracks
            .iter()
            .filter(|t| matches!(t.info.kind, StreamKind::Video | StreamKind::Audio))
            .map(|t| (t.number, (t.reorder + 1).min(16)))
            .collect();
        if wanted.is_empty() {
            return None;
        }
        let mut first = None::<i64>;
        let mut cluster_at = self.first_cluster;
        let mut steps = 0usize;
        while !wanted.is_empty() && cluster_at < self.segment_end && steps < 256 {
            let Ok((cluster, _)) = header(&mut self.input, cluster_at, self.segment_end) else {
                break;
            };
            if cluster.id != CLUSTER {
                if cluster.unknown || cluster.end <= cluster_at {
                    break;
                }
                cluster_at = cluster.end;
                steps += 1;
                continue;
            }
            let (mut time, mut at, mut next_cluster) = (0i64, cluster.data, cluster.end);
            while at < cluster.end && !wanted.is_empty() && steps < 256 {
                steps += 1;
                let Ok((e, truncated)) = header(&mut self.input, at, cluster.end) else {
                    next_cluster = self.segment_end;
                    break;
                };
                if LEVEL1.contains(&e.id) {
                    next_cluster = at;
                    break;
                }
                if truncated || e.unknown || e.end <= at {
                    next_cluster = self.segment_end;
                    break;
                }
                at = e.end;
                let block = match e.id {
                    TIMESTAMP => {
                        let Ok(bytes) = self.input.read(e.data, e.end - e.data) else {
                            break;
                        };
                        let Ok(raw) = uint(&bytes) else {
                            break;
                        };
                        let Ok(t) = i64::try_from(raw) else {
                            break;
                        };
                        time = t;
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
                let Some(position) = wanted.iter().position(|&(n, _)| n == number) else {
                    continue;
                };
                let rel_ticks = i16::from_be_bytes([rel[0], rel[1]]) as i64;
                let Some(pts) = time.checked_add(rel_ticks) else {
                    continue;
                };
                first = Some(first.map_or(pts, |f| f.min(pts)));
                wanted[position].1 -= 1;
                if wanted[position].1 == 0 {
                    wanted.swap_remove(position);
                }
            }
            if next_cluster <= cluster_at {
                break;
            }
            cluster_at = next_cluster;
        }
        first
    }
    /// Handles one metadata element; only Info and Tracks are essential, the rest degrade silently.
    fn top_level(
        &mut self,
        at: u64,
        e: Element,
        meta: &mut Meta,
        skip_attachments: bool,
    ) -> Result<()> {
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
                        && (!skip_attachments || !matches!(target, ATTACHMENTS | CHAPTERS))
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
                        0x73a4 if value.len() == 16 => {
                            self.segment_uid = value.try_into().ok();
                        }
                        0x3cb923 if value.len() == 16 => {
                            self.prev_uid = value.try_into().ok();
                        }
                        0x3eb923 if value.len() == 16 => {
                            self.next_uid = value.try_into().ok();
                        }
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
            ATTACHMENTS if !skip_attachments => self.read_attachments(e),
            CHAPTERS if !skip_attachments => {
                if e.end - e.data <= MAX_ELEMENT
                    && let Ok(data) = self.input.read(e.data, e.end - e.data)
                {
                    let (chapters, ordered) = read_chapters(&data);
                    self.chapters = chapters;
                    self.ordered_chapters = ordered;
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
            let mut name = String::new();
            let mut mime = String::new();
            let mut data_range: Option<(u64, u64)> = None;
            let mut child_at = file.data;
            let mut malformed = false;
            while child_at < file.end {
                let Ok((child, truncated)) = header(&mut self.input, child_at, file.end) else {
                    malformed = true;
                    break;
                };
                if truncated || child.unknown || child.end <= child_at {
                    malformed = true;
                    break;
                }
                child_at = child.end;
                let len = child.end - child.data;
                match child.id {
                    0x466e | 0x4660 => {
                        let Ok(slice) = self.input.read_slice(child.data, len as usize) else {
                            malformed = true;
                            break;
                        };
                        if child.id == 0x466e {
                            name = text(slice);
                        } else {
                            mime = text(slice);
                        }
                    }
                    0x465c => data_range = Some((child.data, len)),
                    _ => (),
                }
            }
            if malformed {
                continue;
            }
            let data: std::sync::Arc<[u8]> = match data_range {
                Some((at, len)) => {
                    let Ok(raw) = self.input.read(at, len) else {
                        continue;
                    };
                    std::sync::Arc::from(raw)
                }
                None => std::sync::Arc::from([]),
            };
            let attachment = Attachment { name, mime, data };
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
                        let (mut track, mut position, mut relative, mut block_num) =
                            (0, None, None, None);
                        for (id, value) in elements(value)? {
                            match id {
                                0xf7 => track = uint(value)?,
                                0xf1 => position = Some(uint(value)?),
                                0xf0 => relative = uint(value).ok(),
                                0x5378 => block_num = uint(value).ok(),
                                _ => (),
                            }
                        }
                        if let Some(position) = position {
                            positions.push((track, position, relative, block_num));
                        }
                    }
                    _ => (),
                }
            }
            let Some(time) = time else { continue };
            for (track, position, relative_pos, block_number) in positions {
                if let Some(cluster_pos) = self
                    .segment_start
                    .checked_add(position)
                    .filter(|&p| p < self.segment_end)
                {
                    self.cues.push(Cue {
                        time,
                        track,
                        cluster_pos,
                        relative_pos,
                        block_number,
                    });
                }
            }
        }
        self.cues.sort_by_key(|c| c.time);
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
    fn resolve_cue_position(&mut self, cue: Cue) -> Option<(Cluster, u64)> {
        if cue.relative_pos.is_none() && cue.block_number.is_none_or(|n| n <= 1) {
            return None;
        }
        let (ce, _) = header(&mut self.input, cue.cluster_pos, self.segment_end).ok()?;
        if ce.id != CLUSTER {
            return None;
        }
        // Read the cluster's Timestamp element (almost always the first child).
        let mut cluster_time = 0i64;
        let mut scan = ce.data;
        for _ in 0..16 {
            if scan >= ce.end {
                break;
            }
            let Ok((c, truncated)) = header(&mut self.input, scan, ce.end) else {
                break;
            };
            if LEVEL1.contains(&c.id) || truncated || c.unknown || c.end <= scan {
                break;
            }
            if c.id == TIMESTAMP {
                if let Ok(v) = self.input.read(c.data, c.end - c.data)
                    && let Ok(raw) = uint(&v)
                    && let Ok(t) = i64::try_from(raw)
                {
                    cluster_time = t;
                }
                break;
            }
            if matches!(c.id, 0xa3 | 0xa0) {
                break;
            }
            scan = c.end;
        }
        if let Some(rel) = cue.relative_pos
            && let Some(block_at) = ce.data.checked_add(rel).filter(|&p| p < ce.end)
            && let Ok((be, false)) = header(&mut self.input, block_at, ce.end)
            && !be.unknown
            && matches!(be.id, 0xa3 | 0xa0)
        {
            return Some((
                Cluster {
                    end: ce.end,
                    time: cluster_time,
                },
                block_at,
            ));
        }
        if let Some(block_num) = cue.block_number.filter(|&n| n > 1) {
            let mut at = ce.data;
            let mut seen = 0u64;
            for _ in 0..65536 {
                if at >= ce.end {
                    break;
                }
                let Ok((c, truncated)) = header(&mut self.input, at, ce.end) else {
                    break;
                };
                if LEVEL1.contains(&c.id) || truncated || c.unknown || c.end <= at {
                    break;
                }
                if c.id == TIMESTAMP {
                    if let Ok(v) = self.input.read(c.data, c.end - c.data)
                        && let Ok(raw) = uint(&v)
                        && let Ok(t) = i64::try_from(raw)
                    {
                        cluster_time = t;
                    }
                } else if matches!(c.id, 0xa3 | 0xa0) {
                    seen += 1;
                    if seen == block_num {
                        return Some((
                            Cluster {
                                end: ce.end,
                                time: cluster_time,
                            },
                            at,
                        ));
                    }
                }
                at = c.end;
            }
        }
        None
    }
    /// Pre-enqueues only audio packets in `[target - SeekPreRoll, cue_time)` from blocks
    /// strictly preceding `stop_at` without backing up the video GOP keyframe.
    fn enqueue_audio_pre_roll(
        &mut self,
        target_ticks: i64,
        cue_time: i64,
        target_cluster: u64,
        stop_in_target: Option<u64>,
    ) {
        if self.only_track.is_some() {
            return;
        }
        const MAX_PRE_ROLL_NS: u64 = 5_000_000_000;
        let pre_roll_tracks: Vec<(u64, u32, i64, i64)> = self
            .tracks
            .iter()
            .filter(|t| t.info.kind == StreamKind::Audio && t.seek_pre_roll_ns > 0)
            .filter_map(|t| {
                let roll_ticks =
                    t.seek_pre_roll_ns.min(MAX_PRE_ROLL_NS).div_ceil(self.scale) as i64;
                let roll_start = target_ticks.saturating_sub(roll_ticks);
                (roll_start < cue_time).then_some((
                    t.number,
                    t.info.index,
                    roll_start,
                    t.delay_ticks(self.scale).max(0),
                ))
            })
            .collect();
        if pre_roll_tracks.is_empty() {
            return;
        }
        let earliest_roll = pre_roll_tracks
            .iter()
            .map(|&(_, _, start, delay)| start.saturating_sub(delay))
            .min()
            .unwrap();
        let search_from = self
            .cues
            .iter()
            .rev()
            .find(|c| c.time <= earliest_roll && c.cluster_pos <= target_cluster)
            .map(|c| c.cluster_pos)
            .filter(|&pos| self.is_cluster(pos))
            .unwrap_or(self.first_cluster);
        let mut prior_clusters: Vec<(u64, i64)> = Vec::new();
        let mut at = search_from;
        for _ in 0..4096 {
            if at >= target_cluster || at >= self.segment_end {
                break;
            }
            let Ok((ce, _)) = header(&mut self.input, at, self.segment_end) else {
                break;
            };
            if ce.id != CLUSTER {
                if ce.unknown || ce.end <= at {
                    break;
                }
                at = ce.end;
                continue;
            }
            let (mut time, mut child, mut next) = (0i64, ce.data, ce.end);
            while child < ce.end {
                let Ok((c, truncated)) = header(&mut self.input, child, ce.end) else {
                    break;
                };
                if LEVEL1.contains(&c.id) {
                    next = child;
                    break;
                }
                if c.id == TIMESTAMP {
                    if let Ok(v) = self.input.read(c.data, c.end - c.data)
                        && let Ok(raw) = uint(&v)
                        && let Ok(t) = i64::try_from(raw)
                    {
                        time = t;
                    }
                    if !ce.unknown {
                        break;
                    }
                }
                if truncated || c.unknown || c.end <= child {
                    break;
                }
                child = c.end;
            }
            prior_clusters.push((at, time));
            if next <= at {
                break;
            }
            at = next;
        }
        let start_idx = prior_clusters
            .iter()
            .rposition(|&(_, t)| t <= earliest_roll)
            .unwrap_or(0);
        let mut clusters_to_scan: Vec<(u64, Option<u64>)> = prior_clusters[start_idx..]
            .iter()
            .map(|&(pos, _)| (pos, None))
            .collect();
        if let Some(stop_block) = stop_in_target {
            clusters_to_scan.push((target_cluster, Some(stop_block)));
        }
        let mut kept: VecDeque<Queued> = VecDeque::new();
        let mut blocks_checked = 0usize;
        for (cluster_pos, stop_at) in clusters_to_scan {
            if blocks_checked >= 4096 {
                break;
            }
            let Ok((ce, _)) = header(&mut self.input, cluster_pos, self.segment_end) else {
                continue;
            };
            if ce.id != CLUSTER {
                continue;
            }
            let limit = stop_at.map_or(ce.end, |s| s.min(ce.end));
            let (mut time, mut pos) = (0i64, ce.data);
            while pos < limit && blocks_checked < 4096 {
                let Ok((e, truncated)) = header(&mut self.input, pos, limit) else {
                    break;
                };
                if LEVEL1.contains(&e.id) || truncated || e.unknown || e.end <= pos {
                    break;
                }
                pos = e.end;
                if e.id == TIMESTAMP {
                    if let Ok(v) = self.input.read(e.data, e.end - e.data)
                        && let Ok(raw) = uint(&v)
                        && let Ok(t) = i64::try_from(raw)
                    {
                        time = t;
                    }
                    continue;
                }
                if !matches!(e.id, 0xa3 | 0xa0) {
                    continue;
                }
                blocks_checked += 1;
                let Some(track_num) = self.peek_block_track(e) else {
                    continue;
                };
                let Some(&(_, stream_idx, roll_start, _)) =
                    pre_roll_tracks.iter().find(|&&(n, _, _, _)| n == track_num)
                else {
                    continue;
                };
                let Ok(data) = self.input.read(e.data, e.end - e.data) else {
                    continue;
                };
                let before = self.pending.len();
                match e.id {
                    0xa3 => {
                        let _ = self.block(&data, time, false, None, &[], None);
                    }
                    0xa0 => {
                        if let Ok(children) = elements(&data) {
                            let key = !children.iter().any(|(id, _)| *id == 0xfb);
                            let duration = children
                                .iter()
                                .find(|(id, _)| *id == 0x9b)
                                .and_then(|(_, v)| uint(v).ok());
                            let discard_ns = children
                                .iter()
                                .find(|(id, _)| *id == 0x75a2)
                                .and_then(|(_, v)| signed(v))
                                .filter(|&ns| ns > 0)
                                .map(|ns| ns as u64);
                            if let Some((_, block)) = children.iter().find(|(id, _)| *id == 0xa1) {
                                let additions = parse_additions(&children);
                                let _ =
                                    self.block(block, time, key, duration, &additions, discard_ns);
                            }
                        }
                    }
                    _ => (),
                }
                for queued in self.pending.drain(before..) {
                    if queued.packet.stream == stream_idx
                        && let Some(pts) = queued.packet.pts
                        && pts < cue_time
                        && (pts >= roll_start
                            || queued
                                .packet
                                .duration
                                .is_some_and(|d| d > 0 && pts.saturating_add(d) > roll_start))
                    {
                        kept.push_back(queued);
                    }
                }
            }
        }
        self.pending = kept;
    }
    fn peek_block_track(&mut self, e: Element) -> Option<u64> {
        let block = if e.id == 0xa3 {
            e
        } else {
            let mut at = e.data;
            let mut found = None;
            while at < e.end {
                let (child, truncated) = header(&mut self.input, at, e.end).ok()?;
                if truncated || child.unknown || child.end <= at {
                    return None;
                }
                at = child.end;
                if child.id == 0xa1 {
                    found = Some(child);
                    break;
                }
            }
            found?
        };
        let bytes = self
            .input
            .read(block.data, (block.end - block.data).min(8))
            .ok()?;
        vint(&bytes, &mut 0, false).ok().map(|(n, _)| n)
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
    fn default_frame_duration(&self, stream: u32) -> Option<Duration> {
        self.tracks
            .iter()
            .find(|t| t.info.index == stream && t.default_ns > 0)
            .map(|t| Duration::from_nanos(t.default_ns))
    }
    /// The seek track's Cues; cues left from other tracks (no cue of its own) say nothing of it.
    fn keyframe_times(&self) -> Option<Vec<Duration>> {
        let number = self
            .tracks
            .iter()
            .find(|t| Some(t.info.index) == self.seek_stream)?
            .number;
        let times: Vec<_> = self
            .cues
            .iter()
            .filter(|c| c.track == number && c.time >= 0)
            .map(|c| Duration::from_nanos((c.time as u64).saturating_mul(self.scale)))
            .collect();
        (!times.is_empty()).then_some(times)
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
                if self.top >= self.segment_end
                    || self.scan_until_byte.is_some_and(|max| self.top >= max)
                    || self.is_cancelled()
                {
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
            if self.scan_until_byte.is_some_and(|max| at >= max) || self.is_cancelled() {
                self.last_additions.clear();
                self.last_discard_ns = None;
                return Ok(None);
            }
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
            if !matches!(e.id, TIMESTAMP | 0xa3 | 0xa0) {
                continue;
            }
            if self.only_track.is_some() && matches!(e.id, 0xa3 | 0xa0) && !self.selected_block(e) {
                continue;
            }
            let raw_len = e.end - e.data;
            if raw_len > MAX_ELEMENT {
                self.resync(e.data);
                continue;
            }
            let len = raw_len as usize;
            // A malformed block loses only itself: the cursor is already past it.
            match e.id {
                TIMESTAMP => {
                    let Ok(slice) = self.input.read_slice(e.data, len) else {
                        self.resync(e.data);
                        continue;
                    };
                    if let Ok(time) = uint(slice) {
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
                    let mut scratch = std::mem::take(&mut self.block_scratch);
                    scratch.resize(len, 0);
                    let ok = self.input.read_into(e.data, &mut scratch).is_ok();
                    if ok {
                        let _ = self.block(&scratch, cluster.time, false, None, &[], None);
                    }
                    self.block_scratch = scratch;
                    if !ok {
                        self.resync(e.data);
                        continue;
                    }
                }
                0xa0 => {
                    let mut scratch = std::mem::take(&mut self.block_scratch);
                    scratch.resize(len, 0);
                    let ok = self.input.read_into(e.data, &mut scratch).is_ok();
                    if ok && let Ok(children) = elements(&scratch) {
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
                            let _ = self.block(
                                block,
                                cluster.time,
                                key,
                                duration,
                                &additions,
                                discard_ns,
                            );
                        }
                    }
                    self.block_scratch = scratch;
                    if !ok {
                        self.resync(e.data);
                        continue;
                    }
                }
                _ => (),
            }
        }
    }
    fn packet_discard_padding(&self) -> Option<u64> {
        self.last_discard_ns
    }
    fn packet_block_addition(&self, id: u64) -> Option<&[u8]> {
        self.last_additions
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.data.as_slice())
    }
    fn is_webm_subtitle(&self, stream: u32) -> bool {
        self.codec_id(stream)
            .is_some_and(|id| id.starts_with("D_WEBVTT"))
    }
    fn stream_byte_position(&self) -> Option<u64> {
        Some(self.byte_position())
    }
    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        self.scan_until_byte = None;
        let ticks = (to.as_nanos() / self.scale as u128).min(i64::MAX as u128) as i64;
        let idx = self.cues.partition_point(|c| c.time <= ticks);
        let cue = if idx > 0 {
            self.cues.get(idx - 1)
        } else {
            self.cues.first()
        }
        .copied();
        let (target_cluster, cue_time, block_cursor, need_key) = match cue {
            Some(c)
                if c.time > ticks && self.streams.iter().any(|s| s.kind == StreamKind::Video) =>
            {
                // A seek within an audio intro must not skip to the first video cue.
                (self.first_cluster, 0, None, true)
            }
            Some(c) if self.is_cluster(c.cluster_pos) => {
                let resolved = self.resolve_cue_position(c);
                (c.cluster_pos, c.time, resolved, false)
            }
            _ => {
                let first = self.first_cluster;
                let index = self.index();
                let (time, at) = index
                    .iter()
                    .rev()
                    .find(|c| c.0 <= ticks)
                    .or(index.first())
                    .copied()
                    .unwrap_or((0, first));
                (at, time, None, true)
            }
        };
        self.pending.clear();
        self.last_additions.clear();
        self.last_discard_ns = None;
        for track in &mut self.tracks {
            track.pts.clear();
        }
        self.enqueue_audio_pre_roll(
            ticks,
            cue_time,
            target_cluster,
            block_cursor.map(|(_, block_at)| block_at),
        );
        if let Some((cluster, block_at)) = block_cursor {
            self.cluster = Some(cluster);
            self.cursor = block_at;
            self.top = cluster.end;
        } else {
            self.top = target_cluster;
            self.cluster = None;
            self.cursor = 0;
        }
        self.need_key = need_key && self.seek_stream.is_some();
        Ok(())
    }
}
pub(crate) type SegmentUids = (Option<[u8; 16]>, Option<[u8; 16]>, Option<[u8; 16]>);

/// Reads an EBML signed integer (two's complement in its declared width).
fn parse_info_uids(data: &[u8]) -> Result<SegmentUids> {
    let (mut seg, mut prev, mut next) = (None, None, None);
    for (id, value) in elements(data)? {
        if value.len() != 16 {
            continue;
        }
        match id {
            0x73a4 => seg = value.try_into().ok(),
            0x3cb923 => prev = value.try_into().ok(),
            0x3eb923 => next = value.try_into().ok(),
            _ => (),
        }
    }
    Ok((seg, prev, next))
}

/// Chapters of the edition marked default (and not hidden), else the first non-hidden edition:
/// returns the plain `Chapter` list and, when `EditionFlagOrdered = 1`, the ordered chapter
/// atoms in document order so `LinkedMkvDemuxer` can build the virtual timeline.
/// Times are nanoseconds on the segment clock, whatever the `TimestampScale`.
fn read_chapters(data: &[u8]) -> (Vec<Chapter>, Option<Vec<OrderedChapter>>) {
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
    let visible: Vec<&[u8]> = editions
        .iter()
        .copied()
        .filter(|e| flag(e, 0x45bd).unwrap_or(0) == 0)
        .collect();
    let pool = if visible.is_empty() {
        &editions
    } else {
        &visible
    };
    let Some(edition) = pool
        .iter()
        .find(|e| flag(e, 0x45db) == Some(1))
        .or(pool.first())
    else {
        return (vec![], None);
    };
    let is_ordered = flag(edition, 0x45dd) == Some(1);
    let mut chapters = Vec::new();
    let mut ordered = Vec::new();
    for (id, atom) in elements(edition).unwrap_or_default() {
        if id != 0xb6 || (chapters.len() >= 4096 && ordered.len() >= 4096) {
            continue;
        }
        let (mut start, mut end, mut name, mut segment_uid) = (None, None, None, None);
        let (mut hidden, mut enabled) = (false, true);
        for (id, value) in elements(atom).unwrap_or_default() {
            match id {
                0x91 => start = uint(value).ok(),
                0x92 => end = uint(value).ok(),
                0x98 => hidden = uint(value).is_ok_and(|v| v != 0),
                0x4598 => enabled = uint(value).map_or(true, |v| v != 0),
                0x6e67 if value.len() == 16 => segment_uid = value.try_into().ok(),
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
        let Some(start) = start.filter(|_| enabled) else {
            continue;
        };
        let end = end.filter(|&e| e > start);
        let name = name.unwrap_or_default();
        if is_ordered {
            ordered.push(OrderedChapter {
                start_ns: start,
                end_ns: end,
                name: name.clone(),
                segment_uid,
                hidden,
            });
        }
        if !hidden {
            chapters.push(Chapter {
                start: Duration::from_nanos(start),
                end: end.map(Duration::from_nanos),
                name,
            });
        }
    }
    if !is_ordered {
        chapters.sort_by_key(|c| c.start);
    }
    (
        chapters,
        (is_ordered && !ordered.is_empty()).then_some(ordered),
    )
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
                if matches!(add_type, 0x6476_6343 | 0x6476_7643 | 0x6476_7743) && extra.len() >= 4 {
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
/// Extracts the sample count of an E-AC-3 syncframe from its header (ATSC A/52 Annex E):
/// 1, 2, 3, or 6 audio blocks of 256 samples (256, 512, 768, or 1536 samples). Half-rate
/// E-AC-3 (`fscod == 3`) and AC-3 cores (`bsid <= 10`) always carry 6 blocks (1536 samples).
fn eac3_samples(data: &[u8]) -> u64 {
    if data.len() < 6 || data[0] != 0x0b || data[1] != 0x77 {
        return 1536;
    }
    let bsid = (data[5] >> 3) & 0x1f;
    if !(11..=16).contains(&bsid) {
        return 1536;
    }
    let fscod = (data[4] >> 6) & 3;
    if fscod == 3 {
        return 1536;
    }
    let numblkscod = ((data[4] >> 4) & 3) as usize;
    [256, 512, 768, 1536][numblkscod]
}
fn packet_duration(track: &Track, data: &[u8], scale: u64) -> Option<i64> {
    if track.default_ns > 0 {
        return Some((track.default_ns / scale) as i64);
    }
    let (samples, rate) = match track.info.codec {
        Codec::Aac => (1024, track.core_rate),
        Codec::Ac3 => (1536, track.info.sample_rate),
        Codec::Eac3 => (eac3_samples(data), track.info.sample_rate),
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
    (rate > 0).then(|| (samples as u128 * 1_000_000_000 / rate as u128 / scale as u128) as i64)
}
