//! Native FLV (Flash Video) demuxer.
//!
//! FLV is a stream of 11-byte tags: audio (0x08), video (0x09) and script (0x12). The
//! demuxer follows FFmpeg's `flv` demuxer for tag boundaries, timestamps and stream
//! creation: the first audio or video tag creates its stream, AVC/HEVC coded frames carry a
//! signed composition offset (CTS), extended and Enhanced RTMP headers are understood, and
//! AAC/HEVC sequence headers become `extradata` instead of packets. Script tags are read
//! only for `onMetaData` (duration, dimensions and the keyframe index used by seeking).
//!
//! Enhanced RTMP multitrack tags (the ten-track FATE sample) are supported, including the
//! per-track stream id and the multichannel audio configuration tag. A truncated tag
//! delivers the bytes that are present and then ends the file.
#![forbid(unsafe_code)]

mod amf;
#[cfg(test)]
mod tests;

use rpv_core::{
    container::{Input, invalid},
    *,
};
use std::{collections::VecDeque, path::Path, time::Duration};

const TAG_HEADER: u64 = 11;
const PREVIOUS_TAG_SIZE: u64 = 4;
const TIME_BASE: Rational = Rational { num: 1, den: 1000 };
const MAX_STRING: usize = 1 << 20;

const TAG_AUDIO: u8 = 8;
const TAG_VIDEO: u8 = 9;
const TAG_SCRIPT: u8 = 18;

const FRAME_KEY: u8 = 0x10;
const FRAME_INFO: u8 = 0x50;

struct Track {
    stream: usize,
    kind: StreamKind,
    track_id: u8,
    codec: Codec,
}

#[derive(Clone, Copy, Debug)]
struct Keyframe {
    time: i64,
    position: u64,
}

/// What the tag-level header told us before a payload is read.
struct TagState {
    flags: u8,
    enhanced: bool,
    multitrack: bool,
    multitrack_type: u8,
    packet_type: u8,
    codec_id: u32,
    track_id: u8,
}

pub struct FlvDemuxer {
    input: Input,
    streams: Vec<StreamInfo>,
    tracks: Vec<Track>,
    duration: Option<Duration>,
    /// Position of the next tag header.
    position: u64,
    /// First byte after the FLV header and `PreviousTagSize0`.
    data_start: u64,
    queue: VecDeque<Packet>,
    keyframes: Vec<Keyframe>,
    /// Set once the file's trailing tag was inspected for a duration.
    scanned_duration: bool,
    /// The file ended in the middle of a tag; nothing after it can be read.
    truncated: bool,
    /// The whole tag chain was scanned once to build the seek index.
    scanned_keyframes: bool,
    tag_scratch: Vec<u8>,
    meta_width: u32,
    meta_height: u32,
    /// FLV header flags: bit 0 has video, bit 2 has audio.
    header_flags: u8,
}

/// Reads a fixed-width field from a tag body, returning `None` instead of panicking when the
/// tag is truncated.
struct Body<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Body<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn u8(&mut self) -> Option<u8> {
        let value = *self.data.get(self.at)?;
        self.at += 1;
        Some(value)
    }

    fn be16(&mut self) -> Option<u16> {
        let value = self.data.get(self.at..self.at + 2)?;
        self.at += 2;
        Some(u16::from_be_bytes(value.try_into().ok()?))
    }

    fn be24(&mut self) -> Option<u32> {
        let value = self.data.get(self.at..self.at + 3)?;
        self.at += 3;
        Some(u32::from_be_bytes([0, value[0], value[1], value[2]]))
    }

    fn be32(&mut self) -> Option<u32> {
        let value = self.data.get(self.at..self.at + 4)?;
        self.at += 4;
        Some(u32::from_be_bytes(value.try_into().ok()?))
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let value = self.data.get(self.at..end)?;
        self.at = end;
        Some(value)
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.at)
    }
}

fn u24(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]])
}

fn fourcc(bytes: [u8; 4]) -> u32 {
    u32::from_be_bytes(bytes)
}

impl FlvDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_input(Input::open(path)?)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_input(Input::memory(data))
    }

    fn from_input(mut input: Input) -> Result<Self> {
        if input.len < 9 {
            return Err(invalid("FLV header truncated"));
        }
        let header = input.read(0, 9)?;
        if &header[..3] != b"FLV" {
            return Err(invalid("missing FLV signature"));
        }
        let offset = u32::from_be_bytes(header[5..9].try_into().unwrap()) as u64;
        if offset < 9 || offset > input.len {
            return Err(invalid("invalid FLV data offset"));
        }
        let mut this = Self {
            input,
            streams: Vec::new(),
            tracks: Vec::new(),
            duration: None,
            position: offset,
            data_start: offset,
            queue: VecDeque::new(),
            keyframes: Vec::new(),
            scanned_duration: false,
            truncated: false,
            scanned_keyframes: false,
            tag_scratch: Vec::new(),
            meta_width: 0,
            meta_height: 0,
            header_flags: header[4],
        };
        if this.position + PREVIOUS_TAG_SIZE <= this.input.len {
            // PreviousTagSize0 is always zero in a standard file; FFmpeg skips it either way.
            this.position += PREVIOUS_TAG_SIZE;
            this.data_start = this.position;
        }
        this.probe()?;
        Ok(this)
    }

    /// Discovers streams, extradata and metadata the way `avformat_find_stream_info` does
    /// for the bridge: read from the start until every stream seen so far has produced a
    /// packet. The read position is then rewound, so playback starts from the first tag.
    fn probe(&mut self) -> Result<()> {
        let start = self.data_start;
        let mut steps = 0;
        while self.position < self.input.len && steps < 100_000 {
            self.read_tag()?;
            steps += 1;
            let has_video = self.queue.iter().any(|p| {
                self.streams
                    .get(p.stream as usize)
                    .is_some_and(|s| s.kind == StreamKind::Video)
            });
            let has_audio = self.queue.iter().any(|p| {
                self.streams
                    .get(p.stream as usize)
                    .is_some_and(|s| s.kind == StreamKind::Audio)
            });
            let all_have_packets = !self.streams.is_empty()
                && self
                    .streams
                    .iter()
                    .all(|stream| self.queue.iter().any(|p| p.stream == stream.index));
            if all_have_packets
                && (self.header_flags & 0x01 == 0 || has_video)
                && (self.header_flags & 0x04 == 0 || has_audio)
            {
                break;
            }
            if self.position > start.saturating_add(5 << 20) {
                break;
            }
        }
        self.position = start;
        self.queue.clear();
        self.truncated = false;
        if self.duration.is_none() {
            self.scan_trailing_duration();
        }
        Ok(())
    }

    fn stream_for(&mut self, kind: StreamKind, track_id: u8, codec: &Codec) -> usize {
        if let Some(track) = self
            .tracks
            .iter()
            .find(|t| t.kind == kind && t.track_id == track_id && &t.codec == codec)
        {
            return track.stream;
        }
        let index = self.streams.len() as u32;
        let (width, height) = if kind == StreamKind::Video {
            (self.meta_width, self.meta_height)
        } else {
            (0, 0)
        };
        self.streams.push(StreamInfo {
            index,
            kind,
            codec: codec.clone(),
            time_base: TIME_BASE,
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: Vec::new(),
            width,
            height,
            sample_rate: 0,
            channels: 0,
        });
        self.tracks.push(Track {
            stream: index as usize,
            kind,
            track_id,
            codec: codec.clone(),
        });
        index as usize
    }

    fn set_extradata(&mut self, stream: usize, data: &[u8]) {
        if data.len() > MAX_STRING * 16 {
            return;
        }
        self.streams[stream].extradata = data.to_vec();
    }

    fn update_audio_layout(&mut self, stream: usize, data: &[u8], codec: &Codec) {
        let Some((rate, channels)) = audio_layout(codec, data) else {
            return;
        };
        if rate != 0 {
            self.streams[stream].sample_rate = rate;
        }
        if channels != 0 {
            self.streams[stream].channels = channels;
        }
    }

    fn push(&mut self, packet: Packet) -> bool {
        if self.queue.len() >= 65_536 {
            return false;
        }
        self.queue.push_back(packet);
        true
    }

    /// Reads the tag at `position`, queues any packets it contains and advances to the next
    /// tag. Script tags are inspected for `onMetaData` only.
    fn read_tag(&mut self) -> Result<()> {
        if self.truncated {
            return Ok(());
        }
        if self.position >= self.input.len || self.input.len - self.position < TAG_HEADER {
            self.position = self.input.len;
            return Ok(());
        }
        let tag_start = self.position;
        let header = self
            .input
            .read_exact_array::<{ TAG_HEADER as usize }>(self.position)?;
        let tag_type = header[0] & 0x1f;
        let size = u24(&header[1..4]) as u64;
        let dts = u24(&header[4..7]) as i64 | ((header[7] as i64) << 24);
        let body_at = self.position + TAG_HEADER;
        let available = size.min(self.input.len - body_at);
        self.position = body_at
            .saturating_add(size)
            .saturating_add(PREVIOUS_TAG_SIZE);
        if size == 0 {
            return Ok(());
        }
        if available == 0 {
            self.truncated = true;
            return Ok(());
        }
        if available > rpv_core::container::MAX_ELEMENT {
            self.truncated = true;
            return Ok(());
        }
        let mut body = std::mem::take(&mut self.tag_scratch);
        body.resize(available as usize, 0);
        let read_res = self.input.read_into(body_at, &mut body);
        if read_res.is_ok() {
            if available < size {
                self.truncated = true;
            }
            match tag_type {
                TAG_AUDIO => {
                    let res = self.media(StreamKind::Audio, &body, dts, tag_start);
                    self.tag_scratch = body;
                    res?;
                }
                TAG_VIDEO => {
                    let res = self.media(StreamKind::Video, &body, dts, tag_start);
                    self.tag_scratch = body;
                    res?;
                }
                TAG_SCRIPT => {
                    self.script(&body, body_at + size);
                    self.tag_scratch = body;
                }
                _ => self.tag_scratch = body,
            }
            return Ok(());
        }
        self.tag_scratch = body;
        read_res?;
        Ok(())
    }

    fn script(&mut self, body: &[u8], tag_end: u64) {
        if body.len() <= 18 {
            return;
        }
        let Some((name, value)) = amf::script(body) else {
            return;
        };
        if name != "onMetaData" {
            return;
        }
        if let Some(duration) = value.get("duration").and_then(amf::Value::number)
            && duration > 0.0
            && duration.is_finite()
        {
            self.duration = Some(Duration::from_micros((duration * 1e6) as u64));
        }
        if let Some(width) = value.get("width").and_then(amf::Value::number) {
            self.meta_width = width.clamp(0.0, u32::MAX as f64) as u32;
        }
        if let Some(height) = value.get("height").and_then(amf::Value::number) {
            self.meta_height = height.clamp(0.0, u32::MAX as f64) as u32;
        }
        // The keyframe index is a {times, filepositions} object. FFmpeg only trusts it when
        // both arrays have the same length, more than one entry, and the first position
        // points after the metadata tag.
        let Some(keyframes) = value.get("keyframes") else {
            return;
        };
        let (Some(times), Some(positions)) = (
            keyframes.get("times").and_then(amf::Value::numbers),
            keyframes.get("filepositions").and_then(amf::Value::numbers),
        ) else {
            return;
        };
        if times.len() != positions.len() || positions.len() < 2 || positions.len() > 4_000_000 {
            return;
        }
        let valid = times.iter().zip(&positions).all(|(&time, &position)| {
            time.is_finite()
                && position.is_finite()
                && position >= tag_end as f64
                && position < self.input.len as f64
        });
        if !valid {
            return;
        }
        let mut entries: Vec<Keyframe> = times
            .iter()
            .zip(&positions)
            .map(|(&time, &position)| Keyframe {
                time: time as i64,
                position: position as u64,
            })
            .collect();
        entries.sort_by_key(|entry| entry.time);
        self.keyframes = entries;
        self.scanned_keyframes = true;
    }

    fn media(&mut self, kind: StreamKind, body: &[u8], mut dts: i64, tag_pos: u64) -> Result<()> {
        let mut reader = Body::new(body);
        let Some(flags) = reader.u8() else {
            return Ok(());
        };
        let mut state = TagState {
            flags,
            enhanced: false,
            multitrack: false,
            multitrack_type: 0,
            packet_type: 0,
            codec_id: 0,
            track_id: 0,
        };
        let mut audio: Option<AudioHeader> = None;
        if kind == StreamKind::Audio {
            if flags & 0xf0 == 0x90 {
                self.enhanced_header(&mut reader, &mut state, &mut dts, 5)?;
            } else {
                audio = Some(AudioHeader::from_flags(flags));
                state.codec_id = (flags & 0xf0) as u32;
            }
        } else {
            self.video_header(&mut reader, &mut state)?;
        }
        // Video info/command tags carry color metadata, never a frame.
        if kind == StreamKind::Video && flags & 0x70 == FRAME_INFO {
            return Ok(());
        }

        loop {
            let track_start = reader.at;
            let mut track_size: Option<usize> = None;
            if state.multitrack_type != 0 {
                let Some(size) = reader.be24() else {
                    return Ok(());
                };
                track_size = Some(size as usize);
            }
            let track_data_start = reader.at;

            let codec = if kind == StreamKind::Audio {
                audio_codec(&state)
            } else {
                video_codec(&state, &mut reader)
            };
            let Some(codec) = codec else {
                break;
            };
            let stream = self.stream_for(kind, state.track_id, &codec);

            // Audio streams take their initial layout from the tag flags, the ASC/OpusHead/
            // STREAMINFO extradata or the multichannel configuration tag.
            if kind == StreamKind::Audio
                && let Some(header) = audio
                && self.streams[stream].sample_rate == 0
            {
                // FLV Speex is wideband whatever the rate bits say, as FFmpeg reads it.
                self.streams[stream].sample_rate = if codec == Codec::Other("speex".into()) {
                    16000
                } else {
                    header.sample_rate
                };
                self.streams[stream].channels = header.channels;
            }

            // Enhanced audio multichannel configuration: channel order byte, channel count
            // and an optional speaker map. It applies to every enhanced audio codec and
            // carries no media data.
            if kind == StreamKind::Audio && state.enhanced && state.packet_type == 4 {
                let Some(order) = reader.u8() else {
                    return Ok(());
                };
                let Some(channels) = reader.u8() else {
                    return Ok(());
                };
                if order == 1 && reader.be32().is_none() {
                    // Native order: a 32-bit speaker mask follows.
                    return Ok(());
                } else if order == 2 && reader.take(channels as usize).is_none() {
                    return Ok(());
                }
                if channels != 0 {
                    self.streams[stream].channels = channels as u16;
                }
                if !self.next_track(&mut reader, &mut state, track_start, track_size) {
                    break;
                }
                continue;
            }

            let type_byte = matches!(
                codec,
                Codec::Aac
                    | Codec::Opus
                    | Codec::Flac
                    | Codec::H264
                    | Codec::Mpeg4Asp
                    | Codec::Hevc
                    | Codec::Av1
                    | Codec::Vp9
            );
            let packet_type = if type_byte {
                if state.enhanced {
                    state.packet_type
                } else {
                    let Some(value) = reader.u8() else {
                        return Ok(());
                    };
                    value
                }
            } else {
                0
            };
            let mut pts = dts;
            if codec == Codec::Mpeg4Asp
                || (matches!(codec, Codec::H264 | Codec::Hevc)
                    && (!state.enhanced || packet_type == 1))
            {
                let Some(cts) = reader.be24() else {
                    return Ok(());
                };
                // 24-bit two's complement composition offset.
                let cts = ((cts as i32) << 8 >> 8) as i64;
                pts = dts.saturating_add(cts);
                if cts < 0 || (dts - pts).abs() > 1000 * 60 * 15 {
                    // FFmpeg rejects timestamps more than fifteen minutes apart.
                    if (dts - pts).abs() > 1000 * 60 * 15 {
                        dts = i64::MIN;
                        pts = i64::MIN;
                    }
                }
            }

            if packet_type == 0 && type_byte {
                let len = match track_size {
                    Some(size) => size.saturating_sub(reader.at - track_data_start),
                    None => reader.remaining(),
                };
                let Some(extra) = reader.take(len) else {
                    return Ok(());
                };
                self.set_extradata(stream, extra);
                if kind == StreamKind::Audio {
                    self.update_audio_layout(stream, extra, &codec);
                }
                if !self.next_track(&mut reader, &mut state, track_start, track_size) {
                    break;
                }
                continue;
            }

            let len = match track_size {
                Some(size) => size.saturating_sub(reader.at - track_data_start),
                None => reader.remaining(),
            };
            let Some(data) = reader.take(len) else {
                return Ok(());
            };
            if data.is_empty() {
                if !self.next_track(&mut reader, &mut state, track_start, track_size) {
                    break;
                }
                continue;
            }
            if matches!(codec, Codec::Mp2 | Codec::Mp3 | Codec::Ac3 | Codec::Eac3) {
                let found = rpv_probe::probe(&codec, data).info;
                if found.sample_rate != 0 {
                    self.streams[stream].sample_rate = found.sample_rate;
                }
                if found.channels != 0 {
                    self.streams[stream].channels = found.channels;
                }
            }
            let mut keyframe = kind != StreamKind::Video || state.flags & 0x70 == FRAME_KEY;
            if codec == Codec::H264 && !complete_avc_nals(data, &self.streams[stream].extradata) {
                keyframe = false;
            }
            if !self.push(Packet {
                stream: stream as u32,
                pts: (pts != i64::MIN).then_some(pts),
                dts: (dts != i64::MIN).then_some(dts),
                duration: None,
                keyframe,
                data: data.to_vec(),
            }) {
                break;
            }
            if kind == StreamKind::Video && keyframe && self.keyframes.len() < 4_000_000 {
                self.keyframes.push(Keyframe {
                    time: dts,
                    position: tag_pos,
                });
            }
            if !self.next_track(&mut reader, &mut state, track_start, track_size) {
                break;
            }
        }
        Ok(())
    }

    /// Consumes the tag-level Enhanced RTMP header fields.
    fn enhanced_header(
        &mut self,
        reader: &mut Body<'_>,
        state: &mut TagState,
        dts: &mut i64,
        multitrack_code: u8,
    ) -> Result<()> {
        state.enhanced = true;
        state.packet_type = state.flags & 0x0f;
        let mut guard = 0;
        while state.packet_type == 7 {
            guard += 1;
            if guard > 8 {
                return Err(invalid("too many FLV modification extensions"));
            }
            let Some(first) = reader.u8() else {
                return Ok(());
            };
            let mut ex_size = first as usize + 1;
            if ex_size == 256 {
                let Some(size) = reader.be16() else {
                    return Ok(());
                };
                ex_size = size as usize + 1;
            }
            let Some(ex_data) = reader.take(ex_size) else {
                return Ok(());
            };
            let Some(ex_type) = reader.u8() else {
                return Ok(());
            };
            state.packet_type = ex_type & 0x0f;
            if ex_type & 0xf0 == 0 {
                // TimestampOffsetNano: three bytes, only its millisecond part survives.
                if ex_data.len() == 3 {
                    let nanos = ((ex_data[0] as u32) << 16)
                        | ((ex_data[1] as u32) << 8)
                        | ex_data[2] as u32;
                    *dts = dts.saturating_add((nanos / 1_000_000) as i64);
                }
            }
        }
        if state.packet_type == multitrack_code {
            let Some(types) = reader.u8() else {
                return Ok(());
            };
            state.multitrack_type = types & 0xf0;
            state.packet_type = types & 0x0f;
            state.multitrack = true;
        }
        let Some(codec) = reader.be32() else {
            return Ok(());
        };
        state.codec_id = codec;
        if state.multitrack {
            let Some(track) = reader.u8() else {
                return Ok(());
            };
            state.track_id = track;
        }
        Ok(())
    }

    fn video_header(&mut self, reader: &mut Body<'_>, state: &mut TagState) -> Result<()> {
        state.enhanced = state.flags & 0x80 != 0;
        state.codec_id = (state.flags & 0x0f) as u32;
        if state.enhanced {
            state.packet_type = state.flags & 0x0f;
            let mut guard = 0;
            while state.packet_type == 7 {
                guard += 1;
                if guard > 8 {
                    return Err(invalid("too many FLV modification extensions"));
                }
                let Some(first) = reader.u8() else {
                    return Ok(());
                };
                let mut ex_size = first as usize + 1;
                if ex_size == 256 {
                    let Some(size) = reader.be16() else {
                        return Ok(());
                    };
                    ex_size = size as usize + 1;
                }
                if reader.take(ex_size).is_none() {
                    return Ok(());
                }
                let Some(ex_type) = reader.u8() else {
                    return Ok(());
                };
                state.packet_type = ex_type & 0x0f;
            }
            if state.packet_type == 6 {
                let Some(types) = reader.u8() else {
                    return Ok(());
                };
                state.multitrack_type = types & 0xf0;
                state.packet_type = types & 0x0f;
                state.multitrack = true;
            }
            let Some(codec) = reader.be32() else {
                return Ok(());
            };
            state.codec_id = codec;
            if state.multitrack {
                let Some(track) = reader.u8() else {
                    return Ok(());
                };
                state.track_id = track;
            }
        }
        Ok(())
    }

    /// Moves to the next track in a multitrack tag. Returns false when the tag is done.
    /// `track_size` excludes the three-byte length field, exactly like FFmpeg's
    /// `track_size` after `avio_rb24`.
    fn next_track(
        &mut self,
        reader: &mut Body<'_>,
        state: &mut TagState,
        track_start: usize,
        track_size: Option<usize>,
    ) -> bool {
        let Some(size) = track_size else {
            // Single-track mode: leftover bytes are not another track.
            reader.at = reader.data.len();
            return false;
        };
        let end = track_start.saturating_add(3).saturating_add(size);
        if end <= reader.at {
            reader.at = reader.data.len();
            return false;
        }
        reader.at = end.min(reader.data.len());
        if reader.at >= reader.data.len() {
            return false;
        }
        if state.multitrack_type == 0x20 {
            let Some(codec) = reader.be32() else {
                return false;
            };
            state.codec_id = codec;
        }
        let Some(track) = reader.u8() else {
            return false;
        };
        state.track_id = track;
        true
    }
}

#[derive(Clone, Copy)]
struct AudioHeader {
    sample_rate: u32,
    channels: u16,
}

impl AudioHeader {
    fn from_flags(flags: u8) -> Self {
        let channels = if flags & 0x01 != 0 { 2 } else { 1 };
        let sample_rate = 44100u32 << ((flags & 0x0c) >> 2) >> 3;
        Self {
            sample_rate,
            channels,
        }
    }
}

fn audio_codec(state: &TagState) -> Option<Codec> {
    if state.enhanced {
        return Some(match state.codec_id {
            x if x == fourcc(*b"mp4a") => Codec::Aac,
            x if x == fourcc(*b"Opus") => Codec::Opus,
            x if x == fourcc(*b".mp3") => Codec::Mp3,
            x if x == fourcc(*b"fLaC") => Codec::Flac,
            x if x == fourcc(*b"ac-3") => Codec::Ac3,
            x if x == fourcc(*b"ec-3") => Codec::Eac3,
            other => Codec::Other(format!("flv_audio_{other:08x}")),
        });
    }
    Some(match state.codec_id as u8 & 0xf0 {
        0x00 | 0x30 => {
            if state.flags & 0x02 != 0 {
                Codec::Pcm
            } else {
                Codec::Other("pcm_u8".into())
            }
        }
        0x10 => Codec::Other("adpcm_swf".into()),
        0x20 => Codec::Mp3,
        0x40 | 0x50 | 0x60 => Codec::Other("nellymoser".into()),
        0x70 => Codec::Other("pcm_alaw".into()),
        0x80 => Codec::Other("pcm_mulaw".into()),
        0xa0 => Codec::Aac,
        0xb0 => Codec::Other("speex".into()),
        other => Codec::Other(format!("flv_audio_{other:02x}")),
    })
}

fn video_codec(state: &TagState, reader: &mut Body<'_>) -> Option<Codec> {
    if state.enhanced {
        return Some(match state.codec_id {
            x if x == fourcc(*b"hvc1") || x == fourcc(*b"hev1") => Codec::Hevc,
            x if x == fourcc(*b"av01") => Codec::Av1,
            x if x == fourcc(*b"vp09") => Codec::Vp9,
            x if x == fourcc(*b"avc1") => Codec::H264,
            x if x == fourcc(*b"vp08") => Codec::Vp8,
            other => Codec::Other(format!("flv_video_{other:08x}")),
        });
    }
    Some(match state.codec_id as u8 {
        2 => Codec::Other("flv1".into()),
        3 => Codec::Other("flashsv".into()),
        4 | 5 => {
            // VP6 carries one byte of extradata ahead of the frame.
            let _ = reader.u8();
            Codec::Other(if state.codec_id as u8 == 4 {
                "vp6f".into()
            } else {
                "vp6a".into()
            })
        }
        6 => Codec::Other("flashsv2".into()),
        7 => Codec::H264,
        8 => Codec::Other("h263".into()),
        9 => Codec::Mpeg4Asp,
        12 => Codec::Hevc,
        other => Codec::Other(format!("flv_video_{other:02x}")),
    })
}

// An incomplete length-prefixed AVC payload cannot initialize the reference pictures.
fn complete_avc_nals(mut data: &[u8], extra: &[u8]) -> bool {
    let Some(&length_field) = extra.get(4).filter(|_| extra.first() == Some(&1)) else {
        return true;
    };
    let width = usize::from(length_field & 3) + 1;
    while !data.is_empty() {
        let Some(prefix) = data.get(..width) else {
            return false;
        };
        let length = prefix
            .iter()
            .fold(0usize, |n, byte| (n << 8) | usize::from(*byte));
        let Some(rest) = data.get(width..).and_then(|tail| tail.get(length..)) else {
            return false;
        };
        data = rest;
    }
    true
}

/// Layout recovered from the codec configuration record; zero fields remain unknown.
fn audio_layout(codec: &Codec, data: &[u8]) -> Option<(u32, u16)> {
    match codec {
        Codec::Aac => {
            let first = *data.first()?;
            let second = *data.get(1)?;
            let object_type = first >> 3;
            let index = ((first & 7) << 1) | (second >> 7);
            const RATES: [u32; 13] = [
                96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000,
                7350,
            ];
            let rate = *RATES.get(index as usize)?;
            let mut channels = ((second >> 3) & 0x0f) as u16;
            if channels == 7 {
                channels = 8;
            }
            if (object_type == 5 || object_type == 29)
                && let Some(&third) = data.get(2)
            {
                let ext = ((second & 7) << 2) | (third >> 6);
                if let Some(&rate) = RATES.get(ext as usize) {
                    return Some((rate, channels));
                }
            }
            Some((rate, channels))
        }
        Codec::Opus => {
            let channels = *data.get(9)? as u16;
            Some((48_000, channels))
        }
        Codec::Flac => {
            let streaminfo = if data.starts_with(b"fLaC") {
                data.get(8..)?
            } else {
                data
            };
            let at = streaminfo.get(10..18)?;
            let rate = ((at[0] as u32) << 12) | ((at[1] as u32) << 4) | ((at[2] as u32) >> 4);
            let channels = (((at[2] >> 1) & 0x07) + 1) as u16;
            Some((rate, channels))
        }
        _ => None,
    }
}

impl Demuxer for FlvDemuxer {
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
            if let Some(packet) = self.queue.pop_front() {
                return Ok(Some(packet));
            }
            if self.truncated {
                return Ok(None);
            }
            if self.position >= self.input.len {
                // Like FFmpeg, the last tag only stands in for a missing duration.
                if !self.scanned_duration && self.duration.is_none() {
                    self.scanned_duration = true;
                    self.scan_trailing_duration();
                }
                return Ok(None);
            }
            self.read_tag()?;
        }
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let target = to.as_millis().min(i64::MAX as u128) as i64;
        if !self.scanned_keyframes {
            self.scan_keyframes()?;
            self.scanned_keyframes = true;
        }
        // Reading appends keyframes after the one-off scan, so the list is not kept sorted.
        // Pick the latest keyframe at or before the target, or the first one before the file.
        let position = self
            .keyframes
            .iter()
            .filter(|entry| entry.time <= target)
            .max_by_key(|entry| entry.time)
            .or_else(|| self.keyframes.iter().min_by_key(|entry| entry.time))
            .map_or(self.data_start, |entry| entry.position);
        self.queue.clear();
        self.truncated = false;
        self.position = position;
        Ok(())
    }
}

impl FlvDemuxer {
    /// When `onMetaData` has no duration FFmpeg looks at the last tag's timestamp. The last
    /// four bytes hold the previous tag size, which locates that tag's 11-byte header.
    fn scan_trailing_duration(&mut self) {
        let mut end = self.input.len;
        for _ in 0..4 {
            if end < 8 {
                return;
            }
            let Ok(tail) = self.input.read(end - 4, 4) else {
                return;
            };
            let size = u32::from_be_bytes(tail.try_into().unwrap()) as u64;
            if size == 0 || size >= end {
                return;
            }
            if end < 7 + size {
                return;
            }
            // The tag's data size, then its timestamp and extension byte.
            let Ok(header) = self.input.read(end - 3 - size, 7) else {
                return;
            };
            if u24(&header[..3]) as u64 + TAG_HEADER != size {
                return;
            }
            let ts = u24(&header[3..6]) as i64 | ((header[6] as i64) << 24);
            if ts != 0 {
                self.duration = Some(Duration::from_millis(ts as u64));
                return;
            }
            if end < 8 {
                return;
            }
            end -= size + 4;
        }
    }

    fn scan_keyframes(&mut self) -> Result<()> {
        let mut position = self.data_start;
        let mut audio: Vec<Keyframe> = Vec::new();
        while position + TAG_HEADER <= self.input.len {
            let header = self.input.read(position, TAG_HEADER)?;
            let tag_type = header[0] & 0x1f;
            let size = u24(&header[1..4]) as u64;
            let dts = u24(&header[4..7]) as i64 | ((header[7] as i64) << 24);
            if size > 0 && position + TAG_HEADER < self.input.len {
                let flags = self.input.read(position + TAG_HEADER, 1)?[0];
                if tag_type == TAG_VIDEO && flags & 0x70 == FRAME_KEY {
                    self.keyframes.push(Keyframe {
                        time: dts,
                        position,
                    });
                } else if tag_type == TAG_AUDIO {
                    audio.push(Keyframe {
                        time: dts,
                        position,
                    });
                }
            }
            let next = position
                .saturating_add(TAG_HEADER)
                .saturating_add(size)
                .saturating_add(PREVIOUS_TAG_SIZE);
            if next <= position {
                break;
            }
            position = next;
        }
        if self.keyframes.is_empty() {
            self.keyframes = audio;
        }
        self.keyframes.sort_by_key(|entry| entry.time);
        self.keyframes.dedup_by_key(|entry| entry.position);
        Ok(())
    }
}
