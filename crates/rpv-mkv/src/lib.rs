//! Native Matroska/EBML demuxer with bounded streaming reads.
use rpv_core::{container::*, *};
use std::{collections::VecDeque, path::Path, time::Duration};
mod reorder;
struct Track {
    number: u64,
    info: StreamInfo,
    default_ns: u64,
    delay_ns: u64,
    reorder: usize,
    pts: Vec<i64>,
    prefix: Vec<u8>,
}
#[derive(Clone, Copy)]
struct Cluster {
    data: u64,
    end: u64,
    time: i64,
}
pub struct MkvDemuxer {
    input: Input,
    tracks: Vec<Track>,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    clusters: Vec<Cluster>,
    cues: Vec<(i64, u64)>,
    scale: u64,
    duration: Option<Duration>,
    cluster: usize,
    cursor: u64,
    pending: VecDeque<Packet>,
}
impl MkvDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::parse(Input::open(path)?)
    }
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::parse(Input::memory(bytes))
    }
    fn parse(mut input: Input) -> Result<Self> {
        let len = input.len;
        let header = input.ebml(0, len)?;
        if header.id != 0x1a45dfa3 {
            return Err(invalid("missing EBML header"));
        }
        let head = input.read(header.data, header.end - header.data)?;
        if !elements(&head)?
            .iter()
            .any(|(id, data)| *id == 0x4282 && ["matroska", "webm"].contains(&text(data).as_str()))
        {
            return Err(invalid("not Matroska/WebM"));
        }
        let mut position = header.end;
        let segment = loop {
            let e = input.ebml(position, len)?;
            if e.id == 0x18538067 {
                break e;
            }
            position = e.end;
        };
        let segment_start = segment.data;
        let mut this = Self {
            input,
            tracks: vec![],
            streams: vec![],
            attachments: vec![],
            clusters: vec![],
            cues: vec![],
            scale: 1_000_000,
            duration: None,
            cluster: 0,
            cursor: 0,
            pending: VecDeque::new(),
        };
        let mut at = segment.data;
        let mut duration_ticks = None;
        while at < segment.end {
            let e = this.input.ebml(at, segment.end)?;
            match e.id {
                0x1549a966 => {
                    let data = this.input.read(e.data, e.end - e.data)?;
                    for (id, value) in elements(&data)? {
                        match id {
                            0x2ad7b1 => this.scale = uint(value)?,
                            0x4489 => duration_ticks = Some(float(value)?),
                            _ => (),
                        }
                    }
                    if this.scale == 0 || this.scale > 1_000_000_000 {
                        return Err(invalid("invalid timecode scale"));
                    }
                }
                0x1654ae6b => {
                    let data = this.input.read(e.data, e.end - e.data)?;
                    this.read_tracks(&data)?;
                }
                0x1941a469 => {
                    let data = this.input.read(e.data, e.end - e.data)?;
                    this.read_attachments(&data)?;
                }
                0x1c53bb6b => {
                    let data = this.input.read(e.data, e.end - e.data)?;
                    for (id, point) in elements(&data)? {
                        if id != 0xbb {
                            continue;
                        }
                        let mut time = 0;
                        let mut position = None;
                        for (id, value) in elements(point)? {
                            if id == 0xb3 {
                                time = uint(value)? as i64;
                            }
                            if id == 0xb7 {
                                for (id, value) in elements(value)? {
                                    if id == 0xf1 {
                                        position = Some(uint(value)?);
                                    }
                                }
                            }
                        }
                        if let Some(position) = position {
                            if let Some(absolute) = segment_start
                                .checked_add(position)
                                .filter(|&p| p < segment.end)
                            {
                                this.cues.push((time, absolute));
                            }
                        }
                    }
                }
                0x1f43b675 => {
                    let mut child = e.data;
                    let mut cluster = Cluster {
                        data: e.data,
                        end: e.end,
                        time: 0,
                    };
                    while child < e.end {
                        let c = this.input.ebml(child, e.end)?;
                        if c.id == 0x1f43b675 {
                            cluster.end = child;
                            break;
                        }
                        if c.id == 0xe7 {
                            cluster.time = uint(&this.input.read(c.data, c.end - c.data)?)? as i64;
                        }
                        child = c.end;
                        if !e.unknown && cluster.time != 0 {
                            break;
                        }
                    }
                    at = cluster.end;
                    this.clusters.push(cluster);
                    if this.clusters.len() > 1_000_000 {
                        return Err(invalid("too many clusters"));
                    }
                    continue;
                }
                _ => (),
            }
            if e.end <= at {
                return Err(invalid("EBML did not advance"));
            }
            at = e.end;
        }
        if this.tracks.is_empty() {
            return Err(invalid("no tracks"));
        }
        if let Some(ticks) = duration_ticks {
            let seconds = ticks * this.scale as f64 / 1e9;
            if (0.0..1e12).contains(&seconds) {
                this.duration = Some(Duration::from_secs_f64(seconds));
            }
        }
        for track in &mut this.tracks {
            track.info.time_base = Rational {
                num: this.scale as i64,
                den: 1_000_000_000,
            };
            let gcd = gcd(this.scale, 1_000_000_000);
            track.info.time_base.num /= gcd as i64;
            track.info.time_base.den /= gcd as i64;
            track.reorder = reorder::depth(&track.info.codec, &track.info.extradata)
                .unwrap_or(0)
                .min(16);
        }
        this.streams = this.tracks.iter().map(|t| t.info.clone()).collect();
        if let Some(c) = this.clusters.first() {
            this.cursor = c.data;
        }
        Ok(this)
    }
    fn read_tracks(&mut self, data: &[u8]) -> Result<()> {
        for (id, entry) in elements(data)? {
            if id != 0xae {
                continue;
            }
            if self.tracks.len() >= 256 {
                return Err(invalid("too many tracks"));
            }
            let mut track = Track {
                number: 0,
                info: StreamInfo {
                    index: self.tracks.len() as u32,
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
                },
                default_ns: 0,
                delay_ns: 0,
                reorder: 0,
                pts: vec![],
                prefix: vec![],
            };
            let mut kind = 0;
            for (id, value) in elements(entry)? {
                match id {
                    0xd7 => track.number = uint(value)?,
                    0x83 => kind = uint(value)?,
                    0x86 => track.info.codec = codec(&text(value)),
                    0x63a2 => track.info.extradata = value.to_vec(),
                    0x23e383 => track.default_ns = uint(value)?,
                    0x56aa => track.delay_ns = uint(value)?,
                    0x22b59c | 0x22b59d => {let language=text(value);track.info.language=(language!="und").then_some(language);},
                    0x536e => track.info.title = Some(text(value)),
                    0x88 => track.info.default = uint(value)? != 0,
                    0x55aa => track.info.forced = uint(value)? != 0,
                    0xe0 => {
                        for (id, value) in elements(value)? {
                            match id {
                                0xb0 => {
                                    track.info.width = u32::try_from(uint(value)?)
                                        .map_err(|_| invalid("width overflow"))?
                                }
                                0xba => {
                                    track.info.height = u32::try_from(uint(value)?)
                                        .map_err(|_| invalid("height overflow"))?
                                }
                                _ => (),
                            }
                        }
                    }
                    0xe1 => {
                        for (id, value) in elements(value)? {
                            match id {
                                0xb5 => {
                                    let rate = float(value)?;
                                    if !(1.0..=768000.0).contains(&rate) {
                                        return Err(invalid("invalid audio rate"));
                                    }
                                    track.info.sample_rate = rate as u32;
                                }
                                0x9f => {
                                    track.info.channels = u16::try_from(uint(value)?)
                                        .map_err(|_| invalid("channel count overflow"))?
                                }
                                _ => (),
                            }
                        }
                    }
                    0x6d80 => {
                        for (id, encoding) in elements(value)? {
                            if id == 0x6240 {
                                for (id, compression) in elements(encoding)? {
                                    if id == 0x5034 {
                                        let mut algorithm = 0;
                                        for (id, value) in elements(compression)? {
                                            if id == 0x4254 {
                                                algorithm = uint(value)?;
                                            }
                                            if id == 0x4255 {
                                                track.prefix = value.to_vec();
                                            }
                                        }
                                        if algorithm != 3 {
                                            return Err(Error::Unsupported(
                                                "Matroska compression other than header stripping"
                                                    .into(),
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => (),
                }
            }
            track.info.kind = match kind {
                1 => StreamKind::Video,
                2 => StreamKind::Audio,
                17 => StreamKind::Subtitle,
                _ => return Err(Error::Unsupported(format!("Matroska track type {kind}"))),
            };
            if track.number == 0 || self.tracks.iter().any(|t| t.number == track.number) {
                return Err(invalid("invalid track number"));
            }
            if track.info.kind == StreamKind::Audio && track.info.channels == 0 {
                track.info.channels = 1;
            }
            if track.info.codec == Codec::Flac && track.info.extradata.starts_with(b"fLaC") {
                track.info.extradata = track
                    .info
                    .extradata
                    .get(8..42)
                    .ok_or_else(|| invalid("truncated FLAC STREAMINFO"))?
                    .to_vec();
            }
            self.tracks.push(track);
        }
        Ok(())
    }
    fn read_attachments(&mut self, data: &[u8]) -> Result<()> {
        for (id, file) in elements(data)? {
            if id == 0x61a7 {
                let mut attachment = Attachment {
                    name: String::new(),
                    mime: String::new(),
                    data: vec![],
                };
                for (id, value) in elements(file)? {
                    match id {
                        0x466e => attachment.name = text(value),
                        0x4660 => attachment.mime = text(value),
                        0x465c => attachment.data = value.to_vec(),
                        _ => (),
                    }
                }
                self.attachments.push(attachment);
            }
        }
        Ok(())
    }
    fn block(&mut self, data: &[u8], time: i64, key: bool, duration: Option<u64>) -> Result<()> {
        let mut at = 0;
        let (number, _) = vint(data, &mut at, false)?;
        let rel = i16::from_be_bytes(take(data, &mut at, 2)?.try_into().unwrap()) as i64;
        let flags = take(data, &mut at, 1)?[0];
        let mode = (flags >> 1) & 3;
        let sizes = lacing(data, &mut at, mode)?;
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.number == number)
            .ok_or_else(|| invalid("block references absent track"))?;
        let base = time
            .checked_add(rel)
            .ok_or_else(|| invalid("timestamp overflow"))?;
        let delay = (track.delay_ns as i128 + self.scale as i128 / 2) / self.scale as i128;
        let count = sizes.len();

        for (lace, size) in sizes.into_iter().enumerate() {
            let payload = take(data, &mut at, size)?;
            let (offset, explicit_duration) =
                lace_time(track.default_ns, duration, lace, count, self.scale)?;
            let pts = (base as i128 + offset as i128 - delay)
                .try_into()
                .map_err(|_| invalid("timestamp overflow"))?;
            let mut bytes = track.prefix.clone();
            bytes.extend_from_slice(payload);
            let duration = explicit_duration.or_else(|| packet_duration(track, &bytes, self.scale));
            let dts = if track.info.kind != StreamKind::Video || track.reorder == 0 {
                Some(pts)
            } else {
                track.pts.push(pts);
                track.pts.sort_unstable();
                if track.pts.len() > track.reorder {
                    Some(track.pts.remove(0))
                } else {
                    None
                }
            };
            self.pending.push_back(Packet {
                stream: track.info.index,
                pts: Some(pts),
                dts,
                duration,
                keyframe: key || flags & 0x80 != 0,
                data: bytes,
            });
        }
        Ok(())
    }
}
impl Demuxer for MkvDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
    fn duration(&self) -> Option<Duration> {
        self.duration
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(packet) = self.pending.pop_front() {
                return Ok(Some(packet));
            }
            let Some(cluster) = self.clusters.get(self.cluster).copied() else {
                return Ok(None);
            };
            if self.cursor >= cluster.end {
                self.cluster += 1;
                if let Some(c) = self.clusters.get(self.cluster) {
                    self.cursor = c.data;
                }
                continue;
            }
            let e = self.input.ebml(self.cursor, cluster.end)?;
            self.cursor = e.end;
            match e.id {
                0xa3 => {
                    let data = self.input.read(e.data, e.end - e.data)?;
                    self.block(&data, cluster.time, false, None)?;
                }
                0xa0 => {
                    let data = self.input.read(e.data, e.end - e.data)?;
                    let children = elements(&data)?;
                    let key = !children.iter().any(|(id, _)| *id == 0xfb);
                    let duration = children
                        .iter()
                        .find(|(id, _)| *id == 0x9b)
                        .map(|(_, v)| uint(v))
                        .transpose()?;
                    if let Some((_, block)) = children.iter().find(|(id, _)| *id == 0xa1) {
                        self.block(block, cluster.time, key, duration)?;
                    }
                }
                _ => (),
            }
        }
    }
    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let ticks = (to.as_nanos() / self.scale as u128).min(i64::MAX as u128) as i64;
        let cue = self
            .cues
            .iter()
            .filter(|(time, _)| *time <= ticks)
            .max_by_key(|(time, _)| *time)
            .map(|(_, offset)| *offset);
        self.cluster = cue
            .and_then(|offset| self.clusters.iter().position(|c| c.data >= offset))
            .unwrap_or_else(|| {
                self.clusters
                    .iter()
                    .rposition(|c| c.time <= ticks)
                    .unwrap_or(0)
            });
        self.cursor = self.clusters.get(self.cluster).map_or(0, |c| c.data);
        self.pending.clear();
        for track in &mut self.tracks {
            track.pts.clear();
        }
        Ok(())
    }
}
fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}
fn codec(id: &str) -> Codec {
    match id {
        "V_MPEG4/ISO/AVC" => Codec::H264,
        "V_MPEGH/ISO/HEVC" => Codec::Hevc,
        "V_AV1" => Codec::Av1,
        "V_VP9" => Codec::Vp9,
        "V_VP8" => Codec::Vp8,
        "V_MPEG2" => Codec::Mpeg2,
        "V_MPEG1" => Codec::Mpeg1,
        "V_MPEG4/ISO/ASP" => Codec::Mpeg4Asp,
        "V_THEORA" => Codec::Theora,
        "A_AAC" => Codec::Aac,
        "A_AC3" => Codec::Ac3,
        "A_EAC3" => Codec::Eac3,
        "A_DTS" => Codec::Dts,
        "A_TRUEHD" => Codec::TrueHd,
        "A_FLAC" => Codec::Flac,
        "A_OPUS" => Codec::Opus,
        "A_VORBIS" => Codec::Vorbis,
        "A_MPEG/L3" => Codec::Mp3,
        "A_ALAC" => Codec::Alac,
        "A_PCM/INT/LIT" | "A_PCM/INT/BIG" | "A_PCM/FLOAT/IEEE" => Codec::Pcm,
        "S_TEXT/UTF8" => Codec::Srt,
        "S_TEXT/ASS" | "S_TEXT/SSA" => Codec::Ass,
        "S_HDMV/PGS" => Codec::Pgs,
        "S_VOBSUB" => Codec::VobSub,
        "S_TEXT/WEBVTT" => Codec::WebVtt,
        other => Codec::Other(other.into()),
    }
}
fn lacing(data: &[u8], at: &mut usize, mode: u8) -> Result<Vec<usize>> {
    if mode == 0 {
        return Ok(vec![data.len() - *at]);
    }
    let count = take(data, at, 1)?[0] as usize + 1;
    let mut sizes = Vec::with_capacity(count);
    if mode == 2 {
        let remaining = data.len() - *at;
        if remaining % count != 0 {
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
    let samples = match track.info.codec {
        Codec::Aac => 1024,
        Codec::Ac3 | Codec::Eac3 => 1536,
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
            per * count
        }
        Codec::Flac => {
            let code = *data.get(2)? >> 4;
            match code {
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
            }
        }
        _ => return None,
    };
    if track.info.sample_rate == 0 {
        None
    } else {
        Some((samples * 1_000_000_000 / track.info.sample_rate as u64 / scale) as i64)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_lacing_modes_and_truncated_headers_are_bounded() {
        assert_eq!(lacing(&[1, 2, 3], &mut 0, 0).unwrap(), vec![3]);
        assert_eq!(
            lacing(&[2, 1, 2, 10, 11, 12, 13, 14, 15], &mut 0, 1).unwrap(),
            vec![1, 2, 3]
        );
        assert_eq!(
            lacing(&[2, 10, 11, 12, 13, 14, 15], &mut 0, 2).unwrap(),
            vec![2, 2, 2]
        );
        assert_eq!(
            lacing(&[2, 0x81, 0xc0, 10, 11, 12, 13, 14, 15], &mut 0, 3).unwrap(),
            vec![1, 2, 3]
        );
        assert!(lacing(&[1, 255], &mut 0, 1).is_err());
        assert!(MkvDemuxer::from_bytes(vec![0]).is_err());
    }
}

fn lace_time(
    default_ns: u64,
    duration: Option<u64>,
    lace: usize,
    count: usize,
    scale: u64,
) -> Result<(i64, Option<i64>)> {
    let duration = duration
        .map(|d| d as i128)
        .or_else(|| (default_ns > 0).then_some(default_ns as i128 * count as i128 / scale as i128));
    let offset = duration.map_or(0, |d| d * lace as i128 / count as i128);
    let span = duration.map(|d| d * (lace + 1) as i128 / count as i128 - offset);
    Ok((
        offset
            .try_into()
            .map_err(|_| invalid("lace timestamp overflow"))?,
        span.map(i64::try_from)
            .transpose()
            .map_err(|_| invalid("lace duration overflow"))?,
    ))
}
#[cfg(test)]
mod lace_time_tests {
    use super::*;
    #[test]
    fn explicit_block_duration_controls_laced_timestamps() {
        assert_eq!(
            lace_time(21_333_333, Some(170), 7, 8, 1_000_000).unwrap(),
            (148, Some(22))
        );
        assert_eq!(
            lace_time(21_333_333, None, 7, 8, 1_000_000).unwrap(),
            (148, Some(22))
        );
    }
}
