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
        bytes: rgba.into(),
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
            state: match stream.codec {
                Codec::Pgs => State::Pgs(rpv_pgs::Decoder::new()),
                Codec::VobSub => State::Vob(Box::new(rpv_vobsub::Decoder::new(&stream.extradata))),
                Codec::DvbSub => State::Dvb(rpv_dvbsub::Decoder::with_extradata(&stream.extradata)),
                _ => State::Text,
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
                (
                    [w, h],
                    set.rects
                        .into_iter()
                        .filter(|r| r.width > 0 && r.height > 0)
                        .map(|r| image(r.x, r.y, r.width, r.height, r.rgba))
                        .collect(),
                )
            }
            State::Dvb(d) => {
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
            State::Text => {
                if stream.codec == Codec::Ass {
                    return crate::subtitle::ass_packet(packet, stream.time_base);
                }
                if !end.is_finite() || end <= start {
                    return None;
                }
                if stream.codec == Codec::WebVtt {
                    let document = self.webvtt.as_ref()?;
                    let first = (start * 1000.0).round().max(0.0) as u64;
                    let last = (end * 1000.0).round().max(0.0) as u64;
                    let vtt = if webm {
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
                    let mut cue =
                        crate::subtitle::ass_packet(&converted, Rational { num: 1, den: 1000 })?;
                    let event = &mut Arc::make_mut(cue.ass.as_mut().unwrap()).event;
                    event.spans = projection.spans;
                    event.margin_l = projection.margins[0];
                    event.margin_r = projection.margins[1];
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
                let raw = crate::subtitle::decode_text(packet.data.clone());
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
}
impl SubtitleReader {
    pub fn open(path: &std::path::Path, index: u32) -> Result<Self> {
        let mut source = rpv_mkv::MkvDemuxer::open(path)?;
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
        source.subtitle_only(index, start)?;
        Ok(Self {
            start,
            source,
            decoder: SubtitleDecoder::new(&info),
            info,
            pending: None,
            webm,
            failed: false,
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
        self.source.subtitle_until(
            std::time::Duration::from_millis((ahead * 1000.0).ceil().max(0.0) as u64)
                .saturating_add(self.start),
        );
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
}
