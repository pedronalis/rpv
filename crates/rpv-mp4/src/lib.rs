//! Bounded ISO BMFF demuxing: sample tables, fragmented runs and basic edit lists.
mod color;
use rpv_core::{
    container::{Input, invalid},
    *,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};
const MAX_SAMPLES: usize = 2_000_000;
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
fn entries(d: &[u8], stride: usize) -> Result<Vec<&[u8]>> {
    let n = u32at(d, 4)? as usize;
    if n > MAX_SAMPLES
        || n.checked_mul(stride)
            .and_then(|v| v.checked_add(8))
            .is_none_or(|v| v > d.len())
    {
        return Err(invalid("table count exceeds data"));
    }
    Ok(d[8..8 + n * stride].chunks_exact(stride).collect())
}
fn sum(a: i64, b: i64) -> Result<i64> {
    a.checked_add(b)
        .ok_or_else(|| invalid("timestamp overflow"))
}
#[derive(Clone, Copy, Default)]
struct Defaults {
    duration: u32,
    size: u32,
    flags: u32,
}
struct Track {
    video_metadata: Option<rpv_core::video_metadata::FrameMetadata>,
    dolby_vision_profile: Option<u8>,
    id: u32,
    info: StreamInfo,
    shift: i64,
    /// Container-declared priming, in media samples.
    trim_start: u64,
    edit_end: Option<i64>,
    unsupported_edits: bool,
    /// A non-negative edit list exists; it overrides `iTunSMPB`, as in FFmpeg.
    uses_edit_list: bool,
    samples: Vec<Sample>,
    next_dts: i64,
    defaults: Defaults,
}
#[derive(Clone, Copy)]
struct Sample {
    stream: u32,
    offset: u64,
    size: u32,
    pts: i64,
    dts: i64,
    duration: i64,
    key: bool,
}
pub struct Mp4Demuxer {
    input: Input,
    streams: Vec<StreamInfo>,
    tracks: Vec<Track>,
    samples: Vec<Sample>,
    cursor: usize,
    duration: Option<Duration>,
    scan: u64,
    scanned: usize,
    /// mdat payload ranges in file order, so a binary search finds the one holding a sample.
    media: Vec<(u64, u64)>,
    remaining: usize,
    /// trex defaults of every track, kept for dropped tracks so their fragments can be stepped over.
    trex: BTreeMap<u32, Defaults>,
    /// After a seek: video samples before this index precede the keyframe and are skipped.
    skip_video_before: usize,
    /// The iTunes `covr` picture, which the player shows for an audio-only file.
    attachments: Vec<Attachment>,
    /// FFmpeg's `start_time` when above zero, e.g. after an initial empty edit.
    start: Option<Duration>,
}
fn header(input: &mut Input, at: u64) -> Result<(Vec<u8>, u64, u64)> {
    let bytes = input.read(at, (input.len - at).min(16))?;
    let short = be(&bytes, 0, 4)?;
    let (size, prefix) = match short {
        0 => (input.len - at, 8),
        1 => (be(&bytes, 8, 8)?, 16),
        v => (v, 8),
    };
    if size < prefix {
        return Err(invalid("undersize atom"));
    }
    let end = at
        .checked_add(size)
        .ok_or_else(|| invalid("atom offset overflow"))?;
    let kind = bytes
        .get(4..8)
        .ok_or_else(|| invalid("truncated atom"))?
        .to_vec();
    Ok((kind, at + prefix, end))
}
impl Mp4Demuxer {
    /// The player must delegate discontinuous/repeated or rate-adjusted edits.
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
            if kind == b"mdat" {
                media.push((start, end));
            }
            scan = end.min(input.len);
            if kind == b"moov" {
                movie = Some(input.read(start, end - start)?);
                break;
            }
        }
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
        let mut count = 0;
        let mut original_index = 0;
        for a in atoms(&movie, 0)? {
            if &a.kind == b"trak" {
                if original_index >= 256 {
                    return Err(invalid("too many tracks"));
                }
                // A track that cannot be read is dropped; the others still play.
                if let Ok(t) = parse_track(a.data, original_index, scale)
                    && !tracks.iter().any(|x: &Track| x.id == t.id)
                {
                    count += t.samples.len();
                    if count > MAX_SAMPLES {
                        return Err(invalid("total sample limit"));
                    }
                    tracks.push(t);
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
        if let Some(mvex) = optional(&movie, b"mvex")? {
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
        let mut samples = Vec::new();
        for t in &mut tracks {
            samples.append(&mut t.samples);
        }
        let samples = interleave(samples, &streams);
        let mut duration =
            (ticks > 0 && ticks != u64::MAX && ticks != u32::MAX as u64).then(|| {
                Duration::new(
                    ticks / scale as u64,
                    ((ticks % scale as u64) * 1_000_000_000 / scale as u64) as u32,
                )
            });
        let start = start_time(&samples, &streams);
        if let (Some(start), Some(end)) = (start, duration) {
            // The movie timeline starts at zero, so its duration is where the file ends.
            duration = Some(end.saturating_sub(start));
        }
        Ok(Self {
            input,
            streams,
            tracks,
            samples,
            cursor: 0,
            duration,
            scan,
            scanned,
            media,
            remaining: MAX_SAMPLES - count,
            trex,
            skip_video_before: 0,
            attachments: covr_picture(&movie).into_iter().collect(),
            start,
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
        if kind == b"mdat" {
            self.media.push((start, end));
        }
        if kind == b"moof"
            && let Ok(data) = self.input.read(start, end - start)
        {
            // An invalid fragment is isolated; previously indexed media remains playable.
            let _ = parse_fragment(
                &data,
                start,
                at,
                &mut self.tracks,
                &self.trex,
                &mut self.remaining,
            );
            let mut batch = Vec::new();
            for t in &mut self.tracks {
                batch.append(&mut t.samples);
            }
            self.samples.extend(interleave(batch, &self.streams));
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
    fn dolby_vision_profile(&self, stream: u32) -> Option<u8> {
        self.tracks
            .iter()
            .find(|t| t.info.index == stream)?
            .dolby_vision_profile
    }
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    fn attachments(&self) -> &[Attachment] {
        &self.attachments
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
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            while self.cursor >= self.samples.len() && self.scan_next() {}
            let Some(s) = self.samples.get(self.cursor).copied() else {
                return Ok(None);
            };
            self.cursor += 1;
            if self.cursor <= self.skip_video_before
                && self
                    .streams
                    .iter()
                    .any(|t| t.index == s.stream && t.kind == StreamKind::Video)
            {
                continue;
            }
            let Some(end) = s
                .offset
                .checked_add(s.size as u64)
                .filter(|&e| e <= self.input.len)
            else {
                continue;
            };
            if s.size as u64 > rpv_core::container::MAX_ELEMENT {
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
            let info = self.streams.iter().find(|t| t.index == s.stream).unwrap();
            if !valid_sample(&data, info) {
                continue;
            }
            return Ok(Some(Packet {
                stream: s.stream,
                pts: Some(s.pts),
                dts: Some(s.dts),
                duration: Some(s.duration),
                keyframe: s.key,
                data,
            }));
        }
    }
    fn seek(&mut self, to: Duration, _: SeekMode) -> Result<()> {
        // Video keyframes decide where playback resumes; an audio-only file (music) seeks on
        // its first audio track, whose samples are all sync samples.
        let video = self
            .streams
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .or_else(|| self.streams.iter().find(|s| s.kind == StreamKind::Audio))
            .ok_or_else(|| Error::Unsupported("seek requires a video or audio track".into()))?;
        let (id, video_base) = (video.index, video.time_base);
        let target = to.as_secs_f64();
        // Index fragments until a video sample at or past the target is known; only new samples are checked.
        let mut checked = 0;
        while !self.samples[checked..]
            .iter()
            .any(|s| s.stream == id && seconds(s.pts, video_base) >= target)
        {
            checked = self.samples.len();
            if !self.scan_next() {
                break;
            }
        }
        let key = self
            .samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.stream == id && s.key && seconds(s.pts, video_base) <= target)
            .max_by_key(|(_, s)| s.pts)
            .or_else(|| {
                self.samples
                    .iter()
                    .enumerate()
                    .find(|(_, s)| s.stream == id && s.key)
            })
            .map(|(i, s)| (i, seconds(s.pts, video_base)))
            .ok_or_else(|| invalid("no video sync sample"))?;
        // Audio and subtitles stored before the keyframe but due after it still have to play.
        let base = |stream: u32| {
            self.streams
                .iter()
                .find(|t| t.index == stream)
                .map(|t| t.time_base)
        };
        let first = self.samples[..key.0]
            .iter()
            .position(|s| {
                s.stream != id && base(s.stream).is_some_and(|b| seconds(s.pts, b) >= key.1)
            })
            .unwrap_or(key.0);
        self.cursor = first;
        self.skip_video_before = key.0;
        Ok(())
    }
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

fn parse_track(data: &[u8], index: u32, movie_scale: u32) -> Result<Track> {
    let tkhd = child(data, b"tkhd")?;
    let version = be(tkhd, 0, 1)?;
    if version > 1 {
        return Err(invalid("track version"));
    }
    let id = u32at(tkhd, if version == 1 { 20 } else { 12 })?;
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
    parse_description(
        child(stbl, b"stsd")?,
        &mut info,
        &mut video_metadata,
        &mut dolby_vision_profile,
    )?;
    let mut shift = 0;
    let mut trim_start = 0u64;
    let mut edit_end = None;
    let mut unsupported_edits = false;
    let mut uses_edit_list = false;
    if let Some(edts) = optional(data, b"edts")? {
        let elst = child(edts, b"elst")?;
        let v = be(elst, 0, 1)?;
        if v > 1 {
            return Err(invalid("edit version"));
        }
        // Direct demuxing keeps its resilient first-edit behavior. The player delegates
        // discontinuous or rate-adjusted edits rather than silently changing the program.
        let n = if v == 1 { 8 } else { 4 };
        let rows = entries(elst, if v == 1 { 20 } else { 12 })?;
        let mut segments = 0;
        for row in &rows {
            if signed(row, n, n)? >= 0 {
                segments += 1;
            }
            if be(row, n * 2, 4)? != 0x10000 {
                unsupported_edits = true;
            }
        }
        unsupported_edits |= segments > 1;
        for row in rows {
            let duration = be(row, 0, n)?;
            let media_time = signed(row, n, n)?;
            if media_time == -1 {
                let converted = (duration as u128 * scale as u128 / movie_scale as u128)
                    .min(i64::MAX as u128) as i64;
                shift = sum(shift, converted)?;
            } else if media_time >= 0 {
                uses_edit_list = true;
                if info.kind == StreamKind::Audio && !unsupported_edits {
                    let ticks = (duration as u128 * scale as u128 + movie_scale as u128 / 2)
                        / movie_scale as u128;
                    edit_end = Some(sum(
                        shift,
                        i64::try_from(ticks).map_err(|_| invalid("edit end overflow"))?,
                    )?);
                }
                trim_start = if info.kind == StreamKind::Audio {
                    ((media_time as u128 * info.sample_rate as u128 + scale as u128 / 2)
                        / scale as u128)
                        .min(u64::MAX as u128) as u64
                } else {
                    0
                };
                shift = sum(shift, -media_time)?;
                break;
            }
        }
    }
    let mut track = Track {
        video_metadata,
        dolby_vision_profile,
        id,
        info,
        shift,
        trim_start,
        edit_end,
        unsupported_edits,
        uses_edit_list,
        samples: Vec::new(),
        next_dts: 0,
        defaults: Defaults::default(),
    };
    parse_samples(stbl, &mut track)?;
    Ok(track)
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

/// Priming samples declared by an Apple `iTunSMPB` string inside `moov/udta/meta/ilst`.
///
/// FFmpeg only consumes the priming field (and ignores the remainder/original-sample fields),
/// so the native path does the same and leaves the tail to normal decoding.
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

fn parse_description(
    data: &[u8],
    info: &mut StreamInfo,
    metadata: &mut Option<rpv_core::video_metadata::FrameMetadata>,
    dolby_vision_profile: &mut Option<u8>,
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
        b"tx3g" => return Err(Error::Unsupported("timed text sample entry".into())),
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
        StreamKind::Subtitle => return Ok(()),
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
    for c in atoms(children, 0)? {
        color::update(&c.kind, c.data, metadata);
        match &c.kind {
            b"avcC" | b"hvcC" | b"av1C" => info.extradata = c.data.to_vec(),
            b"dvcC" | b"dvvC" | b"dvwC" if c.data.len() >= 4 => {
                *dolby_vision_profile = Some((c.data[2] >> 1) & 0x7f);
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
                    if rate > 0 {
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
        info.sample_rate = ((bits >> 44) & 0xfffff) as u32;
        info.channels = (((bits >> 41) & 7) + 1) as u16;
    }
    // MPEG-4 AudioSpecificConfig carries the actual channel configuration.
    if info.codec == Codec::Aac && info.extradata.len() >= 2 {
        let channel = (info.extradata[1] >> 3) & 15;
        let channels = [0, 1, 2, 3, 4, 5, 6, 8];
        if let Some(&n) = channels.get(channel as usize)
            && n > 0
        {
            info.channels = n;
        }
    }
    Ok(())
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
fn parse_samples(stbl: &[u8], track: &mut Track) -> Result<()> {
    let stsz = child(stbl, b"stsz")?;
    let fixed = u32at(stsz, 4)?;
    let n = u32at(stsz, 8)? as usize;
    if n > MAX_SAMPLES {
        return Err(invalid("sample count limit"));
    }
    if n == 0 {
        return Ok(());
    }
    let sizes = if fixed != 0 {
        vec![fixed; n]
    } else {
        let need = 12 + n * 4;
        if stsz.len() < need {
            return Err(invalid("truncated sample sizes"));
        }
        (0..n)
            .map(|i| u32at(stsz, 12 + i * 4))
            .collect::<Result<Vec<_>>>()?
    };
    let mut durations = Vec::with_capacity(n);
    for row in entries(child(stbl, b"stts")?, 8)? {
        let count = u32at(row, 0)? as usize;
        let delta = u32at(row, 4)?;
        if durations.len() + count > n {
            return Err(invalid("time table exceeds sample count"));
        }
        durations.resize(durations.len() + count, delta);
    }
    if durations.len() != n {
        return Err(invalid("incomplete decode times"));
    }
    let mut offsets = vec![0i64; n];
    if let Some(ctts) = optional(stbl, b"ctts")? {
        let version = be(ctts, 0, 1)?;
        if version > 1 {
            return Err(invalid("composition time version"));
        }
        let mut at = 0usize;
        for row in entries(ctts, 8)? {
            let count = u32at(row, 0)? as usize;
            let end = at
                .checked_add(count)
                .filter(|&v| v <= n)
                .ok_or_else(|| invalid("composition count"))?;
            // Signed in both versions: v0 writers store negative offsets too, and FFmpeg reads them so.
            let value = signed(row, 4, 4)?;
            offsets[at..end].fill(value);
            at = end;
        }
        if at != n {
            return Err(invalid("incomplete composition times"));
        }
    }
    let chunks = if let Some(stco) = optional(stbl, b"stco")? {
        entries(stco, 4)?
            .iter()
            .map(|d| be(d, 0, 4))
            .collect::<Result<Vec<_>>>()?
    } else {
        entries(child(stbl, b"co64")?, 8)?
            .iter()
            .map(|d| be(d, 0, 8))
            .collect::<Result<Vec<_>>>()?
    };
    let mapping = entries(child(stbl, b"stsc")?, 12)?
        .into_iter()
        .map(|r| Ok((u32at(r, 0)?, u32at(r, 4)?, u32at(r, 8)?)))
        .collect::<Result<Vec<_>>>()?;
    if mapping.first().is_none_or(|m| m.0 != 1)
        || mapping.windows(2).any(|m| m[0].0 >= m[1].0)
        || mapping.iter().any(|m| m.1 == 0)
    {
        return Err(invalid("invalid chunk mapping"));
    }
    let keys = optional(stbl, b"stss")?
        .map(|d| {
            entries(d, 4)?
                .into_iter()
                .map(|r| u32at(r, 0))
                .collect::<Result<BTreeSet<_>>>()
        })
        .transpose()?;
    let mut sample = 0;
    let mut row = 0;
    let mut dts = 0i64;
    for (i, &offset) in chunks.iter().enumerate() {
        while row + 1 < mapping.len() && mapping[row + 1].0 as usize <= i + 1 {
            row += 1;
        }
        let count = mapping[row].1 as usize;
        if sample + count > n {
            return Err(invalid("chunk exceeds sample count"));
        }
        let mut offset = offset;
        for _ in 0..count {
            let duration = durations[sample] as i64;
            let shifted = sum(dts, track.shift)?;
            track.samples.push(Sample {
                stream: track.info.index,
                offset,
                size: sizes[sample],
                dts: shifted,
                pts: sum(shifted, offsets[sample])?,
                duration,
                key: keys
                    .as_ref()
                    .is_none_or(|k| k.contains(&(sample as u32 + 1))),
            });
            offset = offset
                .checked_add(sizes[sample] as u64)
                .ok_or_else(|| invalid("sample offset overflow"))?;
            dts = sum(dts, duration)?;
            sample += 1;
        }
    }
    if sample != n {
        return Err(invalid("incomplete chunks"));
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
    remaining: &mut usize,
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
            // The budget is charged only for runs that really hold their samples.
            if track.is_some() {
                if n > *remaining {
                    return Err(invalid("fragment sample limit"));
                }
                *remaining -= n;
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
                    let shifted = sum(dts, track.shift)?;
                    track.samples.push(Sample {
                        stream: track.info.index,
                        offset: next,
                        size,
                        pts: sum(shifted, cts)?,
                        dts: shifted,
                        duration: duration as i64,
                        key: sample_flags & 0x10000 == 0,
                    });
                }
                next = next
                    .checked_add(size as u64)
                    .ok_or_else(|| invalid("fragment offset overflow"))?;
                dts = sum(dts, duration as i64)?;
            }
        }
        if let Some(track) = track {
            track.next_dts = dts;
        }
        implicit = next;
    }
    Ok(())
}

// Prefer nearby file positions, switching to DTS when streams diverge by over a second.
// This bounds decoder lead while retaining the packet order of the comparison oracle.
/// FFmpeg's `start_time`: the earliest presentation time among the first samples of each
/// audio and video track, edit-list delays included. Only a positive value is a start.
fn start_time(samples: &[Sample], streams: &[StreamInfo]) -> Option<Duration> {
    streams
        .iter()
        .filter(|s| matches!(s.kind, StreamKind::Video | StreamKind::Audio))
        .filter_map(|stream| {
            let pts = samples
                .iter()
                .filter(|s| s.stream == stream.index)
                .take(16)
                .map(|s| s.pts)
                .min()?;
            let tb = stream.time_base;
            (tb.den > 0 && tb.num > 0)
                .then(|| pts as i128 * tb.num as i128 * 1_000_000_000 / tb.den as i128)
        })
        .min()
        .filter(|&ns| ns > 0)
        .map(|ns| Duration::from_nanos(ns.min(u64::MAX as i128) as u64))
}

fn interleave(samples: Vec<Sample>, streams: &[StreamInfo]) -> Vec<Sample> {
    let n = samples.len();
    let mut tracks: Vec<Vec<Sample>> = (0..streams.len()).map(|_| Vec::new()).collect();
    for s in samples {
        let slot = streams.iter().position(|t| t.index == s.stream).unwrap();
        tracks[slot].push(s);
    }
    let mut cursors = vec![0; streams.len()];
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let mut best: Option<(usize, Sample, i128)> = None;
        for (i, t) in tracks.iter().enumerate() {
            if let Some(&s) = t.get(cursors[i]) {
                let den = streams[i].time_base.den as i128;
                let ticks = s.dts as i128 * 1_000_000;
                let micros = (ticks + if ticks >= 0 { den / 2 } else { -den / 2 }) / den;
                let choose = best.is_none_or(|(_, b, time)| {
                    let gap = micros.abs_diff(time);
                    (gap <= 1_000_000 && s.offset < b.offset) || (gap > 1_000_000 && micros < time)
                });
                if choose {
                    best = Some((i, s, micros));
                }
            }
        }
        let (i, s, _) = best.unwrap();
        out.push(s);
        cursors[i] += 1;
    }
    out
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
    #[test]
    fn audio_only_files_seek_on_their_audio_track_and_keep_their_cover() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rpv/tests/fixtures/audio-only/cover.m4a");
        let mut demux = Mp4Demuxer::open(&path).unwrap();
        assert_eq!(demux.streams().len(), 1);
        let cover = std::fs::read(path.with_file_name("cover.png")).unwrap();
        assert_eq!(demux.attachments().len(), 1);
        assert_eq!(demux.attachments()[0].data, cover);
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
        let mut entry = vec![0u8; 78];
        entry[24..26].copy_from_slice(&3840u16.to_be_bytes());
        entry[26..28].copy_from_slice(&2160u16.to_be_bytes());
        // dvcC payload: version 1.0, dv_profile = 5 -> byte 2 = (5 << 1) = 0x0a.
        let dvcc_payload = [1u8, 0, 5 << 1, 0x01, 0x00, 0, 0, 0];
        let mut dvcc = Vec::new();
        dvcc.extend_from_slice(&((8 + dvcc_payload.len()) as u32).to_be_bytes());
        dvcc.extend_from_slice(b"dvcC");
        dvcc.extend_from_slice(&dvcc_payload);
        entry.extend_from_slice(&dvcc);
        let mut sample_entry = Vec::new();
        sample_entry.extend_from_slice(&((8 + entry.len()) as u32).to_be_bytes());
        sample_entry.extend_from_slice(b"dvh1");
        sample_entry.extend_from_slice(&entry);
        let mut stsd = vec![0u8; 8];
        stsd[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&sample_entry);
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
        parse_description(&stsd, &mut info, &mut meta, &mut dv).unwrap();
        assert_eq!(info.codec, Codec::Hevc);
        assert_eq!(dv, Some(5));
    }
}
