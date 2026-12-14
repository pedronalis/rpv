//! Matroska ordered chapters (`EditionFlagOrdered` + `ChapterSegmentUID`) and hard segment
//! linking (`SegmentUID` / `PrevUID` / `NextUID`) over sibling files in the same folder.
use crate::{BlockAddition, MAX_ATTACHMENTS, MkvDemuxer, OrderedChapter};
use rpv_core::*;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

/// Maximum sibling `.mkv`/`.mka` files probed in the same directory when resolving links.
const MAX_SIBLINGS: usize = 64;

struct LinkedSegment {
    demux: MkvDemuxer,
    /// Maps a local stream index in `demux` to its canonical stream index in `LinkedMkvDemuxer`.
    local_to_canonical: Vec<Option<u32>>,
    /// Maps a canonical stream index back to a local stream index in `demux`.
    canonical_to_local: Vec<Option<u32>>,
    /// Per-canonical-stream `StreamInfo` carrying this segment's own codec extradata and geometry,
    /// with `index` and `time_base` normalized to the canonical track list.
    canonical_info: Vec<Option<StreamInfo>>,
    /// Local indices of audio/video tracks present in this segment that map to canonical streams.
    av_local: Vec<u32>,
    /// Whether `demux` has already been read from or seeked (so re-entering requires a seek).
    dirty: bool,
}

#[derive(Clone, Copy)]
struct Slice {
    segment: usize,
    /// Inclusive start timestamp on the segment's own clock (nanoseconds).
    seg_start_ns: u64,
    /// Exclusive end timestamp on the segment's own clock (nanoseconds), if bounded.
    seg_end_ns: Option<u64>,
    /// Start timestamp of this slice on the virtual presentation timeline (nanoseconds).
    virtual_start_ns: u64,
    /// Duration of this slice on the virtual presentation timeline (nanoseconds).
    duration_ns: u64,
    /// Stable epoch identifier for `PacketStreamInfo` across slice transitions.
    epoch: u64,
}

#[derive(Clone, Copy)]
struct LastPacket {
    slice: usize,
    canonical_stream: u32,
    at_start: bool,
}

pub struct LinkedMkvDemuxer {
    segments: Vec<LinkedSegment>,
    slices: Vec<Slice>,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    chapters: Vec<Chapter>,
    duration: Option<Duration>,
    linked: bool,
    missing: Vec<[u8; 16]>,
    current_slice: usize,
    slice_positioned: bool,
    slice_at_start: bool,
    /// Canonical streams that have already emitted at least one packet in the current slice.
    emitted_in_slice: Vec<bool>,
    /// Local A/V streams in the current slice that have already crossed `seg_end_ns`.
    past_end_local: Vec<bool>,
    last_packet: Option<LastPacket>,
    last_discard_ns: Option<u64>,
    last_additions: Vec<BlockAddition>,
}

struct SiblingEntry {
    path: PathBuf,
    uid: [u8; 16],
}

fn format_uid(uid: &[u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    for b in uid {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn scan_siblings(primary_path: &Path) -> Vec<SiblingEntry> {
    let Some(dir) = primary_path.parent() else {
        return vec![];
    };
    let primary_canon = std::fs::canonicalize(primary_path).ok();
    let primary_name = primary_path.file_name();
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut candidates: Vec<PathBuf> = read_dir
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| {
            let ext_ok = p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("mkv") || e.eq_ignore_ascii_case("mka"));
            if !ext_ok || !p.is_file() {
                return false;
            }
            if let (Some(a), Ok(b)) = (&primary_canon, std::fs::canonicalize(p)) {
                if *a == b {
                    return false;
                }
            } else if primary_name.is_some() && p.file_name() == primary_name {
                return false;
            }
            true
        })
        .collect();
    candidates.sort();
    candidates.truncate(MAX_SIBLINGS);

    let mut entries = Vec::new();
    for path in candidates {
        if let Ok((Some(uid), _, _)) = MkvDemuxer::probe_segment_ids(&path) {
            entries.push(SiblingEntry { path, uid });
        }
    }
    entries
}

fn map_segment(demux: MkvDemuxer, canonical: &[StreamInfo]) -> LinkedSegment {
    let local_streams = demux.streams().to_vec();
    let mut local_to_canonical = vec![None; local_streams.len()];
    let mut canonical_to_local = vec![None; canonical.len()];
    let mut canonical_info = vec![None; canonical.len()];
    let mut used_canonical = vec![false; canonical.len()];

    // Pass 1: exact (kind, language) match.
    for (li, ls) in local_streams.iter().enumerate() {
        if let Some((ci, cs)) = canonical.iter().enumerate().find(|(ci, cs)| {
            !used_canonical[*ci] && cs.kind == ls.kind && cs.language == ls.language
        }) {
            used_canonical[ci] = true;
            local_to_canonical[li] = Some(cs.index);
            canonical_to_local[ci] = Some(ls.index);
            let mut merged = ls.clone();
            merged.index = cs.index;
            merged.time_base = cs.time_base;
            canonical_info[ci] = Some(merged);
        }
    }
    // Pass 2: match remaining streams by kind in track order.
    for (li, ls) in local_streams.iter().enumerate() {
        if local_to_canonical[li].is_some() {
            continue;
        }
        if let Some((ci, cs)) = canonical
            .iter()
            .enumerate()
            .find(|(ci, cs)| !used_canonical[*ci] && cs.kind == ls.kind)
        {
            used_canonical[ci] = true;
            local_to_canonical[li] = Some(cs.index);
            canonical_to_local[ci] = Some(ls.index);
            let mut merged = ls.clone();
            merged.index = cs.index;
            merged.time_base = cs.time_base;
            canonical_info[ci] = Some(merged);
        }
    }
    let av_local = local_streams
        .iter()
        .enumerate()
        .filter(|(li, ls)| {
            local_to_canonical[*li].is_some()
                && matches!(ls.kind, StreamKind::Video | StreamKind::Audio)
        })
        .map(|(_, ls)| ls.index)
        .collect();
    LinkedSegment {
        demux,
        local_to_canonical,
        canonical_to_local,
        canonical_info,
        av_local,
        dirty: false,
    }
}

fn merge_attachments(segments: &[LinkedSegment]) -> Vec<Attachment> {
    let mut out: Vec<Attachment> = Vec::new();
    let mut total = 0usize;
    for seg in segments {
        for att in seg.demux.attachments() {
            if out
                .iter()
                .any(|existing| existing.name == att.name && existing.data == att.data)
            {
                continue;
            }
            if total.saturating_add(att.data.len()) > MAX_ATTACHMENTS {
                continue;
            }
            total += att.data.len();
            out.push(att.clone());
        }
    }
    out
}

fn ticks_to_ns(ticks: i64, tb: Rational) -> i128 {
    let den = tb.den.max(1) as i128;
    let num = tb.num as i128;
    let prod = ticks as i128 * num * 1_000_000_000;
    if prod >= 0 {
        (prod + den / 2) / den
    } else {
        (prod - den / 2) / den
    }
}

fn ns_to_ticks(ns: i128, tb: Rational) -> i64 {
    let scale = tb.num.max(1) as i128 * 1_000_000_000;
    let num = ns * tb.den as i128;
    let ticks = if num >= 0 {
        (num + scale / 2) / scale
    } else {
        (num - scale / 2) / scale
    };
    ticks.clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn segment_end_ns(seg: &MkvDemuxer) -> Option<u64> {
    let start = seg.start_time().map_or(0u128, |d| d.as_nanos());
    let dur = seg.duration()?.as_nanos();
    Some(start.saturating_add(dur).min(u64::MAX as u128) as u64)
}

impl LinkedMkvDemuxer {
    /// Opens a Matroska file, automatically resolving ordered chapters (`EditionFlagOrdered` +
    /// `ChapterSegmentUID`) and hard segment links (`PrevUID` / `NextUID`) from sibling files
    /// in the same directory. Unlinked files incur no directory scan and behave identically to
    /// [`MkvDemuxer`].
    pub fn open(path: &Path) -> Result<Self> {
        let primary = MkvDemuxer::open(path)?;
        if let Some(ordered) = primary.ordered_chapters().map(|c| c.to_vec()) {
            return Ok(Self::build_ordered(path, primary, &ordered));
        }
        if primary.prev_uid().is_some() || primary.next_uid().is_some() {
            return Ok(Self::build_chained(path, primary));
        }
        Ok(Self::plain(primary, vec![]))
    }

    /// Wraps a single in-memory `MkvDemuxer` (ordered self-chapters still work; external UIDs
    /// cannot be resolved without a directory).
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        let primary = MkvDemuxer::from_bytes(bytes)?;
        if let Some(ordered) = primary.ordered_chapters().map(|c| c.to_vec()) {
            return Ok(Self::build_ordered(Path::new(""), primary, &ordered));
        }
        Ok(Self::plain(primary, vec![]))
    }

    /// True when virtual timeline linking (ordered chapters or multi-segment chain) is active.
    pub fn is_linked(&self) -> bool {
        self.linked
    }

    /// External `SegmentUID`s referenced by ordered chapters or `PrevUID`/`NextUID` that were
    /// not found in the directory.
    pub fn missing_segments(&self) -> &[[u8; 16]] {
        &self.missing
    }

    /// `BlockAdditions` of the packet returned by the last `read_packet` call.
    pub fn block_additions(&self) -> &[BlockAddition] {
        &self.last_additions
    }

    fn plain(primary: MkvDemuxer, missing: Vec<[u8; 16]>) -> Self {
        let streams = primary.streams().to_vec();
        let attachments = primary.attachments().to_vec();
        let chapters = primary.chapters().to_vec();
        let duration = primary.duration();
        let seg = map_segment(primary, &streams);
        let stream_count = streams.len();
        Self {
            segments: vec![seg],
            slices: vec![Slice {
                segment: 0,
                seg_start_ns: 0,
                seg_end_ns: None,
                virtual_start_ns: 0,
                duration_ns: duration.map_or(0, |d| d.as_nanos().min(u64::MAX as u128) as u64),
                epoch: 0,
            }],
            streams,
            attachments,
            chapters,
            duration,
            linked: false,
            missing,
            current_slice: 0,
            slice_positioned: true,
            slice_at_start: true,
            emitted_in_slice: vec![false; stream_count],
            past_end_local: vec![],
            last_packet: None,
            last_discard_ns: None,
            last_additions: vec![],
        }
    }

    fn build_ordered(path: &Path, primary: MkvDemuxer, ordered: &[OrderedChapter]) -> Self {
        let primary_uid = primary.segment_uid();
        let needs_external = ordered
            .iter()
            .any(|c| c.segment_uid.is_some() && c.segment_uid != primary_uid);
        let siblings = if needs_external && !path.as_os_str().is_empty() {
            scan_siblings(path)
        } else {
            vec![]
        };
        let by_uid: HashMap<[u8; 16], &Path> =
            siblings.iter().map(|s| (s.uid, s.path.as_path())).collect();

        let streams = primary.streams().to_vec();
        let mut segments = vec![map_segment(primary, &streams)];
        let mut opened_uid: HashMap<[u8; 16], usize> = HashMap::new();
        if let Some(uid) = primary_uid {
            opened_uid.insert(uid, 0);
        }

        let mut slices = Vec::new();
        let mut chapters = Vec::new();
        let mut missing = Vec::new();
        let mut virtual_cursor_ns = 0u64;

        for atom in ordered {
            let seg_idx = match atom.segment_uid {
                None => 0,
                Some(uid) if Some(uid) == primary_uid => 0,
                Some(uid) => {
                    if let Some(&idx) = opened_uid.get(&uid) {
                        idx
                    } else if let Some(&sib_path) = by_uid.get(&uid) {
                        match MkvDemuxer::open(sib_path) {
                            Ok(demux) => {
                                let idx = segments.len();
                                segments.push(map_segment(demux, &streams));
                                opened_uid.insert(uid, idx);
                                idx
                            }
                            Err(err) => {
                                eprintln!(
                                    "rpv-mkv: failed to open linked segment {} ({}): {err}; skipping chapter {:?}",
                                    format_uid(&uid),
                                    sib_path.display(),
                                    atom.name
                                );
                                if !missing.contains(&uid) {
                                    missing.push(uid);
                                }
                                continue;
                            }
                        }
                    } else {
                        eprintln!(
                            "rpv-mkv: missing external linked segment {} for chapter {:?}; skipping",
                            format_uid(&uid),
                            atom.name
                        );
                        if !missing.contains(&uid) {
                            missing.push(uid);
                        }
                        continue;
                    }
                }
            };

            let seg_start_ns = atom.start_ns;
            let seg_end_ns = atom
                .end_ns
                .filter(|&e| e > seg_start_ns)
                .or_else(|| segment_end_ns(&segments[seg_idx].demux).filter(|&e| e > seg_start_ns));
            let duration_ns = seg_end_ns
                .map(|e| e.saturating_sub(seg_start_ns))
                .or_else(|| {
                    segments[seg_idx]
                        .demux
                        .duration()
                        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
                })
                .unwrap_or(0);

            if !atom.hidden {
                chapters.push(Chapter {
                    start: Duration::from_nanos(virtual_cursor_ns),
                    end: (duration_ns > 0).then(|| {
                        Duration::from_nanos(virtual_cursor_ns.saturating_add(duration_ns))
                    }),
                    name: atom.name.clone(),
                });
            }

            let epoch = slices.len() as u64;
            slices.push(Slice {
                segment: seg_idx,
                seg_start_ns,
                seg_end_ns,
                virtual_start_ns: virtual_cursor_ns,
                duration_ns,
                epoch,
            });
            virtual_cursor_ns = virtual_cursor_ns.saturating_add(duration_ns);
        }

        if slices.is_empty() {
            eprintln!(
                "rpv-mkv: no playable ordered chapters resolved; falling back to primary file"
            );
            let primary = segments.into_iter().next().unwrap().demux;
            return Self::plain(primary, missing);
        }

        let attachments = merge_attachments(&segments);
        let duration = (virtual_cursor_ns > 0).then(|| Duration::from_nanos(virtual_cursor_ns));
        let stream_count = streams.len();
        Self {
            segments,
            slices,
            streams,
            attachments,
            chapters,
            duration,
            linked: true,
            missing,
            current_slice: 0,
            slice_positioned: false,
            slice_at_start: true,
            emitted_in_slice: vec![false; stream_count],
            past_end_local: vec![],
            last_packet: None,
            last_discard_ns: None,
            last_additions: vec![],
        }
    }

    fn build_chained(path: &Path, primary: MkvDemuxer) -> Self {
        let siblings = scan_siblings(path);
        let by_uid: HashMap<[u8; 16], &SiblingEntry> =
            siblings.iter().map(|s| (s.uid, s)).collect();

        let mut visited: HashSet<[u8; 16]> = HashSet::new();
        if let Some(uid) = primary.segment_uid() {
            visited.insert(uid);
        }

        let mut missing = Vec::new();
        let mut prev_chain: Vec<MkvDemuxer> = Vec::new();
        let mut cur_prev = primary.prev_uid();
        while let Some(uid) = cur_prev {
            if prev_chain.len() >= MAX_SIBLINGS || !visited.insert(uid) {
                break;
            }
            if let Some(entry) = by_uid.get(&uid) {
                match MkvDemuxer::open(&entry.path) {
                    Ok(demux) => {
                        cur_prev = demux.prev_uid();
                        prev_chain.push(demux);
                    }
                    Err(err) => {
                        eprintln!(
                            "rpv-mkv: failed to open previous linked segment {} ({}): {err}",
                            format_uid(&uid),
                            entry.path.display()
                        );
                        missing.push(uid);
                        break;
                    }
                }
            } else {
                eprintln!(
                    "rpv-mkv: missing previous linked segment {}; starting from available segment",
                    format_uid(&uid)
                );
                missing.push(uid);
                break;
            }
        }
        prev_chain.reverse();

        let mut next_chain: Vec<MkvDemuxer> = Vec::new();
        let mut cur_next = primary.next_uid();
        while let Some(uid) = cur_next {
            if next_chain.len() >= MAX_SIBLINGS || !visited.insert(uid) {
                break;
            }
            if let Some(entry) = by_uid.get(&uid) {
                match MkvDemuxer::open(&entry.path) {
                    Ok(demux) => {
                        cur_next = demux.next_uid();
                        next_chain.push(demux);
                    }
                    Err(err) => {
                        eprintln!(
                            "rpv-mkv: failed to open next linked segment {} ({}): {err}",
                            format_uid(&uid),
                            entry.path.display()
                        );
                        missing.push(uid);
                        break;
                    }
                }
            } else {
                eprintln!(
                    "rpv-mkv: missing next linked segment {}; ending chain at available segment",
                    format_uid(&uid)
                );
                missing.push(uid);
                break;
            }
        }

        if prev_chain.is_empty() && next_chain.is_empty() {
            return Self::plain(primary, missing);
        }

        let streams = primary.streams().to_vec();
        let mut ordered_demuxers = Vec::with_capacity(prev_chain.len() + 1 + next_chain.len());
        ordered_demuxers.extend(prev_chain);
        ordered_demuxers.push(primary);
        ordered_demuxers.extend(next_chain);

        let mut segments = Vec::with_capacity(ordered_demuxers.len());
        let mut slices = Vec::with_capacity(ordered_demuxers.len());
        let mut chapters = Vec::new();
        let mut virtual_cursor_ns = 0u64;

        for (i, demux) in ordered_demuxers.into_iter().enumerate() {
            let seg_start_ns = demux
                .start_time()
                .map_or(0, |d| d.as_nanos().min(u64::MAX as u128) as u64);
            let duration_ns = demux
                .duration()
                .map_or(0, |d| d.as_nanos().min(u64::MAX as u128) as u64);
            for ch in demux.chapters() {
                let start_ns = ch.start.as_nanos().min(u64::MAX as u128) as u64;
                let rel_start = start_ns.saturating_sub(seg_start_ns);
                let end = ch.end.map(|e| {
                    let e_ns = e.as_nanos().min(u64::MAX as u128) as u64;
                    Duration::from_nanos(
                        virtual_cursor_ns.saturating_add(e_ns.saturating_sub(seg_start_ns)),
                    )
                });
                chapters.push(Chapter {
                    start: Duration::from_nanos(virtual_cursor_ns.saturating_add(rel_start)),
                    end,
                    name: ch.name.clone(),
                });
            }
            segments.push(map_segment(demux, &streams));
            slices.push(Slice {
                segment: i,
                seg_start_ns,
                seg_end_ns: None,
                virtual_start_ns: virtual_cursor_ns,
                duration_ns,
                epoch: i as u64,
            });
            virtual_cursor_ns = virtual_cursor_ns.saturating_add(duration_ns);
        }

        let attachments = merge_attachments(&segments);
        let duration = (virtual_cursor_ns > 0).then(|| Duration::from_nanos(virtual_cursor_ns));
        let stream_count = streams.len();
        Self {
            segments,
            slices,
            streams,
            attachments,
            chapters,
            duration,
            linked: true,
            missing,
            current_slice: 0,
            slice_positioned: false,
            slice_at_start: true,
            emitted_in_slice: vec![false; stream_count],
            past_end_local: vec![],
            last_packet: None,
            last_discard_ns: None,
            last_additions: vec![],
        }
    }

    fn active_segment_index(&self) -> usize {
        self.slices.get(self.current_slice).map_or(0, |s| s.segment)
    }

    fn position_current_slice(&mut self) -> Result<()> {
        let slice = self.slices[self.current_slice];
        let seg = &mut self.segments[slice.segment];
        if slice.seg_start_ns > 0 || seg.dirty {
            seg.demux
                .seek(Duration::from_nanos(slice.seg_start_ns), SeekMode::Keyframe)?;
        }
        seg.dirty = true;
        self.slice_positioned = true;
        self.slice_at_start = true;
        self.emitted_in_slice.fill(false);
        self.past_end_local = vec![false; seg.demux.streams().len()];
        Ok(())
    }
}

impl Demuxer for LinkedMkvDemuxer {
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
        if self.linked {
            None
        } else {
            self.segments[0].demux.start_time()
        }
    }
    fn has_stream_segments(&self) -> bool {
        self.linked
    }
    /// One file's Cues; a linked timeline maps times across segments and gives none.
    fn keyframe_times(&self) -> Option<Vec<Duration>> {
        if self.linked {
            None
        } else {
            self.segments[0].demux.keyframe_times()
        }
    }
    fn packet_stream_info(&self, selected: u32) -> Option<PacketStreamInfo<'_>> {
        if !self.linked {
            return None;
        }
        let last = self.last_packet?;
        if last.canonical_stream != selected {
            return None;
        }
        let slice = self.slices.get(last.slice)?;
        let seg = self.segments.get(slice.segment)?;
        let info = seg.canonical_info.get(selected as usize)?.as_ref()?;
        Some(PacketStreamInfo {
            epoch: slice.epoch,
            info,
            at_start: last.at_start,
        })
    }
    fn video_metadata(&self, stream: u32) -> Option<rpv_core::video_metadata::FrameMetadata> {
        let seg = &self.segments[self.active_segment_index()];
        seg.canonical_to_local
            .get(stream as usize)
            .copied()
            .flatten()
            .and_then(|local| seg.demux.video_metadata(local))
            .or_else(|| self.segments[0].demux.video_metadata(stream))
    }
    fn display_shape(&self, stream: u32) -> Option<[u32; 2]> {
        let seg = &self.segments[self.active_segment_index()];
        seg.canonical_to_local
            .get(stream as usize)
            .copied()
            .flatten()
            .and_then(|local| seg.demux.display_shape(local))
            .or_else(|| self.segments[0].demux.display_shape(stream))
    }
    fn rotation_degrees(&self, stream: u32) -> u16 {
        let seg = &self.segments[self.active_segment_index()];
        seg.canonical_to_local
            .get(stream as usize)
            .copied()
            .flatten()
            .map(|local| seg.demux.rotation_degrees(local))
            .unwrap_or_else(|| self.segments[0].demux.rotation_degrees(stream))
    }
    fn dolby_vision_profile(&self, stream: u32) -> Option<u8> {
        let seg = &self.segments[self.active_segment_index()];
        seg.canonical_to_local
            .get(stream as usize)
            .copied()
            .flatten()
            .and_then(|local| seg.demux.dolby_vision_profile(local))
            .or_else(|| self.segments[0].demux.dolby_vision_profile(stream))
    }
    fn default_frame_duration(&self, stream: u32) -> Option<Duration> {
        let seg = &self.segments[self.active_segment_index()];
        seg.canonical_to_local
            .get(stream as usize)
            .copied()
            .flatten()
            .and_then(|local| seg.demux.default_frame_duration(local))
            .or_else(|| self.segments[0].demux.default_frame_duration(stream))
    }
    fn audio_coding(&self, stream: u32) -> AudioCoding {
        let seg = &self.segments[self.active_segment_index()];
        seg.canonical_to_local
            .get(stream as usize)
            .copied()
            .flatten()
            .map(|local| seg.demux.audio_coding(local))
            .unwrap_or_else(|| self.segments[0].demux.audio_coding(stream))
    }
    fn audio_trim(&self, stream: u32) -> Option<AudioTrim> {
        let seg = &self.segments[self.active_segment_index()];
        seg.canonical_to_local
            .get(stream as usize)
            .copied()
            .flatten()
            .and_then(|local| seg.demux.audio_trim(local))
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
        let seg = &self.segments[self.active_segment_index()];
        seg.canonical_to_local
            .get(stream as usize)
            .copied()
            .flatten()
            .map(|local| seg.demux.is_webm_subtitle(local))
            .unwrap_or_else(|| self.segments[0].demux.is_webm_subtitle(stream))
    }
    fn stream_byte_position(&self) -> Option<u64> {
        (!self.linked).then(|| self.segments[0].demux.byte_position())
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if !self.linked {
            let pkt = self.segments[0].demux.read_packet()?;
            self.last_discard_ns = self.segments[0].demux.packet_discard_padding();
            self.last_additions = self.segments[0].demux.block_additions().to_vec();
            return Ok(pkt);
        }

        loop {
            if self.current_slice >= self.slices.len() {
                self.last_packet = None;
                self.last_discard_ns = None;
                self.last_additions.clear();
                return Ok(None);
            }
            if !self.slice_positioned {
                self.position_current_slice()?;
            }
            let slice = self.slices[self.current_slice];
            let seg = &mut self.segments[slice.segment];
            let Some(mut packet) = seg.demux.read_packet()? else {
                self.current_slice += 1;
                self.slice_positioned = false;
                continue;
            };
            let local_idx = packet.stream as usize;
            let Some(canonical_idx) = seg.local_to_canonical.get(local_idx).copied().flatten()
            else {
                continue;
            };
            let local_tb = seg.demux.streams()[local_idx].time_base;
            let local_kind = seg.demux.streams()[local_idx].kind;
            let local_pre_roll = seg.demux.seek_pre_roll_ns(packet.stream).unwrap_or(0);
            let canonical_tb = self.streams[canonical_idx as usize].time_base;

            let pts_ns = packet.pts.map(|t| ticks_to_ns(t, local_tb));
            let dts_ns = packet.dts.map(|t| ticks_to_ns(t, local_tb));
            let dur_ns = packet.duration.map(|d| ticks_to_ns(d, local_tb));

            // Enforce slice upper bound (ordered chapters).
            if let Some(end_ns) = slice.seg_end_ns {
                let end_i128 = end_ns as i128;
                if let Some(p_ns) = pts_ns
                    && p_ns >= end_i128
                {
                    if let Some(flag) = self.past_end_local.get_mut(local_idx) {
                        *flag = true;
                    }
                    let all_av_done = !seg.av_local.is_empty()
                        && seg.av_local.iter().all(|&idx| {
                            self.past_end_local
                                .get(idx as usize)
                                .copied()
                                .unwrap_or(false)
                        });
                    let far_past = p_ns >= end_i128 + 2_000_000_000;
                    if all_av_done || far_past {
                        self.current_slice += 1;
                        self.slice_positioned = false;
                    }
                    continue;
                }
            }

            // Skip audio/subtitle packets strictly before `seg_start_ns` (beyond audio pre-roll).
            let start_i128 = slice.seg_start_ns as i128;
            if local_kind == StreamKind::Audio
                && let Some(p_ns) = pts_ns
                && p_ns < start_i128 - local_pre_roll as i128
            {
                continue;
            }
            if local_kind == StreamKind::Subtitle
                && let Some(p_ns) = pts_ns
            {
                let end_sub = dur_ns.map_or(p_ns, |d| p_ns.saturating_add(d.max(0)));
                if end_sub < start_i128 {
                    continue;
                }
            }

            let shift_ns = slice.virtual_start_ns as i128 - start_i128;
            packet.stream = canonical_idx;
            packet.pts = pts_ns.map(|p| ns_to_ticks(p + shift_ns, canonical_tb));
            packet.dts = dts_ns.map(|d| ns_to_ticks(d + shift_ns, canonical_tb));
            if local_tb != canonical_tb {
                packet.duration = dur_ns.map(|d| ns_to_ticks(d, canonical_tb));
            }

            let first_for_stream = !self.emitted_in_slice[canonical_idx as usize];
            self.emitted_in_slice[canonical_idx as usize] = true;
            let at_start = self.slice_at_start && first_for_stream;

            self.last_packet = Some(LastPacket {
                slice: self.current_slice,
                canonical_stream: canonical_idx,
                at_start,
            });
            self.last_discard_ns = seg.demux.packet_discard_padding();
            self.last_additions = seg.demux.block_additions().to_vec();
            return Ok(Some(packet));
        }
    }

    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        self.last_packet = None;
        self.last_discard_ns = None;
        self.last_additions.clear();
        if !self.linked {
            return self.segments[0].demux.seek(to, mode);
        }
        let target_ns = to.as_nanos().min(u64::MAX as u128) as u64;
        let idx = self
            .slices
            .iter()
            .rposition(|s| s.virtual_start_ns <= target_ns)
            .unwrap_or(0);
        let slice = self.slices[idx];
        let mut offset_in_slice = target_ns.saturating_sub(slice.virtual_start_ns);
        if slice.duration_ns > 0 && offset_in_slice > slice.duration_ns {
            offset_in_slice = slice.duration_ns;
        }
        let seg_target_ns = slice.seg_start_ns.saturating_add(offset_in_slice);
        let seg = &mut self.segments[slice.segment];
        seg.demux.seek(Duration::from_nanos(seg_target_ns), mode)?;
        seg.dirty = true;

        self.current_slice = idx;
        self.slice_positioned = true;
        self.slice_at_start = offset_in_slice == 0;
        self.emitted_in_slice.fill(false);
        self.past_end_local = vec![false; seg.demux.streams().len()];
        Ok(())
    }
}
