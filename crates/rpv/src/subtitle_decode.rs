//! Stateful subtitle decoders live with the media worker, never in presentation.
use crate::{
    rich_subtitle::{Format, Image},
    subtitle::{Bitmap, Cue},
};
use rpv_core::*;
use std::sync::Arc;
enum State {
    Pgs(rpv_pgs::Decoder),
    Vob(Box<rpv_vobsub::Decoder>),
    Dvb(rpv_dvbsub::Decoder),
    Text,
    Unsupported,
}
pub struct SubtitleDecoder {
    state: State,
    order: u32,
    webvtt: Option<rpv_webvtt::Document>,
    webvtt_colors: Option<crate::subtitle_vtt::Sheet>,
}
fn image(x: u32, y: u32, width: u32, height: u32, rgba: Vec<u8>) -> Image {
    Image {
        x: x as i32,
        y: y as i32,
        width,
        height,
        stride: width.saturating_mul(4),
        display: [width, height],
        bytes: Arc::new(rgba),
        color: 0,
        format: Format::Rgba,
    }
}
impl SubtitleDecoder {
    pub fn new(stream: &StreamInfo) -> Self {
        let webvtt = (stream.codec == Codec::WebVtt)
            .then(|| rpv_webvtt::parse_codec_private(&stream.extradata).unwrap_or_default());
        let webvtt_colors = webvtt
            .as_ref()
            .map(|doc| crate::subtitle_vtt::Sheet::new(&doc.styles));
        Self {
            order: 0,
            webvtt,
            webvtt_colors,
            state: match &stream.codec {
                Codec::Pgs => State::Pgs(rpv_pgs::Decoder::new()),
                Codec::VobSub => State::Vob(Box::new(rpv_vobsub::Decoder::new(&stream.extradata))),
                Codec::DvbSub => State::Dvb(rpv_dvbsub::Decoder::with_extradata(&stream.extradata)),
                Codec::Ass | Codec::Srt | Codec::WebVtt | Codec::MovText => State::Text,
                Codec::Other(name)
                    if matches!(
                        name.to_ascii_lowercase().as_str(),
                        "subrip" | "text" | "utf8" | "ssa" | "ass" | "webvtt" | "mov_text"
                    ) =>
                {
                    State::Text
                }
                _ => State::Unsupported,
            },
        }
    }
    pub fn decode(&mut self, stream: &StreamInfo, packet: &Packet) -> Option<Cue> {
        self.decode_with_side(stream, packet, None, false)
    }
    pub fn decode_with_side(
        &mut self,
        stream: &StreamInfo,
        packet: &Packet,
        addition: Option<&[u8]>,
        webm: bool,
    ) -> Option<Cue> {
        let mut start = crate::playback::seconds(packet.pts?, stream.time_base);
        if !start.is_finite() {
            return None;
        }
        let mut end = packet
            .duration
            .filter(|&d| d > 0)
            .map_or(f64::INFINITY, |d| {
                start + crate::playback::seconds(d, stream.time_base)
            });
        let (canvas, images) = match &mut self.state {
            State::Pgs(d) => {
                let set = d.decode_packet(packet)?;
                let (w, h) = d.dimensions();
                (
                    [w, h],
                    set.rects
                        .into_iter()
                        .filter(|r| r.width > 0 && r.height > 0)
                        .map(|r| image(r.x, r.y, r.width, r.height, r.rgba))
                        .collect(),
                )
            }
            State::Vob(d) => {
                let set = d.decode_packet_with_time_base(packet, stream.time_base)?;
                let origin = crate::playback::seconds(set.pts, stream.time_base);
                start = origin + set.start_display_time as f64 / 1000.0;
                if set.end_display_time > set.start_display_time {
                    end = origin + set.end_display_time as f64 / 1000.0;
                }
                let (w, h) = d.dimensions();
                let canvas = if w > 0 && h > 0 { [w, h] } else { [720, 480] };
                (
                    canvas,
                    set.rects
                        .into_iter()
                        .filter(|r| r.width > 0 && r.height > 0)
                        .map(|r| image(r.x, r.y, r.width, r.height, r.rgba))
                        .collect(),
                )
            }
            State::Dvb(d) => {
                let set = d.decode_packet(packet)?;
                if !end.is_finite() && set.page_time_out > 0 {
                    end = start + f64::from(set.page_time_out);
                }
                let (w, h) = d.dimensions();
                (
                    [w, h],
                    set.rects
                        .into_iter()
                        .filter(|r| r.width > 0 && r.height > 0)
                        .map(|r| image(r.x, r.y, r.width, r.height, r.rgba))
                        .collect(),
                )
            }
            State::Unsupported => return None,
            State::Text => {
                if stream.codec == Codec::Ass {
                    return crate::subtitle::ass_packet_rich(packet, stream.time_base);
                }
                if !end.is_finite() || end <= start {
                    return None;
                }
                if stream.codec == Codec::WebVtt {
                    let document = self.webvtt.as_ref()?;
                    let first = (start * 1000.0).round().max(0.0) as u64;
                    let last = (end * 1000.0).round().max(0.0) as u64;
                    let vtt = if let Some(mp4_cue) = parse_mp4_wvtt(&packet.data) {
                        let (payload, mp4_addition) = mp4_cue?;
                        rpv_webvtt::parse_mkv_cue(
                            &payload,
                            mp4_addition.as_deref().or(addition),
                            &document.regions,
                            first,
                            last,
                        )
                    } else if webm {
                        rpv_webvtt::parse_webm_cue(&packet.data, first, last)
                    } else {
                        rpv_webvtt::parse_mkv_cue(
                            &packet.data,
                            addition,
                            &document.regions,
                            first,
                            last,
                        )
                    };
                    let text = vtt.plain_text();
                    let projection = crate::subtitle_vtt::project_with_sheet(
                        &vtt,
                        &document.regions,
                        self.webvtt_colors.as_ref()?,
                    );
                    let converted = Packet {
                        stream: packet.stream,
                        pts: Some(first as i64),
                        dts: None,
                        duration: Some(last.saturating_sub(first) as i64),
                        keyframe: true,
                        data: format!("{},0,Default,,0,0,0,,{}", self.order, projection.text)
                            .into_bytes(),
                    };
                    self.order = self.order.wrapping_add(1);
                    let mut cue = crate::subtitle::ass_packet_rich(
                        &converted,
                        Rational { num: 1, den: 1000 },
                    )?;
                    let event = &mut Arc::make_mut(cue.ass.as_mut().unwrap()).event;
                    event.spans = projection.spans;
                    event.margin_l = projection.margins[0];
                    event.margin_r = projection.margins[1];
                    event.margin_v = projection.margin_v;
                    // Vertical ruby still uses the legacy projection until its
                    // side placement and upright glyph metrics are implemented.
                    cue.webvtt = if vtt.settings.vertical.is_none() {
                        crate::subtitle_vtt::RubyLayout::new(
                            cue.ass.as_ref().unwrap(),
                            projection.base_spans,
                            projection.ruby,
                            projection.base_sizing,
                            projection.base_visibility,
                        )
                    } else {
                        crate::subtitle_vtt::RubyLayout::new(
                            cue.ass.as_ref().unwrap(),
                            cue.ass.as_ref().unwrap().event.spans.clone(),
                            vec![],
                            projection.sizing,
                            projection.visibility,
                        )
                    };
                    cue.text = text;
                    return Some(cue);
                }
                let raw = if stream.codec == Codec::MovText {
                    decode_mov_text(&packet.data)?
                } else {
                    crate::subtitle::decode_text(packet.data.clone())
                };
                let (text, styled_text) = crate::subtitle::parse_srt_markup(&raw);
                return Some(Cue {
                    start,
                    end,
                    text,
                    styled_text,
                    ass: None,
                    webvtt: None,
                    bitmap: None,
                });
            }
        };
        Some(Cue {
            start,
            end,
            text: String::new(),
            styled_text: None,
            ass: None,
            webvtt: None,
            bitmap: Some(Bitmap {
                canvas,
                images: Arc::new(images),
            }),
        })
    }
}

/// Decodes a 3GPP Timed Text (`tx3g` / `mov_text`) sample: a 2-byte big-endian text byte
/// length followed by UTF-8 text and optional trailing modifier boxes (e.g. `styl`).
/// Empty samples (`len == 0`) represent cue gaps and return `None`.
fn decode_mov_text(data: &[u8]) -> Option<String> {
    if data.len() < 2 {
        return None;
    }
    let len = u16::from_be_bytes([data[0], data[1]]) as usize;
    if len == 0 {
        return None;
    }
    let slice = &data[2..(2 + len).min(data.len())];
    let text = crate::subtitle::decode_text(slice.to_vec());
    (!text.is_empty()).then_some(text)
}

/// Parses an ISO/IEC 14496-30 MP4 `wvtt` sample made of `vttc`/`vtte`/`vtta` boxes.
/// Returns `None` when `data` is not an ISO BMFF `wvtt` box sequence (e.g. Matroska/WebM raw text),
/// `Some(None)` for empty cue samples (`vtte`), or `Some(Some((payload, addition)))` with
/// the `payl` UTF-8 text and optional Matroska-format `sttg\niden\n` side data.
type Mp4WvttCue = (Vec<u8>, Option<Vec<u8>>);

fn parse_mp4_wvtt(data: &[u8]) -> Option<Option<Mp4WvttCue>> {
    if data.len() < 8 {
        return None;
    }
    let mut at = 0usize;
    let mut box_count = 0usize;
    let mut payloads: Vec<&[u8]> = Vec::new();
    let mut settings: Option<&[u8]> = None;
    let mut identifier: Option<&[u8]> = None;
    while at < data.len() {
        if data.len() - at < 8 {
            return None;
        }
        let raw_size = u32::from_be_bytes(data[at..at + 4].try_into().ok()?) as usize;
        let kind: [u8; 4] = data[at + 4..at + 8].try_into().ok()?;
        let (size, header) = if raw_size == 1 {
            if data.len() - at < 16 {
                return None;
            }
            let ext = u64::from_be_bytes(data[at + 8..at + 16].try_into().ok()?);
            (usize::try_from(ext).ok()?, 16)
        } else if raw_size == 0 {
            (data.len() - at, 8)
        } else {
            (raw_size, 8)
        };
        if size < header || at.checked_add(size).is_none_or(|end| end > data.len()) {
            return None;
        }
        if !matches!(&kind, b"vttc" | b"vtte" | b"vtta") {
            return None;
        }
        box_count += 1;
        let body = &data[at + header..at + size];
        if &kind == b"vttc" {
            let mut inner = 0usize;
            while inner + 8 <= body.len() {
                let csize = u32::from_be_bytes(body[inner..inner + 4].try_into().ok()?) as usize;
                let ckind: [u8; 4] = body[inner + 4..inner + 8].try_into().ok()?;
                let csize = if csize == 0 {
                    body.len() - inner
                } else {
                    csize
                };
                if csize < 8 || inner + csize > body.len() {
                    break;
                }
                let cbody = &body[inner + 8..inner + csize];
                match &ckind {
                    b"payl" if !cbody.is_empty() => payloads.push(cbody),
                    b"sttg" if settings.is_none() && !cbody.is_empty() => settings = Some(cbody),
                    b"iden" if identifier.is_none() && !cbody.is_empty() => {
                        identifier = Some(cbody)
                    }
                    _ => (),
                }
                inner += csize;
            }
        }
        at += size;
    }
    if box_count == 0 {
        return None;
    }
    if payloads.is_empty() {
        return Some(None);
    }
    let mut merged = Vec::new();
    for (i, p) in payloads.iter().enumerate() {
        if i > 0 {
            merged.push(b'\n');
        }
        merged.extend_from_slice(p);
    }
    let addition = if settings.is_some() || identifier.is_some() {
        let mut side = Vec::new();
        if let Some(sttg) = settings {
            side.extend_from_slice(sttg);
        }
        side.push(b'\n');
        if let Some(iden) = identifier {
            side.extend_from_slice(iden);
        }
        side.push(b'\n');
        Some(side)
    } else {
        None
    };
    Some(Some((merged, addition)))
}

/// How far before a seek/resume timestamp the native MKV subtitle reader starts scanning via Cues.
/// Covers overlapping dialogue, signs, karaoke, and PGS/VobSub/DVBSub display sets without
/// scanning gigabytes of earlier clusters from byte 0 on large files or spinning disks.
const SUBTITLE_LOOKBACK_SECS: f64 = 20.0;

fn secs_to_dur(secs: f64) -> std::time::Duration {
    if !secs.is_finite() || secs <= 0.0 {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_secs_f64(secs.min(1e9))
    }
}

/// Result of a bounded pre-seek Matroska subtitle lookback, ready to hand off to the main demuxer.
pub struct SubtitleRecovery {
    pub decoder: SubtitleDecoder,
    pub future: std::collections::VecDeque<(Packet, Option<Vec<u8>>)>,
    pub changed: bool,
}

/// Independent native subtitle stream. Only the media worker accesses its demux and decoder.
/// Future encoded packets stay in the reader until due, never in the decoded bitmap budget.
pub struct SubtitleReader {
    source: rpv_mkv::MkvDemuxer,
    info: StreamInfo,
    decoder: SubtitleDecoder,
    pending: Option<(Packet, Option<Vec<u8>>)>,
    webm: bool,
    failed: bool,
    /// The file's start time, as the player's main demuxer subtracts it.
    start: std::time::Duration,
    /// Last playback timestamp covered by `read`, used to jump over large forward gaps via Cues.
    last_time: f64,
}
impl SubtitleReader {
    pub fn open(path: &std::path::Path, index: u32) -> Result<Self> {
        Self::open_at(path, index, 0.0)
    }
    pub fn open_at(path: &std::path::Path, index: u32, time: f64) -> Result<Self> {
        let mut source = rpv_mkv::MkvDemuxer::open_subtitle_only(path)?;
        let info = source
            .streams()
            .iter()
            .find(|s| s.index == index)
            .ok_or_else(|| Error::Invalid("subtitle stream index".into()))?
            .clone();
        let webm = source
            .codec_id(index)
            .is_some_and(|id| id.starts_with("D_WEBVTT"));
        let start = source.start_time().unwrap_or_default();
        let safe_time = if time.is_finite() { time.max(0.0) } else { 0.0 };
        let from_secs = (safe_time - SUBTITLE_LOOKBACK_SECS).max(0.0);
        let from = secs_to_dur(from_secs).saturating_add(start);
        let through = secs_to_dur(safe_time + 0.2).saturating_add(start);
        source.subtitle_only_from(index, from, through)?;
        Ok(Self {
            start,
            source,
            decoder: SubtitleDecoder::new(&info),
            info,
            pending: None,
            webm,
            failed: false,
            last_time: from_secs,
        })
    }
    /// Scans subtitle packets strictly before `end_byte` (starting up to `SUBTITLE_LOOKBACK_SECS`
    /// before `time` via Matroska Cues) to reconstruct active cues and stateful bitmap decoders
    /// (PGS/VobSub/DVBSub), then drops the reader so the main demuxer continues in a single pass.
    pub fn recover_before(
        path: &std::path::Path,
        index: u32,
        time: f64,
        end_byte: u64,
        cues: &mut Vec<Cue>,
    ) -> Result<SubtitleRecovery> {
        Self::recover_before_cancellable(path, index, time, end_byte, cues, None)
    }
    /// Same as [`Self::recover_before`], aborting immediately inside the demuxer when
    /// `cancel`'s atomic epoch advances (player quit or newer seek command).
    pub fn recover_before_cancellable(
        path: &std::path::Path,
        index: u32,
        time: f64,
        end_byte: u64,
        cues: &mut Vec<Cue>,
        cancel: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
    ) -> Result<SubtitleRecovery> {
        let mut source = rpv_mkv::MkvDemuxer::open_subtitle_only(path)?;
        Self::recover_before_with_demux(&mut source, index, time, end_byte, cues, cancel)
    }

    /// Runs subtitle lookback using an already open subtitle-only MKV demuxer so seeks and track
    /// switches avoid re-opening and re-parsing EBML headers and Cues from disk.
    pub fn recover_before_with_demux(
        source: &mut rpv_mkv::MkvDemuxer,
        index: u32,
        time: f64,
        end_byte: u64,
        cues: &mut Vec<Cue>,
        cancel: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
    ) -> Result<SubtitleRecovery> {
        let is_cancelled = || {
            cancel
                .as_ref()
                .is_some_and(|(c, epoch)| c.load(std::sync::atomic::Ordering::Acquire) != *epoch)
        };
        if let Some((c, epoch)) = cancel.as_ref() {
            source.set_cancel(c.clone(), *epoch);
        } else {
            source.clear_cancel();
        }
        let info = source
            .streams()
            .iter()
            .find(|s| s.index == index)
            .ok_or_else(|| Error::Invalid("subtitle stream index".into()))?
            .clone();
        let mut decoder = SubtitleDecoder::new(&info);
        let mut future = std::collections::VecDeque::new();
        if end_byte <= source.first_cluster_pos() || is_cancelled() {
            return Ok(SubtitleRecovery {
                decoder,
                future,
                changed: false,
            });
        }
        let webm = source
            .codec_id(index)
            .is_some_and(|id| id.starts_with("D_WEBVTT"));
        let start = source.start_time().unwrap_or_default();
        let safe_time = if time.is_finite() { time.max(0.0) } else { 0.0 };
        let from_secs = (safe_time - SUBTITLE_LOOKBACK_SECS).max(0.0);
        let from = secs_to_dur(from_secs).saturating_add(start);
        source.subtitle_only_until_byte(index, from, end_byte)?;
        let offset = crate::playback_source::start_ticks(start, info.time_base);
        let ahead = safe_time + 0.2;
        let mut changed = false;
        while !is_cancelled()
            && let Some(mut packet) = source.read_packet()?
        {
            packet.pts = packet.pts.map(|t| t.saturating_sub(offset));
            packet.dts = packet.dts.map(|t| t.saturating_sub(offset));
            let addition = source
                .block_additions()
                .iter()
                .find(|a| a.id == 1)
                .map(|a| a.data.clone());
            if packet
                .pts
                .is_some_and(|pts| crate::playback::seconds(pts, info.time_base) > ahead)
            {
                future.push_back((packet, addition));
                continue;
            }
            if let Some(cue) = decoder.decode_with_side(&info, &packet, addition.as_deref(), webm) {
                crate::subtitle::push_cue(cues, cue, safe_time);
                changed = true;
            }
        }
        Ok(SubtitleRecovery {
            decoder,
            future,
            changed,
        })
    }
    pub(crate) fn index(&self) -> u32 {
        self.info.index
    }
    /// Decode through a short look-ahead, resuming the same stream on later calls.
    pub fn read_until(&mut self, time: f64, cues: &mut Vec<Cue>) -> Result<bool> {
        if self.failed {
            return Ok(false);
        }
        let result = self.read(time, cues);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    fn read(&mut self, time: f64, cues: &mut Vec<Cue>) -> Result<bool> {
        let ahead = time + 0.2;
        let through = std::time::Duration::from_millis((ahead * 1000.0).ceil().max(0.0) as u64)
            .saturating_add(self.start);
        if self.source.has_cues() && time > self.last_time + 2.0 * SUBTITLE_LOOKBACK_SECS {
            let from_secs = (time - SUBTITLE_LOOKBACK_SECS).max(0.0);
            let from = secs_to_dur(from_secs).saturating_add(self.start);
            self.source
                .subtitle_only_from(self.info.index, from, through)?;
            self.decoder = SubtitleDecoder::new(&self.info);
            self.pending = None;
        } else {
            self.source.subtitle_until(through);
        }
        self.last_time = time.max(self.last_time);
        let offset = crate::playback_source::start_ticks(self.start, self.info.time_base);
        let mut changed = false;
        loop {
            if self.pending.is_none() {
                let Some(mut packet) = self.source.read_packet()? else {
                    break;
                };
                packet.pts = packet.pts.map(|t| t.saturating_sub(offset));
                packet.dts = packet.dts.map(|t| t.saturating_sub(offset));
                let addition = self
                    .source
                    .block_additions()
                    .iter()
                    .find(|a| a.id == 1)
                    .map(|a| a.data.clone());
                self.pending = Some((packet, addition));
            }
            if self
                .pending
                .as_ref()
                .unwrap()
                .0
                .pts
                .is_some_and(|pts| crate::playback::seconds(pts, self.info.time_base) > ahead)
            {
                break;
            }
            let (packet, addition) = self.pending.take().unwrap();
            if let Some(cue) =
                self.decoder
                    .decode_with_side(&self.info, &packet, addition.as_deref(), self.webm)
            {
                crate::subtitle::push_cue(cues, cue, time);
                changed = true;
            }
        }
        Ok(changed)
    }
}

/// On-demand bounded scan for the previous (`dir < 0`) or next (`dir > 0`) cue start when the
/// currently buffered playback cues don't contain one (for example while paused or across a long
/// unbuffered gap). Uses an independent read-only demuxer handle and a 250 ms budget so playback
/// and seek state are never disturbed.
pub fn find_adjacent_cue(
    path: &std::path::Path,
    stream_index: u32,
    current_s: f64,
    dir: i8,
) -> Option<f64> {
    if dir == 0 || !current_s.is_finite() {
        return None;
    }
    let current_s = current_s.max(0.0);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    let is_dialogue = |c: &Cue| {
        c.start.is_finite()
            && c.end > c.start
            && c.ass
                .as_ref()
                .is_none_or(|a| !crate::sub_style::is_sign(&a.event))
    };

    if crate::cadence::is_mkv(path)
        && let Ok(mut source) = rpv_mkv::MkvDemuxer::open_subtitle_only(path)
    {
        let info = source
            .streams()
            .iter()
            .find(|s| s.index == stream_index && s.kind == StreamKind::Subtitle)?
            .clone();
        let webm = source
            .codec_id(stream_index)
            .is_some_and(|id| id.starts_with("D_WEBVTT"));
        let start = source.start_time().unwrap_or_default();
        let offset = crate::playback_source::start_ticks(start, info.time_base);
        let windows = [30.0, 120.0, 600.0, 3600.0];
        if dir > 0 {
            let from_s = (current_s - 0.5).max(0.0);
            let from = secs_to_dur(from_s).saturating_add(start);
            let mut decoder = SubtitleDecoder::new(&info);
            let mut cues = Vec::new();
            for (i, win) in windows.iter().enumerate() {
                let through = secs_to_dur(current_s + win).saturating_add(start);
                if i == 0 {
                    if source
                        .subtitle_only_from(stream_index, from, through)
                        .is_err()
                    {
                        return None;
                    }
                } else {
                    source.subtitle_until(through);
                }
                let mut eof = true;
                while std::time::Instant::now() < deadline {
                    let Ok(Some(mut packet)) = source.read_packet() else {
                        break;
                    };
                    packet.pts = packet.pts.map(|t| t.saturating_sub(offset));
                    packet.dts = packet.dts.map(|t| t.saturating_sub(offset));
                    let addition = source
                        .block_additions()
                        .iter()
                        .find(|a| a.id == 1)
                        .map(|a| a.data.clone());
                    if let Some(cue) =
                        decoder.decode_with_side(&info, &packet, addition.as_deref(), webm)
                    {
                        let hit_dialogue = is_dialogue(&cue) && cue.start > current_s + 0.05;
                        cues.push(cue);
                        if hit_dialogue {
                            return crate::subtitle::adjacent_cue_start(&cues, current_s, 1);
                        }
                    }
                    if std::time::Instant::now() >= deadline {
                        eof = false;
                        break;
                    }
                }
                if !eof {
                    break;
                }
            }
            return crate::subtitle::adjacent_cue_start(&cues, current_s, 1);
        } else {
            let through_s = (current_s - 0.05).max(0.0);
            if through_s <= 0.0 {
                return None;
            }
            let through = secs_to_dur(through_s).saturating_add(start);
            let mut fallback = None;
            for win in windows {
                let from_s = (current_s - win).max(0.0);
                let from = secs_to_dur(from_s).saturating_add(start);
                if source
                    .subtitle_only_from(stream_index, from, through)
                    .is_err()
                {
                    break;
                }
                let mut decoder = SubtitleDecoder::new(&info);
                let mut cues = Vec::new();
                while std::time::Instant::now() < deadline {
                    let Ok(Some(mut packet)) = source.read_packet() else {
                        break;
                    };
                    packet.pts = packet.pts.map(|t| t.saturating_sub(offset));
                    packet.dts = packet.dts.map(|t| t.saturating_sub(offset));
                    let addition = source
                        .block_additions()
                        .iter()
                        .find(|a| a.id == 1)
                        .map(|a| a.data.clone());
                    if let Some(cue) =
                        decoder.decode_with_side(&info, &packet, addition.as_deref(), webm)
                    {
                        if cue.start > current_s {
                            break;
                        }
                        cues.push(cue);
                    }
                }
                if cues
                    .iter()
                    .any(|c| is_dialogue(c) && c.start < current_s - 0.15)
                {
                    return crate::subtitle::adjacent_cue_start(&cues, current_s, -1);
                }
                if fallback.is_none() {
                    fallback = crate::subtitle::adjacent_cue_start(&cues, current_s, -1);
                }
                if from_s == 0.0 || std::time::Instant::now() >= deadline {
                    break;
                }
            }
            return fallback;
        }
    }

    // General container fallback (MP4/MOV/TS/AVI/etc.).
    let source = crate::playback_source::open(path).ok()?;
    let mut demux = crate::playback_source::rebase(source.demux);
    let info = demux
        .streams()
        .iter()
        .find(|s| s.index == stream_index && s.kind == StreamKind::Subtitle)?
        .clone();
    if dir > 0 {
        let from_s = (current_s - 0.5).max(0.0);
        let _ = demux.seek(secs_to_dur(from_s), SeekMode::Keyframe);
        let mut decoder = SubtitleDecoder::new(&info);
        let mut cues = Vec::new();
        while std::time::Instant::now() < deadline {
            let Ok(Some(packet)) = demux.read_packet() else {
                break;
            };
            if packet.stream != stream_index {
                continue;
            }
            if packet.pts.is_some_and(|pts| {
                crate::playback::seconds(pts, info.time_base) > current_s + 300.0
            }) {
                break;
            }
            if let Some(cue) = decoder.decode(&info, &packet) {
                let hit_dialogue = is_dialogue(&cue) && cue.start > current_s + 0.05;
                cues.push(cue);
                if hit_dialogue {
                    return crate::subtitle::adjacent_cue_start(&cues, current_s, 1);
                }
            }
        }
        crate::subtitle::adjacent_cue_start(&cues, current_s, 1)
    } else {
        if current_s <= 0.15 {
            return None;
        }
        let mut fallback = None;
        for win in [30.0, 120.0, 300.0] {
            let from_s = (current_s - win).max(0.0);
            if demux.seek(secs_to_dur(from_s), SeekMode::Keyframe).is_err() {
                break;
            }
            let mut decoder = SubtitleDecoder::new(&info);
            let mut cues = Vec::new();
            while std::time::Instant::now() < deadline {
                let Ok(Some(packet)) = demux.read_packet() else {
                    break;
                };
                if packet.stream != stream_index {
                    continue;
                }
                if packet
                    .pts
                    .is_some_and(|pts| crate::playback::seconds(pts, info.time_base) > current_s)
                {
                    break;
                }
                if let Some(cue) = decoder.decode(&info, &packet) {
                    cues.push(cue);
                }
            }
            if cues
                .iter()
                .any(|c| is_dialogue(c) && c.start < current_s - 0.15)
            {
                return crate::subtitle::adjacent_cue_start(&cues, current_s, -1);
            }
            if fallback.is_none() {
                fallback = crate::subtitle::adjacent_cue_start(&cues, current_s, -1);
            }
            if from_s == 0.0 || std::time::Instant::now() >= deadline {
                break;
            }
        }
        fallback
    }
}

#[cfg(test)]
mod replay_budget_tests {
    use super::*;
    fn el(id: u64, data: &[u8]) -> Vec<u8> {
        let b = id.to_be_bytes();
        let mut out = b[b.iter().position(|&x| x != 0).unwrap()..].to_vec();
        out.push(1);
        out.extend_from_slice(&(data.len() as u64).to_be_bytes()[1..]);
        out.extend_from_slice(data);
        out
    }
    fn u(id: u64, value: u64) -> Vec<u8> {
        el(id, &value.to_be_bytes())
    }
    #[test]
    fn dense_future_bitmaps_are_not_lost_after_the_replay_budget_is_reached() {
        let head = el(
            0x1a45dfa3,
            &[
                u(0x4286, 1),
                el(0x4282, b"matroska"),
                u(0x4287, 4),
                u(0x4285, 2),
            ]
            .concat(),
        );
        let tracks = el(
            0x1654ae6b,
            &el(
                0xae,
                &[u(0xd7, 1), u(0x83, 17), el(0x86, b"S_HDMV/PGS")].concat(),
            ),
        );
        let mut clusters = vec![];
        for n in 0..350 {
            let block = [
                &[0x81, 0, 0, 0][..],
                include_bytes!("../tests/fixtures/white.pgs"),
            ]
            .concat();
            clusters.push(el(
                0x1f43b675,
                &[
                    u(0xe7, n * 100),
                    el(0xa0, &[el(0xa1, &block), u(0x9b, 100)].concat()),
                ]
                .concat(),
            ));
        }
        let bytes = [
            head,
            el(
                0x18538067,
                &[
                    el(0x1549a966, &u(0x2ad7b1, 1_000_000)),
                    tracks,
                    clusters.concat(),
                ]
                .concat(),
            ),
        ]
        .concat();
        let path =
            std::env::temp_dir().join(format!("rpv-dense-subtitles-{}.mkv", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let mut reader = SubtitleReader::open(&path, 0).unwrap();
        let mut cues = vec![];
        reader.read_until(1.0, &mut cues).unwrap();
        reader.read_until(10.0, &mut cues).unwrap();
        assert!(
            cues.iter().any(|c| c.start <= 10.0 && 10.0 < c.end),
            "future bitmaps were pruned and then skipped by the video demux"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn srt_packets_parse_italic_markup_without_literal_tags() {
        let stream = StreamInfo {
            index: 0,
            kind: StreamKind::Subtitle,
            codec: Codec::Srt,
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
        };
        let packet = Packet {
            stream: 0,
            pts: Some(1000),
            dts: None,
            duration: Some(2000),
            keyframe: true,
            data: b"\xef\xbb\xbf<i>Este...</i>".to_vec(),
        };
        let mut decoder = SubtitleDecoder::new(&stream);
        let cue = decoder.decode(&stream, &packet).unwrap();
        assert_eq!(cue.text, "Este...");
        assert_eq!(cue.styled_text.as_deref(), Some("{\\i1}Este...{\\i}"));
    }

    #[test]
    fn mov_text_decodes_length_prefixed_utf8_and_ignores_empty_or_style_boxes() {
        let stream = StreamInfo {
            index: 0,
            kind: StreamKind::Subtitle,
            codec: Codec::MovText,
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
        };
        let mut decoder = SubtitleDecoder::new(&stream);
        // Empty gap sample ([0, 0]) returns None.
        let empty = Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: Some(1000),
            keyframe: true,
            data: vec![0, 0],
        };
        assert!(decoder.decode(&stream, &empty).is_none());

        // UTF-8 text prefixed with 2-byte BE length, followed by a trailing `styl` modifier box.
        let text = "Olá, mundo!".as_bytes();
        let mut payload = (text.len() as u16).to_be_bytes().to_vec();
        payload.extend_from_slice(text);
        payload.extend_from_slice(&[0, 0, 0, 12, b's', b't', b'y', b'l', 0, 0, 0, 0]);
        let pkt = Packet {
            stream: 0,
            pts: Some(1000),
            dts: None,
            duration: Some(2500),
            keyframe: true,
            data: payload,
        };
        let cue = decoder.decode(&stream, &pkt).unwrap();
        assert_eq!(cue.text, "Olá, mundo!");
        assert!((cue.start - 1.0).abs() < 1e-6);
        assert!((cue.end - 3.5).abs() < 1e-6);
    }

    #[test]
    fn mp4_wvtt_decodes_vttc_payl_sttg_and_skips_vtte_empty_cues() {
        let box_of = |tag: &[u8; 4], body: &[u8]| -> Vec<u8> {
            let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
            out.extend_from_slice(tag);
            out.extend_from_slice(body);
            out
        };
        let stream = StreamInfo {
            index: 0,
            kind: StreamKind::Subtitle,
            codec: Codec::WebVtt,
            time_base: Rational { num: 1, den: 1000 },
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: b"WEBVTT\n".to_vec(),
            width: 0,
            height: 0,
            sample_rate: 0,
            channels: 0,
        };
        let mut decoder = SubtitleDecoder::new(&stream);

        // Empty `vtte` box returns None.
        let vtte = Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: Some(500),
            keyframe: true,
            data: box_of(b"vtte", &[]),
        };
        assert!(decoder.decode(&stream, &vtte).is_none());

        // `vttc` containing `iden`, `sttg`, and `payl` decodes through the WebVTT pipeline.
        let vttc_body = [
            box_of(b"iden", b"cue-1"),
            box_of(b"sttg", b"align:start"),
            box_of(b"payl", b"Hello <i>MP4</i>"),
        ]
        .concat();
        let pkt = Packet {
            stream: 0,
            pts: Some(1000),
            dts: None,
            duration: Some(2000),
            keyframe: true,
            data: box_of(b"vttc", &vttc_body),
        };
        let cue = decoder.decode(&stream, &pkt).unwrap();
        assert_eq!(cue.text, "Hello MP4");
        assert!(cue.ass.is_some());
    }

    #[test]
    fn unsupported_binary_subtitle_codecs_never_render_raw_bytes_as_text() {
        for codec_name in ["dvb_teletext", "arib_caption", "hdmv_text_subtitle"] {
            let stream = StreamInfo {
                index: 0,
                kind: StreamKind::Subtitle,
                codec: Codec::Other(codec_name.into()),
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
            };
            let mut decoder = SubtitleDecoder::new(&stream);
            let pkt = Packet {
                stream: 0,
                pts: Some(1000),
                dts: None,
                duration: Some(2000),
                keyframe: true,
                data: vec![0x10, 0x02, 0xff, 0xfe, 0x41, 0x42],
            };
            assert!(
                decoder.decode(&stream, &pkt).is_none(),
                "{codec_name} must be ignored as unsupported, not decoded as text"
            );
        }
    }

    #[test]
    fn unpositioned_webvtt_omits_pos_for_collision_stacking() {
        let doc = rpv_webvtt::parse_bytes(
            b"WEBVTT\n\nREGION\nid:scroll\nwidth:80%\nlines:3\nscroll:up\n\n00:01.000 --> 00:03.000\nPlain line\n\n00:01.000 --> 00:03.000 region:scroll\nScrolling line\n",
        )
        .unwrap();
        let p_plain = crate::subtitle_vtt::project(&doc.cues[0], &doc.regions);
        assert!(!p_plain.text.contains("\\pos("), "{}", p_plain.text);
        assert_eq!(p_plain.margin_v, 54);
        let p_scroll = crate::subtitle_vtt::project(&doc.cues[1], &doc.regions);
        assert!(!p_scroll.text.contains("\\pos("), "{}", p_scroll.text);
        assert!(p_scroll.text.contains("\\clip("), "{}", p_scroll.text);
    }

    #[test]
    fn open_at_jumps_via_cues_and_recovers_overlapping_cue() {
        let info = el(0x1549a966, &u(0x2ad7b1, 1_000_000));
        let tracks = el(
            0x1654ae6b,
            &[
                el(
                    0xae,
                    &[u(0xd7, 1), u(0x83, 1), el(0x86, b"V_MPEG4/ISO/AVC")].concat(),
                ),
                el(
                    0xae,
                    &[u(0xd7, 2), u(0x83, 17), el(0x86, b"S_TEXT/UTF8")].concat(),
                ),
            ]
            .concat(),
        );
        let vid = |ts: i16| {
            el(
                0xa3,
                &[&[0x81][..], &ts.to_be_bytes(), &[0x80], &[0u8; 64]].concat(),
            )
        };
        let sub = |ts: i16, dur: u64, text: &[u8]| {
            el(
                0xa0,
                &[
                    el(
                        0xa1,
                        &[&[0x82][..], &ts.to_be_bytes(), &[0x80], text].concat(),
                    ),
                    u(0x9b, dur),
                ]
                .concat(),
            )
        };
        let c0 = el(
            0x1f43b675,
            &[u(0xe7, 0), vid(0), sub(1000, 120_000, b"skipped-early")].concat(),
        );
        let c1 = el(
            0x1f43b675,
            &[u(0xe7, 60_000), vid(0), sub(5000, 25_000, b"active-at-85s")].concat(),
        );
        let c2 = el(
            0x1f43b675,
            &[u(0xe7, 120_000), vid(0), sub(0, 5000, b"future")].concat(),
        );
        let cue = |time: u64, pos: u64| {
            el(
                0xbb,
                &[
                    u(0xb3, time),
                    el(0xb7, &[u(0xf7, 1), u(0xf1, pos)].concat()),
                ]
                .concat(),
            )
        };
        let seek_head = |at: u64| {
            el(
                0x114d9b74,
                &el(
                    0x4dbb,
                    &[el(0x53ab, &[0x1c, 0x53, 0xbb, 0x6b]), u(0x53ac, at)].concat(),
                ),
            )
        };
        let off0 = (seek_head(0).len() + info.len() + tracks.len()) as u64;
        let off1 = off0 + c0.len() as u64;
        let off2 = off1 + c1.len() as u64;
        let cues_off = off2 + c2.len() as u64;
        let cues = el(
            0x1c53bb6b,
            &[cue(0, off0), cue(60_000, off1), cue(120_000, off2)].concat(),
        );
        let head = el(
            0x1a45dfa3,
            &[
                u(0x4286, 1),
                el(0x4282, b"matroska"),
                u(0x4287, 4),
                u(0x4285, 2),
            ]
            .concat(),
        );
        let bytes = [
            head,
            el(
                0x18538067,
                &[seek_head(cues_off), info, tracks, c0, c1, c2, cues].concat(),
            ),
        ]
        .concat();
        let path = std::env::temp_dir().join(format!("rpv-sub-cues-{}.mkv", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        // `from = 85 - 20 = 65s`, so the last Cue <= 65s is cluster 1 at 60s (skipping cluster 0).
        let mut reader = SubtitleReader::open_at(&path, 1, 85.0).unwrap();
        let mut active = vec![];
        reader.read_until(85.0, &mut active).unwrap();
        assert!(
            active.iter().any(|c| c.text == "active-at-85s"),
            "missing overlapping cue at 85s: {active:?}"
        );
        assert!(
            active.iter().all(|c| c.text != "skipped-early"),
            "open_at scanned before lookback cue cluster: {active:?}"
        );
        // `recover_before` stops strictly at cluster 2's byte offset and hands off any future cue
        // stored before that cluster without touching cluster 2 itself.
        let mut main = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        main.seek(std::time::Duration::from_secs(120), SeekMode::Keyframe)
            .unwrap();
        let end_byte = main.byte_position();
        let mut recovered = vec![];
        let rec = SubtitleReader::recover_before(&path, 1, 85.0, end_byte, &mut recovered).unwrap();
        assert!(rec.changed);
        assert!(recovered.iter().any(|c| c.text == "active-at-85s"));
        assert!(recovered.iter().all(|c| c.text != "later-at-120s"));
        assert!(rec.future.is_empty());
        // Bug 4: find_adjacent_cue locates forward and backward cues across 60 s gaps.
        assert_eq!(find_adjacent_cue(&path, 1, 10.0, 1), Some(65.0));
        assert_eq!(find_adjacent_cue(&path, 1, 115.0, -1), Some(65.0));
        assert_eq!(find_adjacent_cue(&path, 1, 65.0, 1), Some(120.0));
        assert_eq!(find_adjacent_cue(&path, 1, 120.0, -1), Some(65.0));
        assert_eq!(find_adjacent_cue(&path, 1, 65.0, -1), Some(1.0));
        let _ = std::fs::remove_file(path);
    }
}
