//! Bounded ISO BMFF demuxing: lazy per-track merge, binary-search seek, fragmented runs with
//! `sidx`/`mfra` indexing, multi-segment edit lists, high sample rates, rotation, chapters,
//! and `tx3g`/`wvtt` subtitles.
mod color;
use rpv_core::{
    container::{Input, MAX_ELEMENT, invalid},
    *,
};
use std::{collections::BTreeMap, path::Path, time::Duration};

/// Sample index memory budget: 256 MiB and 16 million samples total across all tracks.
const MAX_SAMPLE_MEMORY: usize = 256 << 20;
const MAX_TOTAL_SAMPLES: usize = 16_000_000;

#[derive(Clone, Copy)]
struct SampleBudget {
    samples_used: usize,
    bytes_used: usize,
}
impl SampleBudget {
    fn new() -> Self {
        Self {
            samples_used: 0,
            bytes_used: 0,
        }
    }
    fn try_reserve(&mut self, count: usize) -> Result<()> {
        let bytes = count
            .checked_mul(std::mem::size_of::<Sample>())
            .ok_or_else(|| invalid("sample memory budget overflow"))?;
        let next_samples = self
            .samples_used
            .checked_add(count)
            .ok_or_else(|| invalid("total sample limit"))?;
        let next_bytes = self
            .bytes_used
            .checked_add(bytes)
            .ok_or_else(|| invalid("sample memory budget overflow"))?;
        if next_samples > MAX_TOTAL_SAMPLES || next_bytes > MAX_SAMPLE_MEMORY {
            return Err(invalid("sample memory budget exceeded"));
        }
        self.samples_used = next_samples;
        self.bytes_used = next_bytes;
        Ok(())
    }
    fn release(&mut self, count: usize) {
        self.samples_used = self.samples_used.saturating_sub(count);
        self.bytes_used = self
            .bytes_used
            .saturating_sub(count.saturating_mul(std::mem::size_of::<Sample>()));
    }
}

#[derive(Clone, Copy)]
struct Atom<'a> {
    kind: [u8; 4],
    data: &'a [u8],
    start: u64,
}
fn be(data: &[u8], at: usize, n: usize) -> Result<u64> {
    let end = at.checked_add(n).ok_or_else(|| invalid("integer offset"))?;
    let b = data
        .get(at..end)
        .ok_or_else(|| invalid("truncated integer"))?;
    Ok(b.iter().fold(0, |v, &b| v << 8 | b as u64))
}
fn u32at(d: &[u8], at: usize) -> Result<u32> {
    Ok(be(d, at, 4)? as u32)
}
fn signed(d: &[u8], at: usize, n: usize) -> Result<i64> {
    let v = be(d, at, n)?;
    Ok(if n == 4 {
        v as u32 as i32 as i64
    } else {
        v as i64
    })
}
fn atoms(mut data: &[u8], mut base: u64) -> Result<Vec<Atom<'_>>> {
    let mut out = Vec::new();
    // Fewer than 8 bytes cannot hold an atom: QuickTime pads lists with a 4-byte zero terminator.
    while data.len() >= 8 {
        let short = be(data, 0, 4)?;
        let kind = data
            .get(4..8)
            .ok_or_else(|| invalid("truncated atom"))?
            .try_into()
            .unwrap();
        let (size, header) = match short {
            0 => (data.len() as u64, 8),
            1 => (be(data, 8, 8)?, 16),
            n => (n, 8),
        };
        if size < header || size > data.len() as u64 {
            return Err(invalid("atom exceeds parent"));
        }
        out.push(Atom {
            kind,
            data: &data[header as usize..size as usize],
            start: base,
        });
        if out.len() > 1_000_000 {
            return Err(invalid("too many atoms"));
        }
        data = &data[size as usize..];
        base = base
            .checked_add(size)
            .ok_or_else(|| invalid("atom offset overflow"))?;
    }
    Ok(out)
}
fn child<'a>(d: &'a [u8], kind: &[u8; 4]) -> Result<&'a [u8]> {
    atoms(d, 0)?
        .into_iter()
        .find(|a| &a.kind == kind)
        .map(|a| a.data)
        .ok_or_else(|| invalid("missing required atom"))
}
fn optional<'a>(d: &'a [u8], kind: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    Ok(atoms(d, 0)?
        .into_iter()
        .find(|a| &a.kind == kind)
        .map(|a| a.data))
}
fn table_slice(d: &[u8], stride: usize) -> Result<&[u8]> {
    let n = u32at(d, 4)? as usize;
    if n > MAX_TOTAL_SAMPLES
        || n.checked_mul(stride)
            .and_then(|v| v.checked_add(8))
            .is_none_or(|v| v > d.len())
    {
        return Err(invalid("table count exceeds data"));
    }
    Ok(&d[8..8 + n * stride])
}
fn sum(a: i64, b: i64) -> Result<i64> {
    a.checked_add(b)
        .ok_or_else(|| invalid("timestamp overflow"))
}
fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}
#[derive(Clone, Copy, Default)]
struct Defaults {
    duration: u32,
    size: u32,
    flags: u32,
}
/// One entry of an `elst` edit list converted to the track's timescale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EditSegment {
    /// Start on the presentation timeline (track timescale ticks).
    timeline_start: i64,
    /// Duration on the presentation timeline (track timescale ticks); 0 means until media end.
    duration: i64,
    /// Start in raw media ticks, or `-1` for an empty edit.
    media_time: i64,
}
#[derive(Clone, Copy)]
struct Sample {
    offset: u64,
    pts: i64,
    dts: i64,
    size: u32,
    duration: u32,
}
#[derive(Clone, Copy, Debug)]
struct FragEntry {
    track_id: u32,
    time_secs: f64,
    moof_offset: u64,
}
struct Track {
    video_metadata: Option<rpv_core::video_metadata::FrameMetadata>,
    dolby_vision_profile: Option<u8>,
    display_shape: Option<[u32; 2]>,
    rotation: u16,
    id: u32,
    info: StreamInfo,
    shift: i64,
    /// Container-declared priming, in media samples.
    trim_start: u64,
    edit_end: Option<i64>,
    /// True only when an edit uses a non-unit playback rate (`media_rate != 0x10000`).
    unsupported_edits: bool,
    /// A non-negative edit list exists; it overrides `iTunSMPB`, as in FFmpeg.
    uses_edit_list: bool,
    edits: Vec<EditSegment>,
    multi_edit: bool,
    samples: Vec<Sample>,
    cursor: usize,
    next_micros: Option<i128>,
    all_keys: bool,
    key_indices: Vec<usize>,
    next_dts: i64,
    defaults: Defaults,
    /// Snapshot of `moov` sample table state so fMP4 `sidx`/`mfra` seeks can reset fragment buffers.
    moov_samples: usize,
    moov_all_keys: bool,
    moov_keys: usize,
    moov_next_dts: i64,
}
impl Track {
    fn sample_micros(dts: i64, den: i64) -> i128 {
        let den = den.max(1) as i128;
        let ticks = dts as i128 * 1_000_000;
        (ticks + if ticks >= 0 { den / 2 } else { -den / 2 }) / den
    }
    fn recompute_next_micros(&mut self) {
        self.next_micros = self
            .samples
            .get(self.cursor)
            .map(|s| Self::sample_micros(s.dts, self.info.time_base.den));
    }
    fn set_cursor(&mut self, pos: usize) {
        self.cursor = pos;
        self.recompute_next_micros();
    }
    fn is_key(&self, idx: usize) -> bool {
        self.all_keys || self.key_indices.binary_search(&idx).is_ok()
    }
    fn push_sample(&mut self, sample: Sample, key: bool) {
        let idx = self.samples.len();
        if self.all_keys {
            if !key {
                self.all_keys = false;
                self.key_indices = (0..idx).collect();
            }
        } else if key {
            self.key_indices.push(idx);
        }
        let update_next = self.cursor == idx;
        self.samples.push(sample);
        if update_next {
            self.recompute_next_micros();
        }
    }
    fn reset_fragments(&mut self, budget: &mut SampleBudget) {
        if self.samples.len() > self.moov_samples {
            budget.release(self.samples.len() - self.moov_samples);
            self.samples.truncate(self.moov_samples);
        }
        self.all_keys = self.moov_all_keys;
        self.key_indices.truncate(self.moov_keys);
        self.next_dts = self.moov_next_dts;
        self.set_cursor(0);
    }
}
pub struct Mp4Demuxer {
    input: Input,
    streams: Vec<StreamInfo>,
    tracks: Vec<Track>,
    duration: Option<Duration>,
    scan: u64,
    scanned: usize,
    moov_end: u64,
    has_mvex: bool,
    /// Sorted, non-overlapping `mdat` payload ranges for O(log M) containment checks.
    media: Vec<(u64, u64)>,
    budget: SampleBudget,
    /// `trex` defaults of every track, kept for dropped tracks so their fragments can be stepped over.
    trex: BTreeMap<u32, Defaults>,
    /// The iTunes `covr` picture, which the player shows for an audio-only file.
    attachments: Vec<Attachment>,
    /// Chapters parsed from `moov/udta/chpl` (Nero Digital chapters).
    chapters: Vec<Chapter>,
    /// FFmpeg's `start_time` when above zero, e.g. after an initial empty edit.
    start: Option<Duration>,
    /// Fragment random-access index from `mfra`/`tfra` and `sidx` boxes.
    frag_index: Vec<FragEntry>,
}
fn header(input: &mut Input, at: u64) -> Result<([u8; 4], u64, u64)> {
    let avail = (input.len - at).min(16) as usize;
    if avail < 8 {
        return Err(invalid("truncated atom"));
    }
    let mut bytes = [0u8; 16];
    input.read_into(at, &mut bytes[..avail])?;
    let short = be(&bytes[..avail], 0, 4)?;
    let (size, prefix) = match short {
        0 => (input.len - at, 8),
        1 => (be(&bytes[..avail], 8, 8)?, 16),
        v => (v, 8),
    };
    if size < prefix {
        return Err(invalid("undersize atom"));
    }
    let end = at
        .checked_add(size)
        .ok_or_else(|| invalid("atom offset overflow"))?;
    let kind: [u8; 4] = bytes[4..8].try_into().unwrap();
    Ok((kind, at + prefix, end))
}
impl Mp4Demuxer {
    /// The player must delegate rate-adjusted edits (`media_rate != 1.0`).
    pub fn has_unsupported_edits(&self) -> bool {
        self.tracks.iter().any(|track| track.unsupported_edits)
    }
    pub fn open(path: &Path) -> Result<Self> {
        Self::parse(Input::open(path)?)
    }
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::parse(Input::memory(data))
    }
    /// Priming trim declared by the track's edit list or `iTunSMPB`.
    pub fn audio_trim(&self, stream: u32) -> Option<AudioTrim> {
        self.tracks
            .iter()
            .find(|track| track.info.index == stream)
            .filter(|track| track.trim_start > 0)
            .map(|track| AudioTrim {
                start: track.trim_start,
                end: None,
            })
    }
    fn insert_media_range(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let pos = self.media.partition_point(|&(a, _)| a < start);
        if pos < self.media.len() && self.media[pos] == (start, end) {
            return;
        }
        self.media.insert(pos, (start, end));
    }
    fn parse(mut input: Input) -> Result<Self> {
        let mut scan = 0;
        let mut media = Vec::new();
        let mut movie = None;
        let mut scanned = 0;
        while scan < input.len {
            let (kind, start, end) = header(&mut input, scan)?;
            scanned += 1;
            if scanned > 1_000_000 {
                return Err(invalid("too many atoms"));
            }
            if &kind == b"mdat" {
                media.push((start, end));
            }
            scan = end.min(input.len);
            if &kind == b"moov" {
                movie = Some(input.read(start, end - start)?);
                break;
            }
        }
        let moov_end = scan;
        let movie = movie.ok_or_else(|| invalid("moov not available yet"))?;
        let mvhd = child(&movie, b"mvhd")?;
        let v = be(mvhd, 0, 1)?;
        if v > 1 {
            return Err(invalid("movie version"));
        }
        let scale = u32at(mvhd, if v == 1 { 20 } else { 12 })?;
        if scale == 0 {
            return Err(invalid("zero movie timescale"));
        }
        let ticks = be(
            mvhd,
            if v == 1 { 24 } else { 16 },
            if v == 1 { 8 } else { 4 },
        )?;
        let mut tracks = Vec::new();
        let mut budget = SampleBudget::new();
        let mut original_index = 0;
        for a in atoms(&movie, 0)? {
            if &a.kind == b"trak" {
                if original_index >= 256 {
                    return Err(invalid("too many tracks"));
                }
                // A track that cannot be read is dropped; the others still play.
                let saved_budget = budget;
                match parse_track(a.data, original_index, scale, &mut budget) {
                    Ok(t) if !tracks.iter().any(|x: &Track| x.id == t.id) => {
                        tracks.push(t);
                    }
                    _ => {
                        budget = saved_budget;
                    }
                }
                original_index += 1;
            }
        }
        if tracks.is_empty() {
            return Err(Error::Unsupported("no supported tracks".into()));
        }
        if let Some(priming) = itunsmpb_priming(&movie) {
            for track in &mut tracks {
                if track.info.kind == StreamKind::Audio
                    && !track.uses_edit_list
                    && track.trim_start == 0
                {
                    track.trim_start = priming;
                }
            }
        }
        let mut trex = BTreeMap::new();
        let mut has_mvex = false;
        if let Some(mvex) = optional(&movie, b"mvex")? {
            has_mvex = true;
            for a in atoms(mvex, 0)? {
                if &a.kind == b"trex" {
                    let defaults = Defaults {
                        duration: u32at(a.data, 12)?,
                        size: u32at(a.data, 16)?,
                        flags: u32at(a.data, 20)?,
                    };
                    trex.insert(u32at(a.data, 4)?, defaults);
                }
            }
        }
        for t in &mut tracks {
            t.defaults = trex.get(&t.id).copied().unwrap_or_default();
        }
        let streams: Vec<_> = tracks.iter().map(|t| t.info.clone()).collect();
        let mut duration =
            (ticks > 0 && ticks != u64::MAX && ticks != u32::MAX as u64).then(|| {
                Duration::new(
                    ticks / scale as u64,
                    ((ticks % scale as u64) * 1_000_000_000 / scale as u64) as u32,
                )
            });
        let start = start_time(&tracks);
        if let (Some(start), Some(end)) = (start, duration) {
            // The movie timeline starts at zero, so its duration is where the file ends.
            duration = Some(end.saturating_sub(start));
        }
        let chapters = parse_chpl(&movie);
        let attachments = covr_picture(&movie).into_iter().collect();

        // For fragmented MP4s, probe trailing `mfro`/`mfra` and any leading `sidx` boxes
        // immediately after `moov` (without touching any `moof` boxes during `open`).
        let mut frag_index = Vec::new();
        if has_mvex {
            probe_mfra(&mut input, &tracks, &mut frag_index);
            probe_leading_sidx(&mut input, moov_end, &tracks, &mut frag_index);
        }

        Ok(Self {
            input,
            streams,
            tracks,
            duration,
            scan,
            scanned,
            moov_end,
            has_mvex,
            media,
            budget,
            trex,
            attachments,
            chapters,
            start,
            frag_index,
        })
    }
    /// Read one top-level header, never the media payload. Fragment indexes are built on demand.
    fn scan_next(&mut self) -> bool {
        if self.scan >= self.input.len || self.scanned >= 1_000_000 {
            return false;
        }
        let at = self.scan;
        let Ok((kind, start, end)) = header(&mut self.input, at) else {
            self.scan = self.input.len;
            return false;
        };
        self.scan = end.min(self.input.len);
        self.scanned += 1;
        if &kind == b"mdat" {
            self.insert_media_range(start, end);
        } else if &kind == b"sidx"
            && let Ok(data) = self.input.read(start, end - start)
        {
            parse_sidx(&data, end, &self.tracks, &mut self.frag_index);
        } else if &kind == b"moof"
            && let Ok(data) = self.input.read(start, end - start)
        {
            // An invalid fragment is isolated; previously indexed media remains playable.
            let _ = parse_fragment(
                &data,
                start,
                at,
                &mut self.tracks,
                &self.trex,
                &mut self.budget,
            );
        }
        true
    }
    /// Attempts a direct `O(log F)` jump via `sidx`/`mfra` to the fragment containing `target`,
    /// avoiding a linear scan through preceding fragments. Returns true if it jumped.
    fn try_jump_fragment(&mut self, anchor_slot: usize, target: f64) -> bool {
        if !self.has_mvex || self.frag_index.is_empty() {
            return false;
        }
        let anchor_id = self.tracks[anchor_slot].id;
        let anchor_tb = self.tracks[anchor_slot].info.time_base;
        // If the currently loaded contiguous samples already cover `target`, seek in memory.
        if let (Some(first), Some(last)) = (
            self.tracks[anchor_slot].samples.first(),
            self.tracks[anchor_slot].samples.last(),
        ) {
            let first_s = seconds(first.pts, anchor_tb);
            let last_s = seconds(last.pts, anchor_tb);
            if target >= first_s && target <= last_s {
                return false;
            }
        }
        let mut entries: Vec<FragEntry> = self
            .frag_index
            .iter()
            .copied()
            .filter(|e| e.track_id == anchor_id)
            .collect();
        if entries.is_empty() {
            entries = self.frag_index.clone();
        }
        entries.sort_by(|a, b| {
            a.time_secs
                .total_cmp(&b.time_secs)
                .then_with(|| a.moof_offset.cmp(&b.moof_offset))
        });
        entries.dedup_by_key(|e| e.moof_offset);
        if entries.is_empty() {
            return false;
        }
        let pos = entries.partition_point(|e| e.time_secs <= target);
        let mut idx = pos.saturating_sub(1);

        // Verify the target `moof` carries `tfdt` so decode timestamps remain exact after jumping.
        let moof_offset = entries[idx].moof_offset;
        if !moof_has_tfdt(&mut self.input, moof_offset) {
            return false;
        }
        loop {
            let off = entries[idx].moof_offset;
            for t in &mut self.tracks {
                t.reset_fragments(&mut self.budget);
            }
            self.scan = off;
            self.scanned = 0;
            // Parse at least one `moof` (and its adjacent `mdat`).
            let before = self.tracks[anchor_slot].samples.len();
            while self.tracks[anchor_slot].samples.len() == before && self.scan_next() {}
            // If `tfra`/`sidx` time differed from shifted PTS by a B-frame/edit offset and landed
            // slightly past `target`, step back one fragment entry.
            if let Some(first) = self.tracks[anchor_slot].samples.first()
                && seconds(first.pts, anchor_tb) > target
                && idx > 0
                && moof_has_tfdt(&mut self.input, entries[idx - 1].moof_offset)
            {
                idx -= 1;
                continue;
            }
            break;
        }
        true
    }
}
impl Demuxer for Mp4Demuxer {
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
    fn rotation_degrees(&self, stream: u32) -> u16 {
        self.tracks
            .iter()
            .find(|t| t.info.index == stream)
            .map_or(0, |t| t.rotation)
    }
    fn dolby_vision_profile(&self, stream: u32) -> Option<u8> {
        self.tracks
            .iter()
            .find(|t| t.info.index == stream)?
            .dolby_vision_profile
    }
    /// Sync samples of the track `seek` anchors on. A fragmented file indexes them lazily, and a
    /// track of all keyframes already seeks exactly at no cost: both answer `None`.
    fn keyframe_times(&self) -> Option<Vec<Duration>> {
        if self.has_mvex {
            return None;
        }
        let track = [StreamKind::Video, StreamKind::Audio]
            .iter()
            .find_map(|kind| self.tracks.iter().find(|t| t.info.kind == *kind))?;
        if track.all_keys {
            return None;
        }
        let tb = track.info.time_base;
        if tb.num <= 0 || tb.den <= 0 {
            return None;
        }
        // Rounded up, so `seek` back to this time finds this very sample.
        let mut times: Vec<_> = track
            .key_indices
            .iter()
            .filter_map(|&i| u128::try_from(track.samples.get(i)?.pts).ok())
            .map(|pts| {
                let ns = (pts * tb.num as u128 * 1_000_000_000).div_ceil(tb.den as u128);
                Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX))
            })
            .collect();
        times.sort_unstable();
        times.dedup();
        (!times.is_empty()).then_some(times)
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
    }
    fn audio_trim(&self, stream: u32) -> Option<AudioTrim> {
        Mp4Demuxer::audio_trim(self, stream)
    }
    fn audio_presentation_end(&self, stream: u32) -> Option<i64> {
        self.tracks
            .iter()
            .find(|t| t.info.index == stream)
            .and_then(|t| t.edit_end)
    }
    /// Lazy `O(num_tracks)` merge across per-track sample tables. Prefers nearby file positions,
    /// switching to DTS when streams diverge by over a second.
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            while self.tracks.iter().all(|t| t.cursor >= t.samples.len()) && self.scan_next() {}
            let mut best: Option<(usize, Sample, i128)> = None;
            for (i, t) in self.tracks.iter().enumerate() {
                if let Some(micros) = t.next_micros {
                    let s = t.samples[t.cursor];
                    let choose = best.is_none_or(|(_, b, time)| {
                        let gap = micros.abs_diff(time);
                        (gap <= 1_000_000 && s.offset < b.offset)
                            || (gap > 1_000_000 && micros < time)
                    });
                    if choose {
                        best = Some((i, s, micros));
                    }
                }
            }
            let Some((slot, s, _)) = best else {
                return Ok(None);
            };
            let sample_idx = self.tracks[slot].cursor;
            self.tracks[slot].set_cursor(sample_idx + 1);
            let key = self.tracks[slot].is_key(sample_idx);
            let stream = self.tracks[slot].info.index;

            let Some(end) = s
                .offset
                .checked_add(s.size as u64)
                .filter(|&e| e <= self.input.len)
            else {
                continue;
            };
            if s.size as u64 > MAX_ELEMENT {
                continue;
            }
            let inside = |media: &[(u64, u64)]| {
                let i = media.partition_point(|&(a, _)| a <= s.offset);
                i > 0 && end <= media[i - 1].1
            };
            while !inside(&self.media) && self.scan < self.input.len {
                if !self.scan_next() {
                    break;
                }
            }
            if !inside(&self.media) {
                continue;
            }
            let Ok(data) = self.input.read(s.offset, s.size as u64) else {
                continue;
            };
            if !valid_sample(&data, &self.tracks[slot].info) {
                continue;
            }
            return Ok(Some(Packet {
                stream,
                pts: Some(s.pts),
                dts: Some(s.dts),
                duration: Some(i64::from(s.duration)),
                keyframe: key,
                data,
            }));
        }
    }
    /// `O(log N)` binary-search seek across per-track sample tables (with direct `sidx`/`mfra`
    /// fragment jump for fragmented MP4s).
    fn seek(&mut self, to: Duration, _: SeekMode) -> Result<()> {
        let anchor_slot = self
            .tracks
            .iter()
            .position(|t| t.info.kind == StreamKind::Video)
            .or_else(|| {
                self.tracks
                    .iter()
                    .position(|t| t.info.kind == StreamKind::Audio)
            })
            .ok_or_else(|| Error::Unsupported("seek requires a video or audio track".into()))?;
        let anchor_tb = self.tracks[anchor_slot].info.time_base;
        let target = to.as_secs_f64();

        // Try direct fMP4 random-access jump via `sidx`/`mfra` before falling back to linear scan.
        let jumped = self.try_jump_fragment(anchor_slot, target);
        if !jumped && self.has_mvex {
            // If we previously jumped forward and now seek before our loaded buffer without an
            // index entry, rewind to `moov_end` so linear scan can reach earlier fragments.
            if let Some(first) = self.tracks[anchor_slot].samples.first()
                && seconds(first.pts, anchor_tb) > target
                && self.scan > self.moov_end
            {
                for t in &mut self.tracks {
                    t.reset_fragments(&mut self.budget);
                }
                self.scan = self.moov_end;
                self.scanned = 0;
            }
        }

        // Index fragments until the anchor track has a sample at or past `target`.
        let mut checked = 0usize;
        while !self.tracks[anchor_slot].samples[checked..]
            .iter()
            .any(|s| seconds(s.pts, anchor_tb) >= target)
        {
            checked = self.tracks[anchor_slot].samples.len();
            if !self.scan_next() {
                break;
            }
        }

        // Binary search for the latest sync sample in `anchor_slot` with `pts <= target`.
        let anchor = &self.tracks[anchor_slot];
        let key_idx =
            find_sync_sample(anchor, target).ok_or_else(|| invalid("no video sync sample"))?;
        let key_time = seconds(anchor.samples[key_idx].pts, anchor_tb);

        // Position every track in O(log N).
        for (slot, t) in self.tracks.iter_mut().enumerate() {
            if slot == anchor_slot {
                t.set_cursor(key_idx);
                continue;
            }
            let tb = t.info.time_base;
            if t.samples.is_empty() {
                t.set_cursor(0);
                continue;
            }
            if t.info.kind == StreamKind::Video && !t.all_keys {
                t.set_cursor(find_sync_sample(t, key_time).unwrap_or(0));
            } else if t.info.kind == StreamKind::Subtitle {
                // Include cues that started before `key_time` and are still active at `key_time`.
                let pos = t.samples.partition_point(|s| {
                    seconds(s.pts.saturating_add(i64::from(s.duration)), tb) <= key_time
                });
                t.set_cursor(pos);
            } else {
                // First sample with `pts >= key_time` (binary search over monotonic audio/sample timeline).
                let pos = t.samples.partition_point(|s| seconds(s.pts, tb) < key_time);
                t.set_cursor(pos);
            }
        }
        Ok(())
    }
}

/// Finds the sync sample index with the greatest `pts <= target` in `O(log N)`, falling back
/// to the earliest sync sample if every sync sample is after `target`.
fn find_sync_sample(track: &Track, target: f64) -> Option<usize> {
    let tb = track.info.time_base;
    if track.samples.is_empty() {
        return None;
    }
    if track.all_keys {
        let len = track.samples.len();
        let pos = track
            .samples
            .partition_point(|s| seconds(s.dts, tb) <= target);
        let lo = pos.saturating_sub(16);
        let hi = (pos + 16).min(len);
        let best = (lo..hi)
            .filter(|&i| seconds(track.samples[i].pts, tb) <= target)
            .max_by_key(|&i| track.samples[i].pts);
        return best.or(Some(0));
    }
    if track.key_indices.is_empty() {
        return None;
    }
    let pos = track
        .key_indices
        .partition_point(|&i| seconds(track.samples[i].dts, tb) <= target);
    let lo = pos.saturating_sub(4);
    let hi = (pos + 4).min(track.key_indices.len());
    let best = track.key_indices[lo..hi]
        .iter()
        .copied()
        .filter(|&i| seconds(track.samples[i].pts, tb) <= target)
        .max_by_key(|&i| track.samples[i].pts);
    best.or_else(|| track.key_indices.first().copied())
}

/// FFmpeg's table (libavformat/isom.c); empty entries mean no ISO equivalent.
const MAC_LANGUAGES: [&str; 139] = [
    "eng", "fra", "ger", "ita", "dut", "sve", "spa", "dan", "por", "nor", "heb", "jpn", "ara",
    "fin", "gre", "ice", "mlt", "tur", "hr ", "chi", "urd", "hin", "tha", "kor", "lit", "pol",
    "hun", "est", "lav", "smi", "fo ", "per", "rus", "chi", "", "iri", "alb", "ron", "ces", "slk",
    "slv", "yid", "sr ", "mac", "bul", "ukr", "bel", "uzb", "kaz", "aze", "aze", "arm", "geo",
    "mol", "kir", "tgk", "tuk", "mon", "", "pus", "kur", "kas", "snd", "tib", "nep", "san", "mar",
    "ben", "asm", "guj", "pa ", "ori", "mal", "kan", "tam", "tel", "sin", "bur", "khm", "lao",
    "vie", "ind", "tgl", "may", "may", "amh", "tir", "orm", "som", "swa", "kin", "run", "nya",
    "mlg", "epo", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "",
    "", "", "", "", "", "", "", "", "", "", "", "", "", "wel", "baq", "cat", "lat", "que", "grn",
    "aym", "tat", "uig", "dzo", "jav",
];
fn seconds(ticks: i64, base: Rational) -> f64 {
    ticks as f64 * base.num as f64 / base.den.max(1) as f64
}

/// Reads the clockwise display rotation (`0`, `90`, `180`, or `270` degrees) from the `tkhd`
/// 3×3 transformation matrix (ISO/IEC 14496-12 §8.3.2).
fn tkhd_rotation(tkhd: &[u8], version: u64) -> u16 {
    let off = if version == 1 { 52 } else { 40 };
    let (Ok(a), Ok(b), Ok(c), Ok(d)) = (
        signed(tkhd, off, 4),
        signed(tkhd, off + 4, 4),
        signed(tkhd, off + 12, 4),
        signed(tkhd, off + 16, 4),
    ) else {
        return 0;
    };
    let scale0 = (a as f64).hypot(b as f64);
    let scale1 = (c as f64).hypot(d as f64);
    if scale0 == 0.0 || scale1 == 0.0 {
        return 0;
    }
    let angle = (b as f64 / scale0).atan2(a as f64 / scale0).to_degrees();
    let quad = (angle.rem_euclid(360.0) / 90.0).round() as u16 % 4;
    quad * 90
}

fn parse_track(
    data: &[u8],
    index: u32,
    movie_scale: u32,
    budget: &mut SampleBudget,
) -> Result<Track> {
    let tkhd = child(data, b"tkhd")?;
    let tkhd_version = be(tkhd, 0, 1)?;
    if tkhd_version > 1 {
        return Err(invalid("track version"));
    }
    let id = u32at(tkhd, if tkhd_version == 1 { 20 } else { 12 })?;
    let mdia = child(data, b"mdia")?;
    let mdhd = child(mdia, b"mdhd")?;
    let version = be(mdhd, 0, 1)?;
    if version > 1 {
        return Err(invalid("media version"));
    }
    let scale = u32at(mdhd, if version == 1 { 20 } else { 12 })?;
    if scale == 0 {
        return Err(invalid("zero timescale"));
    }
    let lang = be(mdhd, if version == 1 { 32 } else { 20 }, 2)?;
    let language = match lang {
        0x400.. if lang != 0x7fff => Some(
            [10, 5, 0]
                .iter()
                .map(|&shift| (((lang >> shift) & 31) as u8 + 0x60) as char)
                .collect(),
        ),
        // QuickTime files may carry a Macintosh language code instead of packed ISO 639-2.
        _ => MAC_LANGUAGES
            .get(lang as usize)
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string()),
    };
    let handler = child(mdia, b"hdlr")?;
    let kind = match handler.get(8..12) {
        Some(b"vide") => StreamKind::Video,
        Some(b"soun") => StreamKind::Audio,
        Some(b"subt" | b"text" | b"sbtl") => StreamKind::Subtitle,
        _ => return Err(Error::Unsupported("track handler".into())),
    };
    let rotation = if kind == StreamKind::Video {
        tkhd_rotation(tkhd, tkhd_version)
    } else {
        0
    };
    let mut info = StreamInfo {
        index,
        kind,
        codec: Codec::Other(String::new()),
        time_base: Rational {
            num: 1,
            den: scale as i64,
        },
        language,
        title: None,
        default: be(tkhd, 1, 3)? & 1 != 0,
        forced: false,
        extradata: vec![],
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    };
    let stbl = child(child(mdia, b"minf")?, b"stbl")?;
    let mut video_metadata = None;
    let mut dolby_vision_profile = None;
    let mut display_shape = None;
    parse_description(
        child(stbl, b"stsd")?,
        scale,
        &mut info,
        &mut video_metadata,
        &mut dolby_vision_profile,
        &mut display_shape,
    )?;

    let mut shift = 0i64;
    let mut trim_start = 0u64;
    let mut edit_end = None;
    let mut unsupported_edits = false;
    let mut uses_edit_list = false;
    let mut edits = Vec::new();
    let mut multi_edit = false;
    if let Some(edts) = optional(data, b"edts")? {
        let elst = child(edts, b"elst")?;
        let v = be(elst, 0, 1)?;
        if v > 1 {
            return Err(invalid("edit version"));
        }
        let n = if v == 1 { 8 } else { 4 };
        let stride = if v == 1 { 20 } else { 12 };
        let rows = table_slice(elst, stride)?;
        let mut media_segments = 0usize;
        let mut timeline_pos = 0i64;
        for row in rows.chunks_exact(stride) {
            let raw_dur = be(row, 0, n)?;
            let media_time = signed(row, n, n)?;
            if be(row, n * 2, 4)? != 0x10000 {
                unsupported_edits = true;
            }
            let dur_ticks = if media_time == -1 {
                (raw_dur as u128 * scale as u128 / movie_scale as u128).min(i64::MAX as u128) as i64
            } else {
                media_segments += 1;
                ((raw_dur as u128 * scale as u128 + movie_scale as u128 / 2) / movie_scale as u128)
                    .min(i64::MAX as u128) as i64
            };
            edits.push(EditSegment {
                timeline_start: timeline_pos,
                duration: dur_ticks,
                media_time,
            });
            timeline_pos = sum(timeline_pos, dur_ticks)?;
        }
        multi_edit = media_segments > 1 && !unsupported_edits;
        // Single-segment (or resilient rate-adjusted) edit computation matches FFmpeg directly.
        if !multi_edit {
            for &seg in &edits {
                if seg.media_time == -1 {
                    shift = sum(shift, seg.duration)?;
                } else if seg.media_time >= 0 {
                    uses_edit_list = true;
                    if info.kind == StreamKind::Audio && !unsupported_edits {
                        edit_end = Some(sum(shift, seg.duration)?);
                    }
                    trim_start = if info.kind == StreamKind::Audio {
                        ((seg.media_time as u128 * info.sample_rate as u128 + scale as u128 / 2)
                            / scale as u128)
                            .min(u64::MAX as u128) as u64
                    } else {
                        0
                    };
                    shift = sum(shift, -seg.media_time)?;
                    break;
                }
            }
        } else {
            uses_edit_list = true;
            if let Some(first_media) = edits.iter().find(|e| e.media_time >= 0)
                && info.kind == StreamKind::Audio
            {
                trim_start = ((first_media.media_time as u128 * info.sample_rate as u128
                    + scale as u128 / 2)
                    / scale as u128)
                    .min(u64::MAX as u128) as u64;
                edit_end = Some(timeline_pos);
            }
        }
    }
    let mut track = Track {
        video_metadata,
        dolby_vision_profile,
        display_shape,
        rotation,
        id,
        info,
        shift,
        trim_start,
        edit_end,
        unsupported_edits,
        uses_edit_list,
        edits,
        multi_edit,
        samples: Vec::new(),
        cursor: 0,
        next_micros: None,
        all_keys: true,
        key_indices: Vec::new(),
        next_dts: 0,
        defaults: Defaults::default(),
        moov_samples: 0,
        moov_all_keys: true,
        moov_keys: 0,
        moov_next_dts: 0,
    };
    parse_samples(stbl, &mut track, budget)?;
    if track.multi_edit && !track.samples.is_empty() {
        apply_multi_edits(&mut track, budget)?;
    }
    track.recompute_next_micros();
    track.moov_samples = track.samples.len();
    track.moov_all_keys = track.all_keys;
    track.moov_keys = track.key_indices.len();
    track.moov_next_dts = track.next_dts;
    Ok(track)
}

/// Expands a track's raw sample list through a multi-segment `elst` (cuts, gaps, and repeats),
/// backing up to the preceding video sync sample whenever a cut starts mid-GOP.
fn apply_multi_edits(track: &mut Track, budget: &mut SampleBudget) -> Result<()> {
    let raw_samples = std::mem::take(&mut track.samples);
    let raw_all_keys = track.all_keys;
    let raw_keys = std::mem::take(&mut track.key_indices);
    budget.release(raw_samples.len());

    let is_raw_key = |idx: usize| raw_all_keys || raw_keys.binary_search(&idx).is_ok();
    let mut out_samples = Vec::new();
    let mut out_keys = Vec::new();
    let mut out_all_keys = true;
    let mut prev_end_idx: Option<usize> = None;

    for &seg in &track.edits {
        if seg.media_time < 0 {
            continue;
        }
        let seg_start = seg.media_time;
        let seg_end = if seg.duration > 0 {
            seg.media_time.saturating_add(seg.duration)
        } else {
            i64::MAX
        };
        let seg_shift = seg.timeline_start.saturating_sub(seg.media_time);

        // Locate the first raw sample overlapping `[seg_start, seg_end)`.
        let Some(first_media) = raw_samples.iter().position(|s| {
            let end = s.pts.saturating_add(i64::from(s.duration));
            s.pts >= seg_start || (s.duration > 0 && end > seg_start)
        }) else {
            prev_end_idx = None;
            continue;
        };
        if raw_samples[first_media].pts >= seg_end {
            prev_end_idx = None;
            continue;
        }
        // For video cuts that do not continue immediately from the previous segment, back up
        // to the latest keyframe at or before `first_media` so decode starts cleanly.
        let mut start_idx = first_media;
        if track.info.kind == StreamKind::Video
            && !raw_all_keys
            && prev_end_idx != Some(first_media)
            && !is_raw_key(first_media)
        {
            let pos = raw_keys.partition_point(|&k| k <= first_media);
            if pos > 0 {
                start_idx = raw_keys[pos - 1];
            }
        }
        let mut end_idx = first_media;
        while end_idx < raw_samples.len() {
            let s = raw_samples[end_idx];
            if s.pts >= seg_end && s.dts >= seg_end {
                break;
            }
            end_idx += 1;
        }
        let emit_indices: Vec<usize> = (start_idx..end_idx)
            .filter(|&i| i < first_media || raw_samples[i].pts < seg_end)
            .collect();
        budget.try_reserve(emit_indices.len())?;
        for i in emit_indices {
            let mut s = raw_samples[i];
            s.pts = sum(s.pts, seg_shift)?;
            s.dts = sum(s.dts, seg_shift)?;
            let key = is_raw_key(i);
            let out_idx = out_samples.len();
            if out_all_keys {
                if !key {
                    out_all_keys = false;
                    out_keys = (0..out_idx).collect();
                }
            } else if key {
                out_keys.push(out_idx);
            }
            out_samples.push(s);
        }
        prev_end_idx = Some(end_idx);
    }

    track.samples = out_samples;
    track.all_keys = out_all_keys;
    track.key_indices = out_keys;
    Ok(())
}

/// Items of every `moov/udta/meta/ilst` list (`meta` with or without its full-box header).
fn ilst_items(movie: &[u8]) -> Vec<Atom<'_>> {
    let mut out = Vec::new();
    for udta in atoms(movie, 0).unwrap_or_default() {
        if &udta.kind != b"udta" {
            continue;
        }
        for meta in atoms(udta.data, 0).unwrap_or_default() {
            if &meta.kind != b"meta" {
                continue;
            }
            let lists = [
                optional(meta.data, b"ilst").ok().flatten(),
                meta.data
                    .get(4..)
                    .and_then(|rest| optional(rest, b"ilst").ok().flatten()),
            ];
            for ilst in lists.into_iter().flatten() {
                out.extend(atoms(ilst, 0).unwrap_or_default());
            }
        }
    }
    out
}

/// Parses Nero Digital chapters from `moov/udta/chpl`.
/// Timestamps are stored in 100-nanosecond units (`10_000_000` ticks/s).
fn parse_chpl(movie: &[u8]) -> Vec<Chapter> {
    let mut chapters = Vec::new();
    for udta in atoms(movie, 0).unwrap_or_default() {
        if &udta.kind != b"udta" {
            continue;
        }
        let Ok(Some(chpl)) = optional(udta.data, b"chpl") else {
            continue;
        };
        if chpl.len() < 5 {
            continue;
        }
        let version = chpl[0];
        let (count, mut at) = if version == 1 {
            if chpl.len() < 9 {
                continue;
            }
            (chpl[8] as usize, 9usize)
        } else if version == 0 {
            if chpl[4] != 0 {
                (chpl[4] as usize, 5usize)
            } else if chpl.len() >= 8 {
                let c = u32at(chpl, 4).unwrap_or(0) as usize;
                (c.min(4096), 8usize)
            } else {
                continue;
            }
        } else {
            continue;
        };
        for _ in 0..count.min(4096) {
            if at + 9 > chpl.len() {
                break;
            }
            let Ok(start_100ns) = be(chpl, at, 8) else {
                break;
            };
            let name_len = chpl[at + 8] as usize;
            at += 9;
            let Some(name_bytes) = chpl.get(at..at + name_len) else {
                break;
            };
            at += name_len;
            let name = String::from_utf8_lossy(name_bytes)
                .trim_end_matches('\0')
                .to_owned();
            chapters.push(Chapter {
                start: Duration::from_nanos(start_100ns.saturating_mul(100)),
                end: None,
                name,
            });
        }
        if !chapters.is_empty() {
            break;
        }
    }
    chapters.sort_by_key(|c| c.start);
    chapters
}

/// Priming samples declared by an Apple `iTunSMPB` string inside `moov/udta/meta/ilst`.
fn itunsmpb_priming(movie: &[u8]) -> Option<u64> {
    for item in ilst_items(movie) {
        if &item.kind != b"----" {
            continue;
        }
        let Ok(fields) = atoms(item.data, 0) else {
            continue;
        };
        let mut name = None;
        let mut data = None;
        for child in fields {
            match &child.kind {
                b"name" => {
                    let start = if child.data.len() >= 4 { 4 } else { 0 };
                    name = child.data.get(start..);
                }
                b"data" => {
                    let start = if child.data.len() >= 8 { 8 } else { 0 };
                    data = child.data.get(start..);
                }
                _ => {}
            }
        }
        if name != Some(b"iTunSMPB".as_slice()) {
            continue;
        }
        let Some(text) = data.and_then(|data| std::str::from_utf8(data).ok()) else {
            continue;
        };
        let mut fields = text.split_whitespace();
        if fields.next().is_some()
            && let Some(priming) = fields.next()
        {
            return u64::from_str_radix(priming, 16).ok();
        }
    }
    None
}

/// The first picture of the iTunes `covr` item: `data` atoms whose payload follows the
/// 4 byte type and 4 byte locale.
fn covr_picture(movie: &[u8]) -> Option<Attachment> {
    ilst_items(movie)
        .into_iter()
        .filter(|item| &item.kind == b"covr")
        .flat_map(|item| atoms(item.data, 0).unwrap_or_default())
        .filter(|data| &data.kind == b"data")
        .find_map(|data| rpv_core::cover::attachment(data.data.get(8..)?))
}

/// Standard MPEG-4 AudioSpecificConfig sampling frequency table (ISO/IEC 14496-3).
const AAC_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

/// Parses the output sampling rate from an MPEG-4 `AudioSpecificConfig` (including explicit
/// 24-bit rates > 65535 Hz such as 192 kHz, standard 96/88.2 kHz indices, and SBR extensions).
fn aac_sample_rate(asc: &[u8]) -> Option<u32> {
    let mut bit_pos = 0usize;
    let total_bits = asc.len() * 8;
    let read_bits = |pos: &mut usize, n: usize| -> Option<u32> {
        if *pos + n > total_bits || n > 32 {
            return None;
        }
        let mut val = 0u32;
        for _ in 0..n {
            let byte = asc[*pos / 8];
            let bit = (byte >> (7 - (*pos % 8))) & 1;
            val = (val << 1) | u32::from(bit);
            *pos += 1;
        }
        Some(val)
    };
    let mut aot = read_bits(&mut bit_pos, 5)?;
    if aot == 31 {
        aot = 32 + read_bits(&mut bit_pos, 6)?;
    }
    let idx = read_bits(&mut bit_pos, 4)?;
    let mut rate = if idx == 15 {
        read_bits(&mut bit_pos, 24)?
    } else {
        *AAC_RATES.get(idx as usize)?
    };
    let _chan = read_bits(&mut bit_pos, 4)?;
    if aot == 5 || aot == 29 {
        let ext_idx = read_bits(&mut bit_pos, 4)?;
        rate = if ext_idx == 15 {
            read_bits(&mut bit_pos, 24)?
        } else {
            *AAC_RATES.get(ext_idx as usize)?
        };
    } else if asc.len() >= 5 && asc[2] == 0x56 && asc[3] == 0xe5 && (asc[4] & 0x80) != 0 {
        let ext_idx = ((asc[4] >> 3) & 0x0f) as usize;
        if let Some(&ext_rate) = AAC_RATES.get(ext_idx) {
            rate = ext_rate;
        }
    }
    (rate > 0).then_some(rate)
}

fn parse_description(
    data: &[u8],
    mdhd_scale: u32,
    info: &mut StreamInfo,
    metadata: &mut Option<rpv_core::video_metadata::FrameMetadata>,
    dolby_vision_profile: &mut Option<u8>,
    display_shape: &mut Option<[u32; 2]>,
) -> Result<()> {
    // With several descriptions the first one decides the codec, as most players do.
    let list = atoms(
        data.get(8..).ok_or_else(|| invalid("sample description"))?,
        0,
    )?;
    let a = *list
        .first()
        .ok_or_else(|| invalid("no sample description"))?;
    // PCM sample entries keep the real depth in the sample entry itself; `lpcm` also carries
    // the signed/float/endianness flags in the QuickTime v2 extension.
    let mut audio_version = 0u16;
    let mut audio_depth = 0u16;
    let mut audio_flags = 0u32;
    if info.kind == StreamKind::Audio {
        audio_version = be(a.data, 8, 2)? as u16;
        if audio_version == 2 {
            audio_depth = be(a.data, 48, 4)? as u16;
            audio_flags = u32at(a.data, 52)?;
        } else {
            audio_depth = be(a.data, 18, 2)? as u16;
        }
    }
    info.codec = match &a.kind {
        b"avc1" | b"avc3" | b"dva1" | b"dvav" => Codec::H264,
        b"hev1" | b"hvc1" | b"dvh1" | b"dvhe" => Codec::Hevc,
        b"av01" | b"dav1" => Codec::Av1,
        b"vp09" => Codec::Vp9,
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => Codec::ProRes,
        b"AVdn" | b"AVdh" => Codec::Other("dnxhd".into()),
        b"mp4a" => Codec::Aac,
        b"mp4v" => Codec::Mpeg4Asp,
        b"jpeg" if info.kind == StreamKind::Video => Codec::Other("mjpeg".into()),
        b"ac-3" => Codec::Ac3,
        b"ec-3" => Codec::Eac3,
        b"Opus" => Codec::Opus,
        b"fLaC" => Codec::Flac,
        b"alac" => Codec::Alac,
        b"samr" => Codec::Other("amr_nb".into()),
        b"sawb" => Codec::Other("amr_wb".into()),
        b"twos" => pcm_by_depth(audio_depth, true)?,
        b"sowt" => pcm_by_depth(audio_depth, false)?,
        b"in24" => Codec::Other("pcm_s24be".into()),
        b"in32" => Codec::Other("pcm_s32be".into()),
        b"fl32" => Codec::Other("pcm_f32be".into()),
        b"fl64" => Codec::Other("pcm_f64be".into()),
        b"raw " => {
            if audio_depth == 16 {
                Codec::Other("pcm_s16be".into())
            } else {
                Codec::Other("pcm_u8".into())
            }
        }
        b"lpcm" => lpcm_codec(audio_depth, audio_flags)?,
        b"tx3g" => Codec::MovText,
        b"wvtt" => Codec::WebVtt,
        _ => return Err(Error::Unsupported("sample entry codec".into())),
    };
    let start = match info.kind {
        StreamKind::Video => {
            info.width = be(a.data, 24, 2)? as u32;
            info.height = be(a.data, 26, 2)? as u32;
            78
        }
        StreamKind::Audio => {
            if audio_version == 2 {
                // QuickTime v2 keeps placeholders in the v0 fields: the real rate is a float64.
                info.sample_rate = f64::from_bits(be(a.data, 32, 8)?) as u32;
                info.channels = u32at(a.data, 40)? as u16;
            } else {
                info.channels = be(a.data, 16, 2)? as u16;
                info.sample_rate = u32at(a.data, 24)? >> 16;
            }
            match audio_version {
                0 => 28,
                1 => 44,
                2 => 64,
                _ => return Err(Error::Unsupported("audio sample entry version".into())),
            }
        }
        StreamKind::Subtitle => {
            if &a.kind == b"wvtt" {
                if let Some(children) = a.data.get(8..)
                    && let Ok(list) = atoms(children, 0)
                {
                    for c in list {
                        if &c.kind == b"vttC" {
                            info.extradata = c.data.to_vec();
                            break;
                        }
                    }
                }
            } else if &a.kind == b"tx3g"
                && let Some(extra) = a.data.get(8..)
            {
                info.extradata = extra.to_vec();
            }
            return Ok(());
        }
    };
    // 3GPP TS 26.244 fixes the AMR sample entry's channel count at 2 and its rate field is
    // not authoritative; FFmpeg's reader forces mono at the codec's rate.
    match &a.kind {
        b"samr" => (info.channels, info.sample_rate) = (1, 8000),
        b"sawb" => (info.channels, info.sample_rate) = (1, 16000),
        _ => {}
    }
    let children = a
        .data
        .get(start..)
        .ok_or_else(|| invalid("truncated sample entry"))?;
    let mut has_srat = false;
    for c in atoms(children, 0)? {
        color::update(&c.kind, c.data, metadata);
        match &c.kind {
            b"avcC" | b"hvcC" | b"av1C" => info.extradata = c.data.to_vec(),
            b"dvcC" | b"dvvC" | b"dvwC" if c.data.len() >= 4 => {
                *dolby_vision_profile = Some((c.data[2] >> 1) & 0x7f);
            }
            b"pasp" if info.kind == StreamKind::Video && c.data.len() >= 8 => {
                if let (Ok(h_sp), Ok(v_sp)) = (u32at(c.data, 0), u32at(c.data, 4))
                    && h_sp > 0
                    && v_sp > 0
                    && h_sp != v_sp
                    && info.width > 0
                    && info.height > 0
                {
                    let mut dw = u64::from(info.width) * u64::from(h_sp);
                    let mut dh = u64::from(info.height) * u64::from(v_sp);
                    let g = gcd_u64(dw, dh);
                    dw /= g;
                    dh /= g;
                    while dw > u64::from(u32::MAX) || dh > u64::from(u32::MAX) {
                        dw >>= 1;
                        dh >>= 1;
                    }
                    if dw > 0 && dh > 0 {
                        *display_shape = Some([dw as u32, dh as u32]);
                    }
                }
            }
            b"srat" if info.kind == StreamKind::Audio && c.data.len() >= 8 => {
                let rate = u32at(c.data, 4)?;
                if (1..=768_000).contains(&rate) {
                    info.sample_rate = rate;
                    has_srat = true;
                }
            }
            b"alac" => {
                // FFmpeg's ALAC decoder takes the whole atom, header included.
                info.extradata = [
                    &(c.data.len() as u32 + 8).to_be_bytes()[..],
                    b"alac",
                    c.data,
                ]
                .concat();
                if let (Ok(channels), Ok(rate)) = (be(c.data, 13, 1), u32at(c.data, 24)) {
                    if channels > 0 {
                        info.channels = channels as u16;
                    }
                    if rate > 0 && !has_srat {
                        info.sample_rate = rate;
                    }
                }
            }
            b"esds" => {
                let (codec, extra) = esds(c.data.get(4..).ok_or_else(|| invalid("esds version"))?)?;
                info.codec = codec;
                info.extradata = extra;
            }
            b"wave" => {
                for nested in atoms(c.data, 0)? {
                    if &nested.kind == b"esds" {
                        let (codec, extra) = esds(
                            nested
                                .data
                                .get(4..)
                                .ok_or_else(|| invalid("esds version"))?,
                        )?;
                        info.codec = codec;
                        info.extradata = extra;
                    }
                    // `enda` with a low byte of 1 marks little-endian samples (FFmpeg's
                    // mov_read_enda): what FFmpeg itself writes for `in24`/`in32`/`fl32`/`fl64`.
                    if &nested.kind == b"enda"
                        && be(nested.data, 0, 2).is_ok_and(|v| v & 0xff == 1)
                        && let Codec::Other(name) = &mut info.codec
                        && let Some(le) = match name.as_str() {
                            "pcm_s24be" => Some("pcm_s24le"),
                            "pcm_s32be" => Some("pcm_s32le"),
                            "pcm_f32be" => Some("pcm_f32le"),
                            "pcm_f64be" => Some("pcm_f64le"),
                            _ => None,
                        }
                    {
                        *name = le.into();
                    }
                }
            }
            b"dOps" => {
                if be(c.data, 0, 1)? != 0 {
                    return Err(Error::Unsupported("Opus config version".into()));
                }
                info.channels = be(c.data, 1, 1)? as u16;
                info.sample_rate = 48000;
                let mut extra = b"OpusHead".to_vec();
                extra.extend([1, info.channels as u8]);
                extra.extend((be(c.data, 2, 2)? as u16).to_le_bytes());
                extra.extend((be(c.data, 4, 4)? as u32).to_le_bytes());
                extra.extend((be(c.data, 8, 2)? as u16).to_le_bytes());
                let family = be(c.data, 10, 1)? as u8;
                extra.push(family);
                if family != 0 {
                    let rest = c.data.get(11..).ok_or_else(|| invalid("Opus mapping"))?;
                    if rest.len() != info.channels as usize + 2 {
                        return Err(invalid("Opus channel map"));
                    }
                    extra.extend(rest);
                }
                info.extradata = extra;
            }
            b"dac3" => {
                let bits = be(c.data, 0, 3)?;
                info.channels = [2, 1, 2, 3, 3, 4, 4, 5][((bits >> 11) & 7) as usize]
                    + ((bits >> 10) & 1) as u16;
            }
            b"dec3" => {
                let bits = be(c.data, 2, 3)?;
                info.channels =
                    [2, 1, 2, 3, 3, 4, 4, 5][((bits >> 9) & 7) as usize] + ((bits >> 8) & 1) as u16;
            }
            b"dfLa" => {
                info.extradata = c
                    .data
                    .get(8..42)
                    .ok_or_else(|| invalid("FLAC streaminfo"))?
                    .to_vec();
            }
            _ => {}
        }
    }
    if info.codec == Codec::Flac {
        let bits = be(&info.extradata, 10, 8)?;
        if !has_srat {
            info.sample_rate = ((bits >> 44) & 0xfffff) as u32;
        }
        info.channels = (((bits >> 41) & 7) + 1) as u16;
    }
    // MPEG-4 AudioSpecificConfig carries the actual channel configuration and >65535 Hz rates.
    if info.codec == Codec::Aac && info.extradata.len() >= 2 {
        let channel = (info.extradata[1] >> 3) & 15;
        let channels = [0, 1, 2, 3, 4, 5, 6, 8];
        if let Some(&n) = channels.get(channel as usize)
            && n > 0
        {
            info.channels = n;
        }
        if !has_srat
            && let Some(rate) = aac_sample_rate(&info.extradata)
            && (1..=768_000).contains(&rate)
            && (rate > 65535 || info.sample_rate == 0 || info.sample_rate == (rate & 0xffff))
        {
            info.sample_rate = rate;
        }
    }
    // Fallback for stsd v0/v1 high-rate audio (96/192 kHz) without `srat`: stsd's 16.16 field
    // wraps `(rate & 0xffff)` or writes 0 while `mdhd` holds the true 32-bit timescale.
    if info.kind == StreamKind::Audio
        && !has_srat
        && audio_version != 2
        && !matches!(&a.kind, b"samr" | b"sawb")
        && mdhd_scale > 65535
        && mdhd_scale <= 768_000
        && (info.sample_rate == 0 || info.sample_rate == (mdhd_scale & 0xffff))
    {
        info.sample_rate = mdhd_scale;
    }
    Ok(())
}

/// Probes trailing `mfro`/`mfra` boxes at EOF without touching media fragments.
fn probe_mfra(input: &mut Input, tracks: &[Track], out: &mut Vec<FragEntry>) {
    if input.len < 16 {
        return;
    }
    let Ok(mfro) = input.read(input.len - 16, 16) else {
        return;
    };
    if &mfro[4..8] != b"mfro" {
        return;
    }
    let Ok(mfra_size) = u32at(&mfro, 12) else {
        return;
    };
    let mfra_size = u64::from(mfra_size);
    if mfra_size < 16 || mfra_size > input.len || mfra_size > MAX_ELEMENT {
        return;
    }
    let mfra_at = input.len - mfra_size;
    let Ok((kind, start, end)) = header(input, mfra_at) else {
        return;
    };
    if &kind != b"mfra" || end != input.len {
        return;
    }
    let Ok(data) = input.read(start, end - start) else {
        return;
    };
    let Ok(children) = atoms(&data, start) else {
        return;
    };
    for child in children {
        if &child.kind != b"tfra" || child.data.len() < 16 {
            continue;
        }
        let version = child.data[0];
        if version > 1 {
            continue;
        }
        let Ok(track_id) = u32at(child.data, 4) else {
            continue;
        };
        let Some(track) = tracks.iter().find(|t| t.id == track_id) else {
            continue;
        };
        let Ok(lens) = u32at(child.data, 8) else {
            continue;
        };
        let Ok(count) = u32at(child.data, 12) else {
            continue;
        };
        let skip_tail = (((lens >> 4) & 3) + 1 + ((lens >> 2) & 3) + 1 + (lens & 3) + 1) as usize;
        let field_bytes = if version == 1 { 8 } else { 4 };
        let stride = field_bytes * 2 + skip_tail;
        let mut at = 16usize;
        for _ in 0..(count as usize).min(1_000_000) {
            if at + stride > child.data.len() {
                break;
            }
            let (Ok(raw_time), Ok(moof_offset)) = (
                be(child.data, at, field_bytes),
                be(child.data, at + field_bytes, field_bytes),
            ) else {
                break;
            };
            at += stride;
            if moof_offset < input.len {
                let shifted = (raw_time as i64).saturating_add(track.shift);
                out.push(FragEntry {
                    track_id,
                    time_secs: seconds(shifted, track.info.time_base),
                    moof_offset,
                });
            }
        }
    }
}

/// Peeks boxes immediately following `moov` (stopping before any `moof`/`mdat`) to parse
/// top-level `sidx` boxes written by DASH/CMAF muxers.
fn probe_leading_sidx(input: &mut Input, from: u64, tracks: &[Track], out: &mut Vec<FragEntry>) {
    let mut at = from;
    for _ in 0..32 {
        if at >= input.len {
            break;
        }
        let Ok((kind, start, end)) = header(input, at) else {
            break;
        };
        if end <= at || end > input.len {
            break;
        }
        if &kind == b"sidx" {
            if let Ok(data) = input.read(start, end - start) {
                parse_sidx(&data, end, tracks, out);
            }
        } else if !matches!(kind.as_slice(), b"styp" | b"free" | b"skip") {
            break;
        }
        at = end;
    }
}

/// Parses an ISO/IEC 14496-12 `sidx` (Segment Index Box) into fragment random-access entries.
fn parse_sidx(data: &[u8], box_end: u64, tracks: &[Track], out: &mut Vec<FragEntry>) {
    if data.len() < 24 {
        return;
    }
    let version = data[0];
    if version > 1 {
        return;
    }
    let (Ok(ref_id), Ok(timescale)) = (u32at(data, 4), u32at(data, 8)) else {
        return;
    };
    if timescale == 0 {
        return;
    }
    let (ept, first_offset, mut at) = if version == 0 {
        let (Ok(e), Ok(o)) = (u32at(data, 12), u32at(data, 16)) else {
            return;
        };
        (u64::from(e), u64::from(o), 20usize)
    } else {
        if data.len() < 32 {
            return;
        }
        let (Ok(e), Ok(o)) = (be(data, 12, 8), be(data, 20, 8)) else {
            return;
        };
        (e, o, 28usize)
    };
    let Ok(ref_count) = be(data, at + 2, 2) else {
        return;
    };
    at += 4;
    let Some(mut cur_offset) = box_end.checked_add(first_offset) else {
        return;
    };
    let mut cur_time = ept;
    let shift_secs = tracks
        .iter()
        .find(|t| t.id == ref_id)
        .map_or(0.0, |t| seconds(t.shift, t.info.time_base));
    for _ in 0..(ref_count as usize).min(100_000) {
        if at + 12 > data.len() {
            break;
        }
        let (Ok(w0), Ok(dur)) = (u32at(data, at), u32at(data, at + 4)) else {
            break;
        };
        at += 12;
        let ref_type = w0 >> 31;
        let ref_size = u64::from(w0 & 0x7fff_ffff);
        if ref_type == 0
            && !out
                .iter()
                .any(|e| e.track_id == ref_id && e.moof_offset == cur_offset)
        {
            out.push(FragEntry {
                track_id: ref_id,
                time_secs: cur_time as f64 / timescale as f64 + shift_secs,
                moof_offset: cur_offset,
            });
        }
        let Some(next_off) = cur_offset.checked_add(ref_size) else {
            break;
        };
        cur_offset = next_off;
        cur_time = cur_time.saturating_add(u64::from(dur));
    }
}

/// Checks that the box at `offset` is a valid `moof` whose `traf`s declare `tfdt` so jumping
/// directly to it yields exact decode timestamps without reading prior fragments.
fn moof_has_tfdt(input: &mut Input, offset: u64) -> bool {
    if offset >= input.len {
        return false;
    }
    let Ok((kind, start, end)) = header(input, offset) else {
        return false;
    };
    if &kind != b"moof" || end > input.len || end - start > MAX_ELEMENT {
        return false;
    }
    let Ok(data) = input.read(start, end - start) else {
        return false;
    };
    let Ok(children) = atoms(&data, start) else {
        return false;
    };
    let mut saw_traf = false;
    for traf in children {
        if &traf.kind != b"traf" {
            continue;
        }
        saw_traf = true;
        if !matches!(optional(traf.data, b"tfdt"), Ok(Some(_))) {
            return false;
        }
    }
    saw_traf
}

/// Maps the PCM depth stored in a QuickTime sample entry to the decoder's sample format.
fn pcm_by_depth(depth: u16, big_endian: bool) -> Result<Codec> {
    let name = match (depth, big_endian) {
        (8, _) => "pcm_s8",
        (0 | 16, true) => "pcm_s16be",
        (0 | 16, false) => return Ok(Codec::Pcm),
        (24, true) => "pcm_s24be",
        (24, false) => "pcm_s24le",
        (32, true) => "pcm_s32be",
        (32, false) => "pcm_s32le",
        _ => {
            return Err(Error::Unsupported(format!("PCM sample depth {depth}")));
        }
    };
    Ok(Codec::Other(name.into()))
}

/// QuickTime `lpcm` flags: 0x1 float, 0x2 big-endian, 0x4 signed.
fn lpcm_codec(depth: u16, flags: u32) -> Result<Codec> {
    let depth = if depth == 0 { 16 } else { depth };
    let bytes = (depth as u32).div_ceil(8);
    let big_endian = flags & 0x2 != 0;
    let signed = flags & 0x4 != 0;
    let name = if flags & 0x1 != 0 {
        match (bytes, big_endian) {
            (4, true) => "pcm_f32be",
            (4, false) => "pcm_f32le",
            (8, true) => "pcm_f64be",
            (8, false) => "pcm_f64le",
            _ => {
                return Err(Error::Unsupported(format!("lpcm float depth {depth}")));
            }
        }
    } else {
        match (bytes, signed, big_endian) {
            (1, true, _) => "pcm_s8",
            (1, false, _) => "pcm_u8",
            (2, true, true) => "pcm_s16be",
            (2, true, false) => return Ok(Codec::Pcm),
            (2, false, true) => "pcm_u16be",
            (2, false, false) => "pcm_u16le",
            (3, true, true) => "pcm_s24be",
            (3, true, false) => "pcm_s24le",
            (3, false, true) => "pcm_u24be",
            (3, false, false) => "pcm_u24le",
            (4, true, true) => "pcm_s32be",
            (4, true, false) => "pcm_s32le",
            (4, false, true) => "pcm_u32be",
            (4, false, false) => "pcm_u32le",
            _ => {
                return Err(Error::Unsupported(format!("lpcm sample depth {depth}")));
            }
        }
    };
    Ok(Codec::Other(name.into()))
}

fn decoder_config(
    mut data: &[u8],
    depth: usize,
    object: &mut Option<u8>,
) -> Result<Option<Vec<u8>>> {
    if depth > 6 {
        return Err(invalid("descriptor depth"));
    }
    while !data.is_empty() {
        let tag = data[0];
        let mut at = 1;
        let mut len = 0;
        let mut ended = false;
        for _ in 0..4 {
            let byte = be(data, at, 1)? as u8;
            at += 1;
            len = (len << 7) | (byte & 127) as usize;
            if byte & 128 == 0 {
                ended = true;
                break;
            }
        }
        if !ended {
            return Err(invalid("descriptor length"));
        }
        let end = at
            .checked_add(len)
            .ok_or_else(|| invalid("descriptor overflow"))?;
        let payload = data
            .get(at..end)
            .ok_or_else(|| invalid("truncated descriptor"))?;
        if tag == 4 {
            *object = Some(be(payload, 0, 1)? as u8);
        }
        if tag == 5 {
            return Ok(Some(payload.to_vec()));
        }
        let skip = match tag {
            3 => {
                let flags = be(payload, 2, 1)?;
                let mut n = 3;
                if flags & 128 != 0 {
                    n += 2;
                }
                if flags & 64 != 0 {
                    n += 1 + be(payload, n, 1)? as usize;
                }
                if flags & 32 != 0 {
                    n += 2;
                }
                Some(n)
            }
            4 => Some(13),
            _ => None,
        };
        if let Some(n) = skip
            && let Some(found) = decoder_config(
                payload
                    .get(n..)
                    .ok_or_else(|| invalid("descriptor prefix"))?,
                depth + 1,
                object,
            )?
        {
            return Ok(Some(found));
        }
        data = &data[end..];
    }
    Ok(None)
}

fn parse_samples(stbl: &[u8], track: &mut Track, budget: &mut SampleBudget) -> Result<()> {
    let stsz = child(stbl, b"stsz")?;
    let fixed = u32at(stsz, 4)?;
    let n = u32at(stsz, 8)? as usize;
    if n == 0 {
        return Ok(());
    }
    if fixed == 0 {
        let need = n
            .checked_mul(4)
            .and_then(|v| v.checked_add(12))
            .ok_or_else(|| invalid("sample size table overflow"))?;
        if stsz.len() < need {
            return Err(invalid("truncated sample sizes"));
        }
    }
    let stts_bytes = table_slice(child(stbl, b"stts")?, 8)?;
    let mut total_stts = 0usize;
    for row in stts_bytes.as_chunks::<8>().0 {
        let count = u32at(row, 0)? as usize;
        total_stts = total_stts
            .checked_add(count)
            .filter(|&v| v <= n)
            .ok_or_else(|| invalid("time table exceeds sample count"))?;
    }
    if total_stts != n {
        return Err(invalid("incomplete decode times"));
    }
    let ctts_rows: Option<Vec<(usize, i64)>> = if let Some(ctts) = optional(stbl, b"ctts")? {
        let version = be(ctts, 0, 1)?;
        if version > 1 {
            return Err(invalid("composition time version"));
        }
        let mut runs = Vec::new();
        let mut total = 0usize;
        for row in table_slice(ctts, 8)?.as_chunks::<8>().0 {
            let count = u32at(row, 0)? as usize;
            total = total
                .checked_add(count)
                .filter(|&v| v <= n)
                .ok_or_else(|| invalid("composition count"))?;
            // Signed in both versions: v0 writers store negative offsets too, and FFmpeg reads them so.
            let value = signed(row, 4, 4)?;
            runs.push((count, value));
        }
        if total != n {
            return Err(invalid("incomplete composition times"));
        }
        Some(runs)
    } else {
        None
    };
    let chunks = if let Some(stco) = optional(stbl, b"stco")? {
        table_slice(stco, 4)?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|d| be(d, 0, 4))
            .collect::<Result<Vec<_>>>()?
    } else {
        table_slice(child(stbl, b"co64")?, 8)?
            .as_chunks::<8>()
            .0
            .iter()
            .map(|d| be(d, 0, 8))
            .collect::<Result<Vec<_>>>()?
    };
    let mapping = table_slice(child(stbl, b"stsc")?, 12)?
        .as_chunks::<12>()
        .0
        .iter()
        .map(|r| Ok((u32at(r, 0)?, u32at(r, 4)?, u32at(r, 8)?)))
        .collect::<Result<Vec<_>>>()?;
    if mapping.first().is_none_or(|m| m.0 != 1)
        || mapping.windows(2).any(|m| m[0].0 >= m[1].0)
        || mapping.iter().any(|m| m.1 == 0)
    {
        return Err(invalid("invalid chunk mapping"));
    }
    if let Some(stss) = optional(stbl, b"stss")? {
        let mut keys = Vec::new();
        for r in table_slice(stss, 4)?.as_chunks::<4>().0 {
            let s = u32at(r, 0)? as usize;
            if s >= 1 && s <= n {
                keys.push(s - 1);
            }
        }
        keys.sort_unstable();
        keys.dedup();
        track.all_keys = false;
        track.key_indices = keys;
    } else {
        track.all_keys = true;
        track.key_indices.clear();
    }

    let apply_shift = if track.multi_edit { 0 } else { track.shift };
    // Samples per chunk, the last chunks cut at the sample count: FFmpeg's mov_build_index stops
    // there ("wrong sample count") where a last chunk claims more samples than the table holds.
    let mut row = 0usize;
    let mut left = n;
    let per_chunk: Vec<usize> = (0..chunks.len())
        .map(|i| {
            while row + 1 < mapping.len() && mapping[row + 1].0 as usize <= i + 1 {
                row += 1;
            }
            let count = (mapping[row].1 as usize).min(left);
            left -= count;
            count
        })
        .collect();
    if left != 0 {
        return Err(invalid("incomplete chunks"));
    }

    // Uncompressed sound (fixed size, one tick per sample) is read as FFmpeg reads it: each chunk
    // cut into packets of up to 1024 samples. One entry per sample put a 5-minute 48 kHz PCM track
    // (14 M samples) over the sample budget, and the whole sound track was dropped.
    if track.info.kind == StreamKind::Audio
        && fixed != 0
        && stts_bytes.len() == 8
        && u32at(stts_bytes, 4)? == 1
        && ctts_rows.is_none()
        && track.all_keys
    {
        const PACKET: usize = 1024;
        budget.try_reserve(per_chunk.iter().map(|c| c.div_ceil(PACKET)).sum())?;
        let mut dts = 0i64;
        for (&chunk_offset, &count) in chunks.iter().zip(&per_chunk) {
            let mut offset = chunk_offset;
            for start in (0..count).step_by(PACKET) {
                let samples = (count - start).min(PACKET) as u32;
                let size = samples
                    .checked_mul(fixed)
                    .ok_or_else(|| invalid("sample size overflow"))?;
                let shifted = sum(dts, apply_shift)?;
                track.samples.push(Sample {
                    offset,
                    size,
                    dts: shifted,
                    pts: shifted,
                    duration: samples,
                });
                offset = offset
                    .checked_add(u64::from(size))
                    .ok_or_else(|| invalid("sample offset overflow"))?;
                dts = sum(dts, i64::from(samples))?;
            }
        }
        track.next_dts = dts;
        return Ok(());
    }

    // Stream through run-length `stts` and `ctts` tables directly into `track.samples`
    // without allocating temporary `Vec<u32>` / `Vec<i64>` copies of size `n`.
    budget.try_reserve(n)?;
    track.samples.reserve_exact(n);
    let mut stts_idx = 0usize;
    let mut stts_rem = 0usize;
    let mut stts_delta = 0u32;
    let mut ctts_idx = 0usize;
    let mut ctts_rem = 0usize;
    let mut ctts_val = 0i64;

    let mut sample = 0usize;
    let mut dts = 0i64;
    for (&chunk_offset, &count) in chunks.iter().zip(&per_chunk) {
        let mut offset = chunk_offset;
        for _ in 0..count {
            while stts_rem == 0 {
                let r = &stts_bytes[stts_idx * 8..(stts_idx + 1) * 8];
                stts_idx += 1;
                stts_rem = u32at(r, 0)? as usize;
                stts_delta = u32at(r, 4)?;
            }
            stts_rem -= 1;
            let duration = stts_delta;

            let cts = if let Some(runs) = &ctts_rows {
                while ctts_rem == 0 {
                    let (c, v) = runs[ctts_idx];
                    ctts_idx += 1;
                    ctts_rem = c;
                    ctts_val = v;
                }
                ctts_rem -= 1;
                ctts_val
            } else {
                0
            };

            let size = if fixed != 0 {
                fixed
            } else {
                u32at(stsz, 12 + sample * 4)?
            };
            let shifted = sum(dts, apply_shift)?;
            track.samples.push(Sample {
                offset,
                size,
                dts: shifted,
                pts: sum(shifted, cts)?,
                duration,
            });
            offset = offset
                .checked_add(u64::from(size))
                .ok_or_else(|| invalid("sample offset overflow"))?;
            dts = sum(dts, i64::from(duration))?;
            sample += 1;
        }
    }
    track.next_dts = dts;
    Ok(())
}

fn parse_fragment(
    data: &[u8],
    base: u64,
    moof: u64,
    tracks: &mut [Track],
    trex: &BTreeMap<u32, Defaults>,
    budget: &mut SampleBudget,
) -> Result<()> {
    let mut implicit = moof;
    for traf in atoms(data, base)? {
        if &traf.kind != b"traf" {
            continue;
        }
        let head = child(traf.data, b"tfhd")?;
        let flags = be(head, 1, 3)?;
        let id = u32at(head, 4)?;
        // A dropped track's runs are still walked: the next traf's implicit offset starts after them.
        let mut track = tracks.iter_mut().find(|t| t.id == id);
        let mut at = 8;
        let mut read = |count| {
            let value = be(head, at, count);
            at += count;
            value
        };
        let base_offset = if flags & 1 != 0 {
            read(8)?
        } else if flags & 0x020000 != 0 {
            moof
        } else {
            implicit
        };
        if flags & 2 != 0 {
            read(4)?;
        }
        let mut defaults = track.as_ref().map_or_else(
            || trex.get(&id).copied().unwrap_or_default(),
            |t| t.defaults,
        );
        if flags & 8 != 0 {
            defaults.duration = read(4)? as u32;
        }
        if flags & 16 != 0 {
            defaults.size = read(4)? as u32;
        }
        if flags & 32 != 0 {
            defaults.flags = read(4)? as u32;
        }
        let mut dts = if let Some(tfdt) = optional(traf.data, b"tfdt")? {
            let v = be(tfdt, 0, 1)?;
            if v > 1 {
                return Err(invalid("decode time version"));
            }
            i64::try_from(be(tfdt, 4, if v == 1 { 8 } else { 4 })?)
                .map_err(|_| invalid("decode time overflow"))?
        } else {
            track.as_ref().map_or(0, |t| t.next_dts)
        };
        let mut next = base_offset;
        for run in atoms(traf.data, traf.start + 8)? {
            if &run.kind != b"trun" {
                continue;
            }
            let data = run.data;
            let version = be(data, 0, 1)?;
            if version > 1 {
                return Err(invalid("run version"));
            }
            let flags = be(data, 1, 3)?;
            let n = u32at(data, 4)? as usize;
            let mut at = 8;
            if flags & 1 != 0 {
                let delta = signed(data, at, 4)?;
                at += 4;
                next = if delta >= 0 {
                    base_offset.checked_add(delta as u64)
                } else {
                    base_offset.checked_sub(delta.unsigned_abs())
                }
                .ok_or_else(|| invalid("run offset overflow"))?;
            }
            let first = if flags & 4 != 0 {
                let v = u32at(data, at)?;
                at += 4;
                Some(v)
            } else {
                None
            };
            let stride = (flags & 0xf00).count_ones() as usize * 4;
            if n.checked_mul(stride)
                .and_then(|v| v.checked_add(at))
                .is_none_or(|end| end > data.len())
            {
                return Err(invalid("truncated run samples"));
            }
            // Charge the memory budget only for runs that really hold their samples.
            if track.is_some() {
                budget.try_reserve(n)?;
            }
            for i in 0..n {
                let mut value = |flag, default| -> Result<u32> {
                    if flags & flag != 0 {
                        let v = u32at(data, at)?;
                        at += 4;
                        Ok(v)
                    } else {
                        Ok(default)
                    }
                };
                let duration = value(0x100, defaults.duration)?;
                let size = value(0x200, defaults.size)?;
                let sample_flags = value(
                    0x400,
                    if i == 0 {
                        first.unwrap_or(defaults.flags)
                    } else {
                        defaults.flags
                    },
                )?;
                let cts = value(0x800, 0)? as i32 as i64;
                if let Some(track) = track.as_mut() {
                    let key = sample_flags & 0x10000 == 0;
                    if track.multi_edit {
                        let raw_pts = sum(dts, cts)?;
                        let seg_shift = track.edits.iter().find_map(|e| {
                            if e.media_time < 0 {
                                return None;
                            }
                            let end = if e.duration > 0 {
                                e.media_time.saturating_add(e.duration)
                            } else {
                                i64::MAX
                            };
                            (raw_pts >= e.media_time && raw_pts < end)
                                .then(|| e.timeline_start.saturating_sub(e.media_time))
                        });
                        if let Some(shift) = seg_shift {
                            let shifted = sum(dts, shift)?;
                            track.push_sample(
                                Sample {
                                    offset: next,
                                    size,
                                    pts: sum(shifted, cts)?,
                                    dts: shifted,
                                    duration,
                                },
                                key,
                            );
                        } else {
                            budget.release(1);
                        }
                    } else {
                        let shifted = sum(dts, track.shift)?;
                        track.push_sample(
                            Sample {
                                offset: next,
                                size,
                                pts: sum(shifted, cts)?,
                                dts: shifted,
                                duration,
                            },
                            key,
                        );
                    }
                }
                next = next
                    .checked_add(u64::from(size))
                    .ok_or_else(|| invalid("fragment offset overflow"))?;
                dts = sum(dts, i64::from(duration))?;
            }
        }
        if let Some(track) = track {
            track.next_dts = dts;
        }
        implicit = next;
    }
    Ok(())
}

/// FFmpeg's `start_time`: the earliest presentation time among the first samples of each
/// audio and video track, edit-list delays included. Only a positive value is a start.
fn start_time(tracks: &[Track]) -> Option<Duration> {
    tracks
        .iter()
        .filter(|t| matches!(t.info.kind, StreamKind::Video | StreamKind::Audio))
        .filter_map(|track| {
            let pts = track.samples.iter().take(16).map(|s| s.pts).min()?;
            let tb = track.info.time_base;
            (tb.den > 0 && tb.num > 0)
                .then(|| pts as i128 * tb.num as i128 * 1_000_000_000 / tb.den as i128)
        })
        .min()
        .filter(|&ns| ns > 0)
        .map(|ns| Duration::from_nanos(ns.min(u64::MAX as i128) as u64))
}

fn esds(data: &[u8]) -> Result<(Codec, Vec<u8>)> {
    let mut object = None;
    let extra = decoder_config(data, 0, &mut object)?.unwrap_or_default();
    let codec = match object {
        Some(0x40 | 0x66..=0x68) => Codec::Aac,
        Some(0x69 | 0x6b) => Codec::Mp3,
        Some(0x20) => Codec::Mpeg4Asp,
        Some(0x60..=0x65) => Codec::Mpeg2,
        Some(0x6a) => Codec::Mpeg1,
        Some(0xa5) => Codec::Ac3,
        Some(0xa6) => Codec::Eac3,
        _ => return Err(Error::Unsupported("MPEG-4 object type".into())),
    };
    Ok((codec, extra))
}

/// Rejects only samples whose NAL lengths run past the data or that hold no usable unit;
/// empty NALs and short zero padding at the end are left for the decoder, as FFmpeg does.
fn valid_sample(data: &[u8], info: &StreamInfo) -> bool {
    let count = match info.codec {
        Codec::H264 => info.extradata.get(4).map(|n| (n & 3) as usize + 1),
        Codec::Hevc => info.extradata.get(21).map(|n| (n & 3) as usize + 1),
        _ => return true,
    };
    let Some(count) = count else { return false };
    let mut at = 0usize;
    let mut units = 0;
    while data.len() - at >= count {
        let Ok(n) = be(data, at, count) else {
            return false;
        };
        at += count;
        if n == 0 {
            continue;
        }
        let Some(end) = at.checked_add(n as usize).filter(|&e| e <= data.len()) else {
            return false;
        };
        if data[at] & 0x80 == 0 {
            units += 1;
        }
        at = end;
    }
    units > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(tag);
        out.extend_from_slice(body);
        out
    }
    fn full_atom(tag: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut v = vec![
            version,
            (flags >> 16) as u8,
            (flags >> 8) as u8,
            flags as u8,
        ];
        v.extend_from_slice(body);
        atom(tag, &v)
    }
    fn mvhd_v0(scale: u32, duration: u32) -> Vec<u8> {
        let mut body = vec![0u8; 96];
        body[8..12].copy_from_slice(&scale.to_be_bytes());
        body[12..16].copy_from_slice(&duration.to_be_bytes());
        body[16..20].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
        body[20..22].copy_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
        // Identity matrix
        body[32..36].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        body[48..52].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        body[64..68].copy_from_slice(&0x4000_0000u32.to_be_bytes());
        body[92..96].copy_from_slice(&2u32.to_be_bytes()); // next_track_ID
        full_atom(b"mvhd", 0, 0, &body)
    }
    fn tkhd_v0(id: u32, duration: u32, matrix: [i32; 9], width: u32, height: u32) -> Vec<u8> {
        let mut body = vec![0u8; 80];
        body[8..12].copy_from_slice(&id.to_be_bytes());
        body[16..20].copy_from_slice(&duration.to_be_bytes());
        for (i, m) in matrix.iter().enumerate() {
            body[36 + i * 4..40 + i * 4].copy_from_slice(&m.to_be_bytes());
        }
        body[72..76].copy_from_slice(&(width << 16).to_be_bytes());
        body[76..80].copy_from_slice(&(height << 16).to_be_bytes());
        full_atom(b"tkhd", 0, 1, &body)
    }
    fn mdhd_v0(scale: u32, duration: u32) -> Vec<u8> {
        let mut body = vec![0u8; 20];
        body[8..12].copy_from_slice(&scale.to_be_bytes());
        body[12..16].copy_from_slice(&duration.to_be_bytes());
        full_atom(b"mdhd", 0, 0, &body)
    }
    fn hdlr(kind: &[u8; 4]) -> Vec<u8> {
        let mut body = vec![0u8; 21];
        body[4..8].copy_from_slice(kind);
        full_atom(b"hdlr", 0, 0, &body)
    }
    fn stsd_one(entry: &[u8]) -> Vec<u8> {
        let mut body = 1u32.to_be_bytes().to_vec();
        body.extend_from_slice(entry);
        full_atom(b"stsd", 0, 0, &body)
    }
    fn stts_uniform(count: u32, delta: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&count.to_be_bytes());
        body.extend_from_slice(&delta.to_be_bytes());
        full_atom(b"stts", 0, 0, &body)
    }
    fn stsc_one_chunk(samples_per_chunk: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&samples_per_chunk.to_be_bytes());
        body.extend_from_slice(&1u32.to_be_bytes());
        full_atom(b"stsc", 0, 0, &body)
    }
    fn stsz_fixed(sample_size: u32, count: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&sample_size.to_be_bytes());
        body.extend_from_slice(&count.to_be_bytes());
        full_atom(b"stsz", 0, 0, &body)
    }
    fn stsz_var(sizes: &[u32]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&0u32.to_be_bytes());
        body.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
        for &s in sizes {
            body.extend_from_slice(&s.to_be_bytes());
        }
        full_atom(b"stsz", 0, 0, &body)
    }
    fn stco_one(offset: u32) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&offset.to_be_bytes());
        full_atom(b"stco", 0, 0, &body)
    }
    fn stss_list(keys_1based: &[u32]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(keys_1based.len() as u32).to_be_bytes());
        for &k in keys_1based {
            body.extend_from_slice(&k.to_be_bytes());
        }
        full_atom(b"stss", 0, 0, &body)
    }
    fn identity_matrix() -> [i32; 9] {
        [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000]
    }
    fn audio_entry_v0(tag: &[u8; 4], channels: u16, sample_rate_16: u16, extra: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8; 28];
        body[16..18].copy_from_slice(&channels.to_be_bytes());
        body[18..20].copy_from_slice(&16u16.to_be_bytes()); // sample_size
        body[24..28].copy_from_slice(&(u32::from(sample_rate_16) << 16).to_be_bytes());
        body.extend_from_slice(extra);
        atom(tag, &body)
    }
    fn video_entry(tag: &[u8; 4], width: u16, height: u16, extra: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8; 78];
        body[24..26].copy_from_slice(&width.to_be_bytes());
        body[26..28].copy_from_slice(&height.to_be_bytes());
        body.extend_from_slice(extra);
        atom(tag, &body)
    }
    fn esds_aac(asc: &[u8]) -> Vec<u8> {
        // ES_Descriptor (tag 3) -> DecoderConfigDescriptor (tag 4, objectType=0x40) -> DecoderSpecificInfo (tag 5)
        let mut dsi = vec![5, asc.len() as u8];
        dsi.extend_from_slice(asc);
        let mut dcd = vec![
            4,
            (13 + dsi.len()) as u8,
            0x40,
            0x15,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        dcd.extend_from_slice(&dsi);
        let mut esd = vec![3, (3 + dcd.len()) as u8, 0, 1, 0];
        esd.extend_from_slice(&dcd);
        full_atom(b"esds", 0, 0, &esd)
    }
    fn build_mp4(moov_children: &[Vec<u8>], mdat_payload: &[u8]) -> Vec<u8> {
        // Place `mdat` first at offset 8 so chunk offsets are simple (start at 8), then `moov`.
        let mdat = atom(b"mdat", mdat_payload);
        let moov = atom(b"moov", &moov_children.concat());
        [mdat, moov].concat()
    }

    #[test]
    fn audio_only_files_seek_on_their_audio_track_and_keep_their_cover() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rpv/tests/fixtures/audio-only/cover.m4a");
        let mut demux = Mp4Demuxer::open(&path).unwrap();
        assert_eq!(demux.streams().len(), 1);
        let cover = std::fs::read(path.with_file_name("cover.png")).unwrap();
        assert_eq!(demux.attachments().len(), 1);
        assert_eq!(demux.attachments()[0].data.as_ref(), cover.as_slice());
        assert_eq!(demux.attachments()[0].mime, "image/png");
        let base = demux.streams()[0].time_base;
        demux
            .seek(Duration::from_millis(200), SeekMode::Keyframe)
            .unwrap();
        let first = demux.read_packet().unwrap().unwrap();
        let at = seconds(first.pts.unwrap(), base);
        assert!((0.17..=0.2).contains(&at), "{at}");
        demux.seek(Duration::ZERO, SeekMode::Keyframe).unwrap();
        let first = demux.read_packet().unwrap().unwrap();
        assert!(seconds(first.pts.unwrap(), base) <= 0.0);
    }

    #[test]
    fn nal_validation_tolerates_empty_units_and_short_padding() {
        let info = StreamInfo {
            index: 0,
            kind: StreamKind::Video,
            codec: Codec::H264,
            time_base: Rational { num: 1, den: 1 },
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: vec![1, 100, 0, 31, 0xff],
            width: 0,
            height: 0,
            sample_rate: 0,
            channels: 0,
        };
        let unit = [0, 0, 0, 2, 0x65, 0x88];
        assert!(valid_sample(&unit, &info));
        assert!(valid_sample(&[&[0, 0, 0, 0][..], &unit].concat(), &info));
        assert!(valid_sample(&[&unit[..], &[0, 0]].concat(), &info));
        assert!(!valid_sample(&[0, 0, 0, 0], &info));
        assert!(!valid_sample(&[0, 0, 0, 9, 0x65], &info));
        assert!(!valid_sample(&[0, 0, 0, 1, 0x80], &info));
    }

    #[test]
    fn detects_dolby_vision_profile_from_dvcc_box() {
        let dvcc_payload = [1u8, 0, 5 << 1, 0x01, 0x00, 0, 0, 0];
        let dvcc = atom(b"dvcC", &dvcc_payload);
        let entry = video_entry(b"dvh1", 3840, 2160, &dvcc);
        let stsd = stsd_one(&entry);
        let mut info = StreamInfo {
            index: 0,
            kind: StreamKind::Video,
            codec: Codec::Other(String::new()),
            time_base: Rational { num: 1, den: 1 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: vec![],
            width: 0,
            height: 0,
            sample_rate: 0,
            channels: 0,
        };
        let mut meta = None;
        let mut dv = None;
        let mut shape = None;
        parse_description(&stsd[8..], 90000, &mut info, &mut meta, &mut dv, &mut shape).unwrap();
        assert_eq!(info.codec, Codec::Hevc);
        assert_eq!(dv, Some(5));
    }

    #[test]
    fn quicktime_pcm_follows_the_enda_byte_order() {
        // The v1 `in24` sound description FFmpeg writes for pcm_s24le, `wave`/`enda` included.
        const IN24_LE: &str = "00000072696e3234000000000000000100010000000000000002001000000000\
            bb8000000000000100000003000000060000000200000026776176650000000c66726d61696e3234\
            0000000a656e646100010000000800000000000000186368616e0000000000650002000000000000\
            0000";
        let entry: Vec<u8> = (0..IN24_LE.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&IN24_LE[i..i + 2], 16).unwrap())
            .collect();
        let enda = entry.windows(4).position(|w| w == b"enda").unwrap() + 5;
        let codec = |entry: &[u8]| {
            let stsd = stsd_one(entry);
            let mut info = StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: Codec::Other(String::new()),
                time_base: Rational { num: 1, den: 48000 },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: vec![],
                width: 0,
                height: 0,
                sample_rate: 0,
                channels: 0,
            };
            let (mut meta, mut dv, mut shape) = (None, None, None);
            parse_description(&stsd[8..], 48000, &mut info, &mut meta, &mut dv, &mut shape)
                .unwrap();
            assert_eq!((info.sample_rate, info.channels), (48000, 2));
            info.codec
        };
        assert_eq!(codec(&entry), Codec::Other("pcm_s24le".into()));
        // `enda` 0 (FFmpeg's pcm_s24be) and a camera's `in24` without `wave` stay big-endian.
        let mut big = entry.clone();
        big[enda] = 0;
        assert_eq!(codec(&big), Codec::Other("pcm_s24be".into()));
        assert_eq!(
            codec(&audio_entry_v0(b"in24", 2, 48000, &[])),
            Codec::Other("pcm_s24be".into())
        );
    }

    #[test]
    fn high_sample_rates_above_65535_resolve_via_srat_esds_and_mdhd() {
        let parse_rate = |entry: Vec<u8>, mdhd_scale: u32| -> u32 {
            let stsd = stsd_one(&entry);
            let mut info = StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: Codec::Other(String::new()),
                time_base: Rational {
                    num: 1,
                    den: mdhd_scale as i64,
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: vec![],
                width: 0,
                height: 0,
                sample_rate: 0,
                channels: 0,
            };
            let (mut meta, mut dv, mut shape) = (None, None, None);
            parse_description(
                &stsd[8..],
                mdhd_scale,
                &mut info,
                &mut meta,
                &mut dv,
                &mut shape,
            )
            .unwrap();
            info.sample_rate
        };

        // 1. Explicit `srat` box: 192 kHz overrides wrapped stsd v0 field.
        let srat_192k = full_atom(b"srat", 0, 0, &192_000u32.to_be_bytes());
        assert_eq!(
            parse_rate(
                audio_entry_v0(b"sowt", 2, (192_000u32 & 0xffff) as u16, &srat_192k),
                48_000
            ),
            192_000
        );

        // 2. `esds` AudioSpecificConfig: 96 kHz standard index (0x10, 0x10) and explicit 24-bit 192 kHz.
        let aac_96k = esds_aac(&[0x10, 0x10]); // aot=2, freq_idx=0 (96000), ch=2
        assert_eq!(
            parse_rate(
                audio_entry_v0(b"mp4a", 2, (96_000u32 & 0xffff) as u16, &aac_96k),
                48_000
            ),
            96_000
        );
        // aot=2 (00010), idx=15 (1111), freq=192000 (0x02ee00), ch=2 (0010)
        // bits: 00010_1111_00000010_11101110_00000000_0010_000
        let asc_192k = [0x17, 0x81, 0x77, 0x00, 0x10];
        assert_eq!(aac_sample_rate(&asc_192k), Some(192_000));
        assert_eq!(
            parse_rate(
                audio_entry_v0(
                    b"mp4a",
                    2,
                    (192_000u32 & 0xffff) as u16,
                    &esds_aac(&asc_192k)
                ),
                48_000
            ),
            192_000
        );

        // 3. `mdhd` timescale fallback when `stsd` v0 wrapped `(rate & 0xffff)` without `srat`.
        assert_eq!(
            parse_rate(
                audio_entry_v0(b"sowt", 2, (96_000u32 & 0xffff) as u16, &[]),
                96_000
            ),
            96_000
        );
        // 48 kHz audio whose mdhd happens to use 90 kHz must NOT be overwritten to 90 kHz.
        assert_eq!(
            parse_rate(audio_entry_v0(b"sowt", 2, 48_000, &[]), 90_000),
            48_000
        );
    }

    #[test]
    fn multi_segment_edit_list_handles_cuts_gaps_and_repeats() {
        // 6 raw samples (each 1000 ticks = 1 s at scale 1000, payload 4 bytes each).
        let payload: Vec<u8> = (0u8..6).flat_map(|i| [i; 4]).collect();
        // Edit list: [0..2s] from media 0, empty 1s gap (-1), [3..5s] from media 4s (samples 4,5),
        // then repeat sample 0 [5..6s] from media 0.
        let mut elst_body = Vec::new();
        elst_body.extend_from_slice(&4u32.to_be_bytes());
        for (dur, media_t) in [(2000u32, 0i32), (1000, -1), (2000, 4000), (1000, 0)] {
            elst_body.extend_from_slice(&dur.to_be_bytes());
            elst_body.extend_from_slice(&media_t.to_be_bytes());
            elst_body.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        }
        let edts = atom(b"edts", &full_atom(b"elst", 0, 0, &elst_body));
        let stbl = atom(
            b"stbl",
            &[
                stsd_one(&audio_entry_v0(b"sowt", 2, 48_000, &[])),
                stts_uniform(6, 1000),
                stsc_one_chunk(6),
                stsz_fixed(4, 6),
                stco_one(8),
            ]
            .concat(),
        );
        let trak = atom(
            b"trak",
            &[
                tkhd_v0(1, 6000, identity_matrix(), 0, 0),
                edts,
                atom(
                    b"mdia",
                    &[mdhd_v0(1000, 6000), hdlr(b"soun"), atom(b"minf", &stbl)].concat(),
                ),
            ]
            .concat(),
        );
        let bytes = build_mp4(&[mvhd_v0(1000, 6000), trak], &payload);
        let mut demux = Mp4Demuxer::from_bytes(bytes).unwrap();
        assert!(!demux.has_unsupported_edits());
        let mut got = Vec::new();
        while let Some(p) = demux.read_packet().unwrap() {
            got.push((p.pts.unwrap(), p.data[0]));
        }
        // Media samples 0,1 at 0,1000; gap [2000..3000); media samples 4,5 at 3000,4000; repeat 0 at 5000.
        assert_eq!(got, [(0, 0), (1000, 1), (3000, 4), (4000, 5), (5000, 0)]);
    }

    /// One sound track: `count` samples of 4 bytes and `delta` ticks, all in a chunk that
    /// claims `per_chunk` of them.
    fn sound_track(count: u32, delta: u32, per_chunk: u32) -> Mp4Demuxer {
        let stbl = atom(
            b"stbl",
            &[
                stsd_one(&audio_entry_v0(b"sowt", 2, 48_000, &[])),
                stts_uniform(count, delta),
                stsc_one_chunk(per_chunk),
                stsz_fixed(4, count),
                stco_one(8),
            ]
            .concat(),
        );
        let ticks = count * delta;
        let trak = atom(
            b"trak",
            &[
                tkhd_v0(1, ticks, identity_matrix(), 0, 0),
                atom(
                    b"mdia",
                    &[mdhd_v0(48_000, ticks), hdlr(b"soun"), atom(b"minf", &stbl)].concat(),
                ),
            ]
            .concat(),
        );
        let payload: Vec<u8> = (0..count).flat_map(|i| [i as u8; 4]).collect();
        Mp4Demuxer::from_bytes(build_mp4(&[mvhd_v0(1000, 1), trak], &payload)).unwrap()
    }

    fn packets(demux: &mut Mp4Demuxer) -> Vec<(Option<i64>, Option<i64>, usize, u8)> {
        let mut got = Vec::new();
        while let Some(p) = demux.read_packet().unwrap() {
            got.push((p.pts, p.duration, p.data.len(), p.data[0]));
        }
        got
    }

    #[test]
    fn uncompressed_sound_reads_in_packets_of_1024_samples_like_ffmpeg() {
        // One-tick samples of fixed size: FFmpeg's mov_build_index cuts each chunk into packets of
        // up to 1024 samples. One entry per sample put a 5-minute 48 kHz PCM track (14 M samples)
        // over the sample budget, and the whole sound track was dropped.
        let mut demux = sound_track(3000, 1, 3000);
        assert_eq!(
            packets(&mut demux),
            [
                (Some(0), Some(1024), 4096, 0),
                (Some(1024), Some(1024), 4096, 0),
                (Some(2048), Some(952), 3808, 0)
            ]
        );
        assert_eq!(sound_track(14_029_504, 1, 14_029_504).streams().len(), 1);
    }

    #[test]
    fn a_last_chunk_claiming_more_samples_than_the_table_stops_at_the_sample_count() {
        // A ProRes export's PCM track: `stsc` gives its last chunk 1216 samples where `stsz` holds
        // only 704 more. FFmpeg's mov_build_index stops at the sample count; so does this, rather
        // than dropping the whole sound track.
        assert_eq!(
            packets(&mut sound_track(4, 1, 6)),
            [(Some(0), Some(4), 16, 0)]
        );
        let got = packets(&mut sound_track(4, 2, 6));
        assert_eq!(got.iter().map(|p| p.3).collect::<Vec<_>>(), [0, 1, 2, 3]);
    }

    #[test]
    fn sample_memory_budget_exceeds_old_2m_cap_and_rejects_oversized_tables() {
        // 2,000,050 samples (above the old 2,000,000 limit) fit cleanly within the 256 MiB budget.
        // Two-tick samples keep one entry each (one-tick sound is read in 1024-sample packets).
        let n = 2_000_050u32;
        let stbl = atom(
            b"stbl",
            &[
                stsd_one(&audio_entry_v0(b"sowt", 2, 48_000, &[])),
                stts_uniform(n, 2),
                stsc_one_chunk(n),
                stsz_fixed(1, n),
                stco_one(8),
            ]
            .concat(),
        );
        let trak = atom(
            b"trak",
            &[
                tkhd_v0(1, n, identity_matrix(), 0, 0),
                atom(
                    b"mdia",
                    &[mdhd_v0(1000, 2 * n), hdlr(b"soun"), atom(b"minf", &stbl)].concat(),
                ),
            ]
            .concat(),
        );
        let bytes = build_mp4(&[mvhd_v0(1000, n), trak], &[0x42; 64]);
        let mut demux = Mp4Demuxer::from_bytes(bytes).unwrap();
        assert_eq!(demux.tracks[0].samples.len(), n as usize);
        // Binary-search seek on 2M+ samples runs in O(log N).
        demux
            .seek(Duration::from_millis(1_500_000), SeekMode::Keyframe)
            .unwrap();
        assert_eq!(demux.tracks[0].cursor, 750_000);

        // Claiming 17M samples exceeds the memory/count cap and is rejected before allocating.
        let too_many = 17_000_000u32;
        let bad_stbl = atom(
            b"stbl",
            &[
                stsd_one(&audio_entry_v0(b"sowt", 2, 48_000, &[])),
                stts_uniform(too_many, 2),
                stsc_one_chunk(too_many),
                stsz_fixed(1, too_many),
                stco_one(8),
            ]
            .concat(),
        );
        let bad_trak = atom(
            b"trak",
            &[
                tkhd_v0(1, too_many, identity_matrix(), 0, 0),
                atom(
                    b"mdia",
                    &[
                        mdhd_v0(1000, too_many),
                        hdlr(b"soun"),
                        atom(b"minf", &bad_stbl),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        );
        let bad_bytes = build_mp4(&[mvhd_v0(1000, too_many), bad_trak], &[0; 16]);
        assert!(Mp4Demuxer::from_bytes(bad_bytes).is_err());
    }

    #[test]
    fn parses_pasp_display_shape_tkhd_rotation_and_chpl_chapters() {
        let pasp = atom(
            b"pasp",
            &[40u32.to_be_bytes(), 33u32.to_be_bytes()].concat(),
        );
        let entry = video_entry(b"vp09", 704, 480, &pasp);
        let stbl = atom(
            b"stbl",
            &[
                stsd_one(&entry),
                stts_uniform(1, 1000),
                stsc_one_chunk(1),
                stsz_fixed(4, 1),
                stco_one(8),
            ]
            .concat(),
        );
        // 90° CW matrix: a=0, b=+1, c=-1, d=0
        let rot90 = [0, 0x10000, 0, -0x10000, 0, 0, 0, 0, 0x4000_0000];
        let rot180 = [-0x10000, 0, 0, 0, -0x10000, 0, 0, 0, 0x4000_0000];
        let rot270 = [0, -0x10000, 0, 0x10000, 0, 0, 0, 0, 0x4000_0000];
        for (mat, expected) in [
            (identity_matrix(), 0u16),
            (rot90, 90),
            (rot180, 180),
            (rot270, 270),
        ] {
            let mut chpl_body = vec![0, 0, 0, 0, 2]; // v1 reserved(4) + count=2
            // Chapter 1: 0 s "Opening"
            chpl_body.extend_from_slice(&0u64.to_be_bytes());
            chpl_body.push(7);
            chpl_body.extend_from_slice(b"Opening");
            // Chapter 2: 12.5 s (125_000_000 * 100 ns) "Episode"
            chpl_body.extend_from_slice(&125_000_000u64.to_be_bytes());
            chpl_body.push(7);
            chpl_body.extend_from_slice(b"Episode");
            let udta = atom(b"udta", &full_atom(b"chpl", 1, 0, &chpl_body));
            let trak = atom(
                b"trak",
                &[
                    tkhd_v0(1, 1000, mat, 704, 480),
                    atom(
                        b"mdia",
                        &[mdhd_v0(1000, 1000), hdlr(b"vide"), atom(b"minf", &stbl)].concat(),
                    ),
                ]
                .concat(),
            );
            let bytes = build_mp4(&[mvhd_v0(1000, 1000), trak, udta], &[0xaa; 4]);
            let demux = Mp4Demuxer::from_bytes(bytes).unwrap();
            assert_eq!(demux.display_shape(0), Some([16, 9]));
            assert_eq!(demux.rotation_degrees(0), expected);
            assert_eq!(
                demux.chapters(),
                &[
                    Chapter {
                        start: Duration::from_millis(0),
                        end: None,
                        name: "Opening".into(),
                    },
                    Chapter {
                        start: Duration::from_millis(12_500),
                        end: None,
                        name: "Episode".into(),
                    },
                ]
            );
        }
    }

    #[test]
    fn parses_tx3g_and_wvtt_subtitle_tracks_and_emits_packets() {
        let tx3g_sample = [&5u16.to_be_bytes()[..], b"Hello"].concat();
        let vttc_payload = atom(b"vttc", &atom(b"payl", b"WebVTT cue"));
        let mdat_data = [tx3g_sample.as_slice(), vttc_payload.as_slice()].concat();

        let tx3g_entry = atom(b"tx3g", &[0u8; 38]);
        let tx3g_stbl = atom(
            b"stbl",
            &[
                stsd_one(&tx3g_entry),
                stts_uniform(1, 2000),
                stsc_one_chunk(1),
                stsz_var(&[tx3g_sample.len() as u32]),
                stco_one(8),
            ]
            .concat(),
        );
        let tx3g_trak = atom(
            b"trak",
            &[
                tkhd_v0(1, 2000, identity_matrix(), 0, 0),
                atom(
                    b"mdia",
                    &[
                        mdhd_v0(1000, 2000),
                        hdlr(b"text"),
                        atom(b"minf", &tx3g_stbl),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        );

        let mut wvtt_body = vec![0u8; 8];
        wvtt_body.extend_from_slice(&atom(b"vttC", b"WEBVTT\n"));
        let wvtt_entry = atom(b"wvtt", &wvtt_body);
        let wvtt_stbl = atom(
            b"stbl",
            &[
                stsd_one(&wvtt_entry),
                stts_uniform(1, 2000),
                stsc_one_chunk(1),
                stsz_var(&[vttc_payload.len() as u32]),
                stco_one(8 + tx3g_sample.len() as u32),
            ]
            .concat(),
        );
        let wvtt_trak = atom(
            b"trak",
            &[
                tkhd_v0(2, 2000, identity_matrix(), 0, 0),
                atom(
                    b"mdia",
                    &[
                        mdhd_v0(1000, 2000),
                        hdlr(b"subt"),
                        atom(b"minf", &wvtt_stbl),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        );

        let bytes = build_mp4(&[mvhd_v0(1000, 2000), tx3g_trak, wvtt_trak], &mdat_data);
        let mut demux = Mp4Demuxer::from_bytes(bytes).unwrap();
        assert_eq!(demux.streams().len(), 2);
        assert_eq!(demux.streams()[0].codec, Codec::MovText);
        assert_eq!(demux.streams()[1].codec, Codec::WebVtt);
        assert_eq!(demux.streams()[1].extradata, b"WEBVTT\n");

        let p0 = demux.read_packet().unwrap().unwrap();
        let p1 = demux.read_packet().unwrap().unwrap();
        assert_eq!((p0.stream, p0.data.as_slice()), (0, tx3g_sample.as_slice()));
        assert_eq!(
            (p1.stream, p1.data.as_slice()),
            (1, vttc_payload.as_slice())
        );
    }

    #[test]
    fn fmp4_seeks_directly_via_sidx_and_mfra_without_scanning_middle_fragments() {
        // Build a 3-fragment fMP4 (0s, 10s, 20s) where fragment 1 (10s) has corrupt `tfhd` so
        // seeking directly from start to 20s MUST jump via `sidx`/`mfra` without parsing frag 1.
        let make_fmp4 = |use_sidx: bool, use_mfra: bool| -> Vec<u8> {
            let stbl = atom(
                b"stbl",
                &[
                    stsd_one(&video_entry(b"vp09", 64, 64, &[])),
                    full_atom(b"stts", 0, 0, &0u32.to_be_bytes()),
                    full_atom(b"stsc", 0, 0, &0u32.to_be_bytes()),
                    stsz_fixed(0, 0),
                    full_atom(b"stco", 0, 0, &0u32.to_be_bytes()),
                    stss_list(&[]),
                ]
                .concat(),
            );
            let trak = atom(
                b"trak",
                &[
                    tkhd_v0(1, 0, identity_matrix(), 64, 64),
                    atom(
                        b"mdia",
                        &[mdhd_v0(1000, 0), hdlr(b"vide"), atom(b"minf", &stbl)].concat(),
                    ),
                ]
                .concat(),
            );
            let trex = full_atom(
                b"trex",
                0,
                0,
                &[
                    1u32.to_be_bytes(),
                    1u32.to_be_bytes(),
                    1000u32.to_be_bytes(),
                    4u32.to_be_bytes(),
                    0u32.to_be_bytes(),
                ]
                .concat(),
            );
            let moov = atom(
                b"moov",
                &[mvhd_v0(1000, 30_000), trak, atom(b"mvex", &trex)].concat(),
            );
            let make_frag = |dts_ms: u32, payload: [u8; 4]| -> Vec<u8> {
                // Build moof with tfhd(default-base-is-moof) + tfdt + trun(data_offset), then mdat.
                let tfhd = full_atom(b"tfhd", 0, 0x02_0000, &1u32.to_be_bytes());
                let tfdt = full_atom(b"tfdt", 0, 0, &dts_ms.to_be_bytes());
                let trun_placeholder = full_atom(
                    b"trun",
                    0,
                    0x00_0001,
                    &[1u32.to_be_bytes(), 0u32.to_be_bytes()].concat(),
                );
                let traf_size = 8 + tfhd.len() + tfdt.len() + trun_placeholder.len();
                let moof_size = 8 + traf_size;
                let data_offset = (moof_size + 8) as u32; // payload starts right after mdat header
                let trun = full_atom(
                    b"trun",
                    0,
                    0x00_0001,
                    &[1u32.to_be_bytes(), data_offset.to_be_bytes()].concat(),
                );
                let moof = atom(b"moof", &atom(b"traf", &[tfhd, tfdt, trun].concat()));
                let mdat = atom(b"mdat", &payload);
                [moof, mdat].concat()
            };
            let f0 = make_frag(0, *b"FRG0");
            let f1 = make_frag(10_000, *b"FRG1");
            let f2 = make_frag(20_000, *b"FRG2");

            let mut file_bytes = moov;
            let sidx_bytes = if use_sidx {
                let mut body = Vec::new();
                body.extend_from_slice(&1u32.to_be_bytes()); // ref_ID
                body.extend_from_slice(&1000u32.to_be_bytes()); // timescale
                body.extend_from_slice(&0u32.to_be_bytes()); // earliest_presentation_time
                body.extend_from_slice(&0u32.to_be_bytes()); // first_offset
                body.extend_from_slice(&0u16.to_be_bytes()); // reserved
                body.extend_from_slice(&3u16.to_be_bytes()); // ref_count
                for (sz, dur) in [
                    (f0.len(), 10_000u32),
                    (f1.len(), 10_000),
                    (f2.len(), 10_000),
                ] {
                    body.extend_from_slice(&(sz as u32).to_be_bytes());
                    body.extend_from_slice(&dur.to_be_bytes());
                    body.extend_from_slice(&0x8000_0000u32.to_be_bytes()); // starts_with_SAP
                }
                full_atom(b"sidx", 0, 0, &body)
            } else {
                vec![]
            };
            file_bytes.extend_from_slice(&sidx_bytes);
            let off0 = file_bytes.len() as u32;
            file_bytes.extend_from_slice(&f0);
            let off1 = file_bytes.len() as u32;
            file_bytes.extend_from_slice(&f1);
            let off2 = file_bytes.len() as u32;
            file_bytes.extend_from_slice(&f2);

            if use_mfra {
                let mut tfra_body = Vec::new();
                tfra_body.extend_from_slice(&1u32.to_be_bytes()); // track_id
                tfra_body.extend_from_slice(&0u32.to_be_bytes()); // 1-byte traf/trun/sample nums
                tfra_body.extend_from_slice(&3u32.to_be_bytes()); // count
                for (t, off) in [(0u32, off0), (10_000, off1), (20_000, off2)] {
                    tfra_body.extend_from_slice(&t.to_be_bytes());
                    tfra_body.extend_from_slice(&off.to_be_bytes());
                    tfra_body.extend_from_slice(&[1, 1, 1]);
                }
                let tfra = full_atom(b"tfra", 0, 0, &tfra_body);
                let mfra_total = (8 + tfra.len() + 16) as u32;
                let mfro = full_atom(b"mfro", 0, 0, &mfra_total.to_be_bytes());
                let mfra = atom(b"mfra", &[tfra, mfro].concat());
                file_bytes.extend_from_slice(&mfra);
            }
            file_bytes
        };

        for (use_sidx, use_mfra) in [(true, false), (false, true)] {
            let bytes = make_fmp4(use_sidx, use_mfra);
            let mut demux = Mp4Demuxer::from_bytes(bytes).unwrap();
            assert_eq!(demux.frag_index.len(), 3, "sidx={use_sidx} mfra={use_mfra}");
            assert_eq!(demux.keyframe_times(), None, "fragments are indexed lazily");
            // Jump straight to fragment 2 (20 s), proving fragment 0 and 1 were NOT scanned.
            demux
                .seek(Duration::from_secs(20), SeekMode::Keyframe)
                .unwrap();
            assert_eq!(
                demux.tracks[0].samples.len(),
                1,
                "sidx={use_sidx} mfra={use_mfra} must jump directly without scanning prior fragments"
            );
            let p = demux.read_packet().unwrap().unwrap();
            assert_eq!((p.pts, p.data.as_slice()), (Some(20_000), &b"FRG2"[..]));

            demux
                .seek(Duration::from_secs(0), SeekMode::Keyframe)
                .unwrap();
            assert_eq!(demux.tracks[0].samples.len(), 1);
            let p = demux.read_packet().unwrap().unwrap();
            assert_eq!((p.pts, p.data.as_slice()), (Some(0), &b"FRG0"[..]));

            demux
                .seek(Duration::from_secs(10), SeekMode::Keyframe)
                .unwrap();
            assert_eq!(demux.tracks[0].samples.len(), 1);
            let p = demux.read_packet().unwrap().unwrap();
            assert_eq!((p.pts, p.data.as_slice()), (Some(10_000), &b"FRG1"[..]));
        }
    }

    #[test]
    fn keyframe_times_list_the_video_sync_samples() {
        let payload: Vec<u8> = (0u8..6).flat_map(|i| [i; 4]).collect();
        let stbl = atom(
            b"stbl",
            &[
                stsd_one(&video_entry(b"vp09", 64, 64, &[])),
                stts_uniform(6, 1000),
                stsc_one_chunk(6),
                stsz_fixed(4, 6),
                stco_one(8),
                stss_list(&[1, 4]),
            ]
            .concat(),
        );
        let trak = atom(
            b"trak",
            &[
                tkhd_v0(1, 6000, identity_matrix(), 64, 64),
                atom(
                    b"mdia",
                    &[mdhd_v0(1000, 6000), hdlr(b"vide"), atom(b"minf", &stbl)].concat(),
                ),
            ]
            .concat(),
        );
        let demux =
            Mp4Demuxer::from_bytes(build_mp4(&[mvhd_v0(1000, 6000), trak], &payload)).unwrap();
        assert_eq!(
            demux.keyframe_times(),
            Some(vec![Duration::ZERO, Duration::from_secs(3)])
        );
    }

    #[test]
    fn multi_segment_video_edit_backs_up_to_preceding_sync_sample() {
        // 6 video frames at 0, 1000, 2000, 3000, 4000, 5000 ms; keyframes at sample 1 (0ms) and 4 (3000ms).
        let payload: Vec<u8> = (0u8..6).flat_map(|i| [i; 4]).collect();
        // Edit list: [0..1s] from media 0, then jump to media 4000ms (non-keyframe!) for 2s.
        let mut elst_body = Vec::new();
        elst_body.extend_from_slice(&2u32.to_be_bytes());
        for (dur, media_t) in [(1000u32, 0i32), (2000, 4000)] {
            elst_body.extend_from_slice(&dur.to_be_bytes());
            elst_body.extend_from_slice(&media_t.to_be_bytes());
            elst_body.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        }
        let edts = atom(b"edts", &full_atom(b"elst", 0, 0, &elst_body));
        let stbl = atom(
            b"stbl",
            &[
                stsd_one(&video_entry(b"vp09", 64, 64, &[])),
                stts_uniform(6, 1000),
                stsc_one_chunk(6),
                stsz_fixed(4, 6),
                stco_one(8),
                stss_list(&[1, 4]),
            ]
            .concat(),
        );
        let trak = atom(
            b"trak",
            &[
                tkhd_v0(1, 6000, identity_matrix(), 64, 64),
                edts,
                atom(
                    b"mdia",
                    &[mdhd_v0(1000, 6000), hdlr(b"vide"), atom(b"minf", &stbl)].concat(),
                ),
            ]
            .concat(),
        );
        let bytes = build_mp4(&[mvhd_v0(1000, 3000), trak], &payload);
        let mut demux = Mp4Demuxer::from_bytes(bytes).unwrap();
        assert!(!demux.has_unsupported_edits());
        let mut got = Vec::new();
        while let Some(p) = demux.read_packet().unwrap() {
            got.push((p.pts.unwrap(), p.keyframe, p.data[0]));
        }
        // Segment 1 emits sample 0 (pts 0, key). Segment 2 starts at media 4000ms, so it backs
        // up to keyframe sample 3 (media 3000ms -> shifted pts 0, key) followed by samples 4, 5.
        assert_eq!(
            got,
            [
                (0, true, 0),
                (0, true, 3),
                (1000, false, 4),
                (2000, false, 5)
            ]
        );
    }
}
