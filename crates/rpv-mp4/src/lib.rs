//! Bounded ISO BMFF demuxing: sample tables, fragmented runs and basic edit lists.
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
    while !data.is_empty() {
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
    id: u32,
    info: StreamInfo,
    shift: i64,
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
    media: Vec<(u64, u64)>,
    remaining: usize,
    deferred: BTreeMap<u32, Packet>,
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
    pub fn open(path: &Path) -> Result<Self> {
        Self::parse(Input::open(path)?)
    }
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::parse(Input::memory(data))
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
                match parse_track(a.data, original_index, scale) {
                    Ok(t) => {
                        count += t.samples.len();
                        if count > MAX_SAMPLES {
                            return Err(invalid("total sample limit"));
                        }
                        tracks.push(t);
                    }
                    Err(Error::Unsupported(_)) => {}
                    Err(e) => return Err(e),
                }
                original_index += 1;
            }
        }
        if tracks.is_empty() {
            return Err(Error::Unsupported("no supported tracks".into()));
        }
        let mut ids = BTreeSet::new();
        for t in &tracks {
            if !ids.insert(t.id) {
                return Err(invalid("duplicate track ID"));
            }
        }
        if let Some(mvex) = optional(&movie, b"mvex")? {
            for a in atoms(mvex, 0)? {
                if &a.kind == b"trex" {
                    let id = u32at(a.data, 4)?;
                    if let Some(t) = tracks.iter_mut().find(|t| t.id == id) {
                        if u32at(a.data, 8)? != 1 {
                            continue;
                        }
                        t.defaults = Defaults {
                            duration: u32at(a.data, 12)?,
                            size: u32at(a.data, 16)?,
                            flags: u32at(a.data, 20)?,
                        };
                    }
                }
            }
        }
        let streams: Vec<_> = tracks.iter().map(|t| t.info.clone()).collect();
        let mut samples = Vec::new();
        for t in &mut tracks {
            samples.append(&mut t.samples);
        }
        let samples = interleave(samples, &streams);
        let duration = (ticks > 0 && ticks != u64::MAX && ticks != u32::MAX as u64).then(|| {
            Duration::new(
                ticks / scale as u64,
                ((ticks % scale as u64) * 1_000_000_000 / scale as u64) as u32,
            )
        });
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
            deferred: BTreeMap::new(),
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
        if kind == b"moof" {
            if let Ok(data) = self.input.read(start, end - start) {
                // An invalid fragment is isolated; previously indexed media remains playable.
                let _ = parse_fragment(&data, start, at, &mut self.tracks, &mut self.remaining);
                let mut batch = Vec::new();
                for t in &mut self.tracks {
                    batch.append(&mut t.samples);
                }
                self.samples.extend(interleave(batch, &self.streams));
            }
        }
        true
    }
}
impl Demuxer for Mp4Demuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    fn attachments(&self) -> &[Attachment] {
        &[]
    }
    fn duration(&self) -> Option<Duration> {
        self.duration
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            while self.cursor >= self.samples.len() && self.scan_next() {}
            let Some(s) = self.samples.get(self.cursor).copied() else {
                return Ok(self.deferred.pop_first().map(|(_, p)| p));
            };
            self.cursor += 1;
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
            while !self.media.iter().any(|&(a, b)| s.offset >= a && end <= b)
                && self.scan < self.input.len
            {
                if !self.scan_next() {
                    break;
                }
            }
            if !self.media.iter().any(|&(a, b)| s.offset >= a && end <= b) {
                continue;
            }
            let Ok(data) = self.input.read(s.offset, s.size as u64) else {
                continue;
            };
            let info = self.streams.iter().find(|t| t.index == s.stream).unwrap();
            if !valid_sample(&data, info) {
                continue;
            }
            let mut packet = Packet {
                stream: s.stream,
                pts: Some(s.pts),
                dts: Some(s.dts),
                duration: Some(s.duration),
                keyframe: s.key,
                data,
            };
            if info.codec == Codec::Mp3 {
                let byte = packet.data.get(1).copied().unwrap_or(0);
                let version = (byte >> 3) & 3;
                let layer = (byte >> 1) & 3;
                let samples = if layer == 3 {
                    384
                } else if layer == 1 && version != 3 {
                    576
                } else {
                    1152
                };
                packet.duration =
                    Some(samples * info.time_base.den / info.sample_rate.max(1) as i64);
            }
            // The comparison bridge's AC-3 parser releases an access unit after seeing the next one.
            if matches!(info.codec, Codec::Ac3 | Codec::Eac3) {
                let frames = if info.codec == Codec::Ac3 {
                    1536
                } else {
                    let byte = packet.data.get(4).copied().unwrap_or(0xc0);
                    if byte >> 6 == 3 {
                        1536
                    } else {
                        [256, 512, 768, 1536][((byte >> 4) & 3) as usize]
                    }
                };
                packet.duration =
                    Some(frames * info.time_base.den / info.sample_rate.max(1) as i64);
                if let Some(previous) = self.deferred.insert(s.stream, packet) {
                    return Ok(Some(previous));
                }
                continue;
            }
            return Ok(Some(packet));
        }
    }
    fn seek(&mut self, to: Duration, _: SeekMode) -> Result<()> {
        self.deferred.clear();
        let video = self
            .streams
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .ok_or_else(|| Error::Unsupported("seek requires a video sync track".into()))?;
        let id = video.index;
        let target = to.as_secs_f64() * video.time_base.den as f64;
        while !self
            .samples
            .iter()
            .any(|s| s.stream == id && s.pts as f64 >= target)
            && self.scan_next()
        {}
        let candidate = self
            .samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.stream == id && s.key && s.pts as f64 <= target)
            .max_by_key(|(_, s)| s.pts)
            .or_else(|| {
                self.samples
                    .iter()
                    .enumerate()
                    .find(|(_, s)| s.stream == id && s.key)
            });
        self.cursor = candidate
            .map(|(i, _)| i)
            .ok_or_else(|| invalid("no video sync sample"))?;
        Ok(())
    }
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
    let language: String = [10, 5, 0]
        .iter()
        .map(|&shift| (((lang >> shift) & 31) as u8 + 0x60) as char)
        .collect();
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
        language: Some(language),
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
    parse_description(child(stbl, b"stsd")?, &mut info)?;
    let mut shift = 0;
    if let Some(edts) = optional(data, b"edts")? {
        let elst = child(edts, b"elst")?;
        let v = be(elst, 0, 1)?;
        if v > 1 {
            return Err(invalid("edit version"));
        }
        let rows = entries(elst, if v == 1 { 20 } else { 12 })?;
        if rows.len() > 2 {
            return Err(Error::Unsupported("complex edit list".into()));
        }
        let mut normal = false;
        for row in rows {
            let n = if v == 1 { 8 } else { 4 };
            let duration = be(row, 0, n)?;
            let media_time = signed(row, n, n)?;
            if be(row, 2 * n, 4)? != 0x10000 {
                return Err(Error::Unsupported("edit playback rate".into()));
            }
            if media_time == -1 && !normal {
                let converted = (duration as u128 * scale as u128 / movie_scale as u128)
                    .min(i64::MAX as u128) as i64;
                shift = sum(shift, converted)?;
            } else if media_time >= 0 && !normal {
                shift = sum(shift, -media_time)?;
                normal = true;
            } else {
                return Err(Error::Unsupported("complex edit list".into()));
            }
        }
    }
    let mut track = Track {
        id,
        info,
        shift,
        samples: Vec::new(),
        next_dts: 0,
        defaults: Defaults::default(),
    };
    parse_samples(stbl, &mut track)?;
    Ok(track)
}
fn parse_description(data: &[u8], info: &mut StreamInfo) -> Result<()> {
    if u32at(data, 4)? != 1 {
        return Err(Error::Unsupported("multiple sample descriptions".into()));
    }
    let list = atoms(
        data.get(8..).ok_or_else(|| invalid("sample description"))?,
        0,
    )?;
    if list.len() != 1 {
        return Err(invalid("sample descriptions count"));
    }
    let a = list[0];
    info.codec = match &a.kind {
        b"avc1" | b"avc3" => Codec::H264,
        b"hev1" | b"hvc1" => Codec::Hevc,
        b"av01" => Codec::Av1,
        b"vp09" => Codec::Vp9,
        b"mp4a" => Codec::Aac,
        b"mp4v" => Codec::Mpeg4Asp,
        b"ac-3" => Codec::Ac3,
        b"ec-3" => Codec::Eac3,
        b"Opus" => Codec::Opus,
        b"fLaC" => Codec::Flac,
        b"alac" => return Err(Error::Unsupported("ALAC sample entry".into())),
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
            info.channels = be(a.data, 16, 2)? as u16;
            info.sample_rate = u32at(a.data, 24)? >> 16;
            match be(a.data, 8, 2)? {
                0 => 28,
                1 => 44,
                2 => 64,
                _ => return Err(Error::Unsupported("audio sample entry version".into())),
            }
        }
        StreamKind::Subtitle => return Ok(()),
    };
    let children = a
        .data
        .get(start..)
        .ok_or_else(|| invalid("truncated sample entry"))?;
    for c in atoms(children, 0)? {
        match &c.kind {
            b"avcC" | b"hvcC" | b"av1C" | b"alac" => info.extradata = c.data.to_vec(),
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
        if let Some(&n) = channels.get(channel as usize) {
            if n > 0 {
                info.channels = n;
            }
        }
    }
    Ok(())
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
        if let Some(n) = skip {
            if let Some(found) = decoder_config(
                payload
                    .get(n..)
                    .ok_or_else(|| invalid("descriptor prefix"))?,
                depth + 1,
                object,
            )? {
                return Ok(Some(found));
            }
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
            let value = if version == 1 {
                signed(row, 4, 4)?
            } else {
                u32at(row, 4)? as i64
            };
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
        || mapping.iter().any(|m| m.1 == 0 || m.2 != 1)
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
        let Some(track) = tracks.iter_mut().find(|t| t.id == id) else {
            continue;
        };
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
        if flags & 2 != 0 && read(4)? != 1 {
            return Err(Error::Unsupported("fragment sample description".into()));
        }
        let mut defaults = track.defaults;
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
            track.next_dts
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
            if n > *remaining {
                return Err(invalid("fragment sample limit"));
            }
            *remaining -= n;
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
            if at
                .checked_add(n * stride)
                .is_none_or(|end| end > data.len())
            {
                return Err(invalid("truncated run samples"));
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
                let cts = value(0x800, 0)?;
                let cts = if version == 1 {
                    cts as i32 as i64
                } else {
                    cts as i64
                };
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
                next = next
                    .checked_add(size as u64)
                    .ok_or_else(|| invalid("fragment offset overflow"))?;
                dts = sum(dts, duration as i64)?;
            }
        }
        track.next_dts = dts;
        implicit = next;
    }
    Ok(())
}

// Prefer nearby file positions, switching to DTS when streams diverge by over a second.
// This bounds decoder lead while retaining the packet order of the comparison oracle.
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

fn valid_sample(data: &[u8], info: &StreamInfo) -> bool {
    let count = match info.codec {
        Codec::H264 => info.extradata.get(4).map(|n| (n & 3) + 1),
        Codec::Hevc => info.extradata.get(21).map(|n| (n & 3) + 1),
        _ => return true,
    };
    let Some(count) = count else { return false };
    let mut at = 0usize;
    let mut units = 0;
    while at < data.len() {
        let Ok(n) = be(data, at, count as usize) else {
            return false;
        };
        at += count as usize;
        let Some(end) = at
            .checked_add(n as usize)
            .filter(|&e| n > 0 && e <= data.len())
        else {
            return false;
        };
        if data[at] & 0x80 != 0 {
            return false;
        }
        at = end;
        units += 1;
    }
    units > 0
}
