//! Native ASF / WMV / WMA demuxer.
//!
//! The header is a sequence of GUID objects (file properties, stream properties, extended
//! stream properties, content description, codec list, language list, data object, simple
//! index). Data is a sequence of fixed-size packets whose payloads may be fragmented across
//! packets, may carry replicated data (media object size and timestamp), and may be split
//! into subpayloads (`replicated data length == 1`). This demuxer follows FFmpeg's
//! `asfdec_f` packet assembly and timestamp rules, including the preroll subtraction, so
//! `rpv-pktcmp` compares equal packet lists.
//!
//! WMA audio and WMV/VC-1 video are identified but not decoded here. `wmv3` and other codecs
//! without a variant in `rpv_core::Codec` are reported as `Codec::Other` with FFmpeg's name,
//! which is what the temporary bridge reports as well.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use rpv_core::{
    container::{Input, invalid},
    *,
};
use std::{path::Path, time::Duration};

const TIME_BASE: Rational = Rational { num: 1, den: 1000 };
const MAX_STREAMS: usize = 127;
const MAX_OBJECT: u64 = 64 * 1024 * 1024;
const NO_TIMESTAMP: i64 = i64::MIN;
const NO_SIZE: u64 = u64::MAX;
const HEADER_SIZE: usize = 24;

const GUID_HEADER: [u8; 16] = [
    0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62, 0xce, 0x6c,
];
const GUID_FILE: [u8; 16] = [
    0xa1, 0xdc, 0xab, 0x8c, 0x47, 0xa9, 0xcf, 0x11, 0x8e, 0xe4, 0x00, 0xc0, 0x0c, 0x20, 0x53, 0x65,
];
const GUID_STREAM: [u8; 16] = [
    0x91, 0x07, 0xdc, 0xb7, 0xb7, 0xa9, 0xcf, 0x11, 0x8e, 0xe6, 0x00, 0xc0, 0x0c, 0x20, 0x53, 0x65,
];
const GUID_EXT_STREAM: [u8; 16] = [
    0xcb, 0xa5, 0xe6, 0x14, 0x72, 0xc6, 0x32, 0x43, 0x83, 0x99, 0xa9, 0x69, 0x52, 0x06, 0x5b, 0x5a,
];
const GUID_AUDIO: [u8; 16] = [
    0x40, 0x9e, 0x69, 0xf8, 0x4d, 0x5b, 0xcf, 0x11, 0xa8, 0xfd, 0x00, 0x80, 0x5f, 0x5c, 0x44, 0x2b,
];
const GUID_VIDEO: [u8; 16] = [
    0xc0, 0xef, 0x19, 0xbc, 0x4d, 0x5b, 0xcf, 0x11, 0xa8, 0xfd, 0x00, 0x80, 0x5f, 0x5c, 0x44, 0x2b,
];
const GUID_JFIF: [u8; 16] = [
    0x00, 0xe1, 0x1b, 0xb6, 0x4e, 0x5b, 0xcf, 0x11, 0xa8, 0xfd, 0x00, 0x80, 0x5f, 0x5c, 0x44, 0x2b,
];
const GUID_COMMAND: [u8; 16] = [
    0xc0, 0xcf, 0xda, 0x59, 0xe6, 0x59, 0xd0, 0x11, 0xa3, 0xac, 0x00, 0xa0, 0xc9, 0x03, 0x48, 0xf6,
];
const GUID_EXT_EMBED: [u8; 16] = [
    0xe2, 0x65, 0xfb, 0x3a, 0xef, 0x47, 0xf2, 0x40, 0xac, 0x2c, 0x70, 0xa9, 0x0d, 0x71, 0xd3, 0x43,
];
const GUID_CODEC_COMMENT: [u8; 16] = [
    0x40, 0x52, 0xd1, 0x86, 0x1d, 0x31, 0xd0, 0x11, 0xa3, 0xa4, 0x00, 0xa0, 0xc9, 0x03, 0x48, 0xf6,
];
const GUID_CODEC_COMMENT1: [u8; 16] = [
    0x41, 0x52, 0xd1, 0x86, 0x1d, 0x31, 0xd0, 0x11, 0xa3, 0xa4, 0x00, 0xa0, 0xc9, 0x03, 0x48, 0xf6,
];
const GUID_COMMENT: [u8; 16] = [
    0x33, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62, 0xce, 0x6c,
];
const GUID_DATA: [u8; 16] = [
    0x36, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62, 0xce, 0x6c,
];
const GUID_SIMPLE_INDEX: [u8; 16] = [
    0x90, 0x08, 0x00, 0x33, 0xb1, 0xe5, 0xcf, 0x11, 0x89, 0xf4, 0x00, 0xa0, 0xc9, 0x03, 0x49, 0xcb,
];
const GUID_EXT_CONTENT: [u8; 16] = [
    0x40, 0xa4, 0xd0, 0xd2, 0x07, 0xe3, 0xd2, 0x11, 0x97, 0xf0, 0x00, 0xa0, 0xc9, 0x5e, 0xa8, 0x50,
];
const GUID_METADATA: [u8; 16] = [
    0xea, 0xcb, 0xf8, 0xc5, 0xaf, 0x5b, 0x77, 0x48, 0x84, 0x67, 0xaa, 0x8c, 0x44, 0xfa, 0x4c, 0xca,
];
const GUID_METADATA_LIBRARY: [u8; 16] = [
    0x94, 0x1c, 0x23, 0x44, 0x98, 0x94, 0xd1, 0x49, 0xa1, 0x41, 0x1d, 0x13, 0x4e, 0x45, 0x70, 0x54,
];
const GUID_MARKER: [u8; 16] = [
    0x01, 0xcd, 0x87, 0xf4, 0x51, 0xa9, 0xcf, 0x11, 0x8e, 0xe6, 0x00, 0xc0, 0x0c, 0x20, 0x53, 0x65,
];
const GUID_HEAD1: [u8; 16] = [
    0xb5, 0x03, 0xbf, 0x5f, 0x2e, 0xa9, 0xcf, 0x11, 0x8e, 0xe3, 0x00, 0xc0, 0x0c, 0x20, 0x53, 0x65,
];
const GUID_LANGUAGE: [u8; 16] = [
    0xa9, 0x46, 0x43, 0x7c, 0xe0, 0xef, 0xfc, 0x4b, 0xb2, 0x29, 0x39, 0x3e, 0xde, 0x41, 0x5c, 0x85,
];

/// Buffered sequential reader over the input. Every read is bounded by `MAX_OBJECT`, so a
/// length field taken from the file cannot ask for an unbounded allocation.
struct Reader {
    input: Input,
    buffer: Vec<u8>,
    at: usize,
    base: u64,
}

impl Reader {
    fn new(input: Input) -> Self {
        Self {
            input,
            buffer: Vec::new(),
            at: 0,
            base: 0,
        }
    }

    fn length(&self) -> u64 {
        self.input.len
    }

    fn position(&self) -> u64 {
        self.base + self.at as u64
    }

    fn seek(&mut self, position: u64) {
        if position >= self.base && position <= self.base + self.buffer.len() as u64 {
            self.at = (position - self.base) as usize;
        } else {
            self.base = position;
            self.buffer.clear();
            self.at = 0;
        }
    }

    fn ensure(&mut self, len: usize) -> Result<()> {
        if len as u64 > MAX_OBJECT {
            return Err(invalid("ASF read exceeds allocation limit"));
        }
        if self.at.saturating_add(len) <= self.buffer.len() {
            return Ok(());
        }
        let position = self.position();
        let want = (len.max(64 * 1024) as u64).min(self.input.len.saturating_sub(position));
        if want < len as u64 {
            return Err(Error::Eof);
        }
        self.buffer = self.input.read(position, want)?;
        self.base = position;
        self.at = 0;
        Ok(())
    }

    fn take(&mut self, len: usize) -> Result<&[u8]> {
        self.ensure(len)?;
        let start = self.at;
        self.at += len;
        Ok(&self.buffer[start..start + len])
    }

    fn skip(&mut self, len: u64) -> Result<()> {
        let end = self.position().saturating_add(len);
        if end <= self.base + self.buffer.len() as u64 {
            self.at = (end - self.base) as usize;
            Ok(())
        } else if end > self.input.len {
            Err(Error::Eof)
        } else {
            self.seek(end);
            Ok(())
        }
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn guid(&mut self) -> Result<[u8; 16]> {
        Ok(self.take(16)?.try_into().unwrap())
    }

    fn vector(&mut self, len: usize) -> Result<Vec<u8>> {
        Ok(self.take(len)?.to_vec())
    }

    fn utf16(&mut self, len: usize) -> Result<String> {
        let bytes = self.take(len.min(MAX_OBJECT as usize))?;
        let mut units = Vec::with_capacity(bytes.len() / 2);
        for pair in bytes.as_chunks::<2>().0 {
            units.push(u16::from_le_bytes(*pair));
        }
        Ok(String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_owned())
    }
}

#[derive(Clone, Copy, Default)]
struct FileProperties {
    file_size: u64,
    play_time: u64,
    preroll: u32,
    flags: u32,
    min_packet: u32,
    max_packet: u32,
}

struct Pending {
    data: Vec<u8>,
    pts: Option<i64>,
    dts: Option<i64>,
    keyframe: bool,
    /// Offset of the ASF packet that started this media object, used by the seek index.
    position: u64,
}

#[derive(Default)]
struct Track {
    stream: Option<usize>,
    kind: Option<StreamKind>,
    frag_offset: usize,
    object_size: usize,
    pending: Option<Pending>,
    skip_to_key: bool,
    clean: bool,
    ds_span: u32,
    ds_packet_size: u32,
    ds_chunk_size: u32,
    payloads: Vec<(u8, u16)>,
    language_index: u16,
}

impl Track {
    fn new() -> Self {
        Self {
            language_index: u16::MAX,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct IndexEntry {
    position: u64,
    time: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Packet,
    Need,
    End,
}

pub struct AsfDemuxer {
    reader: Reader,
    streams: Vec<StreamInfo>,
    audio_coding: Vec<AudioCoding>,
    tracks: Vec<Track>,
    asf_to_stream: Vec<Option<usize>>,
    duration: Option<Duration>,
    header: FileProperties,
    data_offset: u64,
    data_object_offset: u64,
    data_object_size: u64,
    packet_size: u64,
    packet_pos: u64,
    packet_size_left: i64,
    packet_flags: u8,
    packet_property: u8,
    packet_timestamp: u32,
    packet_segsizetype: u8,
    packet_segments: i32,
    packet_replic_size: u16,
    packet_key_frame: bool,
    packet_padsize: i64,
    packet_frag_offset: u32,
    packet_frag_size: u32,
    packet_frag_timestamp: i64,
    ts_is_pts: bool,
    packet_multi_size: i64,
    packet_time_delta: i64,
    packet_time_start: i64,
    current: Option<usize>,
    uses_std_ecc: i32,
    index: Vec<IndexEntry>,
    index_read: bool,
    index_scanned: bool,
    languages: Vec<String>,
    /// `WM/Picture` covers with their picture type, the front cover (3) preferred.
    pictures: Vec<(u8, Attachment)>,
    attachments: Vec<Attachment>,
}

impl AsfDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_input(Input::open(path)?)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_input(Input::memory(data))
    }

    fn from_input(input: Input) -> Result<Self> {
        if input.len < 30 {
            return Err(invalid("ASF header truncated"));
        }
        let mut this = Self {
            reader: Reader::new(input),
            streams: Vec::new(),
            audio_coding: Vec::new(),
            tracks: (0..128).map(|_| Track::new()).collect(),
            asf_to_stream: vec![None; 128],
            duration: None,
            header: FileProperties::default(),
            data_offset: 0,
            data_object_offset: 0,
            data_object_size: NO_SIZE,
            packet_size: 0,
            packet_pos: 0,
            packet_size_left: 0,
            packet_flags: 0,
            packet_property: 0,
            packet_timestamp: 0,
            packet_segsizetype: 0,
            packet_segments: 0,
            packet_replic_size: 0,
            packet_key_frame: false,
            packet_padsize: 0,
            packet_frag_offset: 0,
            packet_frag_size: 0,
            packet_frag_timestamp: 0,
            ts_is_pts: false,
            packet_multi_size: 0,
            packet_time_delta: 0,
            packet_time_start: 0,
            current: None,
            uses_std_ecc: 0,
            index: Vec::new(),
            index_read: false,
            index_scanned: false,
            languages: Vec::new(),
            pictures: Vec::new(),
            attachments: Vec::new(),
        };
        this.read_header()?;
        this.reader.seek(this.data_offset);
        Ok(this)
    }

    fn read_header(&mut self) -> Result<()> {
        if self.reader.guid()? != GUID_HEADER {
            return Err(invalid("missing ASF header GUID"));
        }
        let _size = self.reader.u64()?;
        let _count = self.reader.u32()?;
        let _reserved = self.reader.u8()?;
        let _reserved = self.reader.u8()?;
        loop {
            let position = self.reader.position();
            let guid = self.reader.guid()?;
            let size = self.reader.u64()?;
            if guid == GUID_DATA {
                self.data_object_offset = position + HEADER_SIZE as u64;
                self.data_object_size = if self.header.flags & 0x01 == 0 && size >= 100 {
                    size - HEADER_SIZE as u64
                } else {
                    NO_SIZE
                };
                break;
            }
            if size < HEADER_SIZE as u64 {
                return Err(invalid("ASF object smaller than its header"));
            }
            if guid == GUID_FILE {
                self.file_properties()?;
            } else if guid == GUID_STREAM {
                self.stream_properties(size)?;
            } else if guid == GUID_EXT_STREAM {
                self.ext_stream_properties()?;
                // An embedded Stream Properties object may follow; like FFmpeg, read it as
                // the next object instead of skipping to the end of this one.
                continue;
            } else if guid == GUID_LANGUAGE {
                self.language_list()?;
            } else if guid == GUID_CODEC_COMMENT || guid == GUID_CODEC_COMMENT1 {
                self.codec_list()?;
            } else if guid == GUID_EXT_CONTENT || guid == GUID_METADATA_LIBRARY {
                // Descriptive metadata does not change stream mapping or packets; only its
                // cover pictures are kept, and a damaged descriptor list is ignored.
                let _ = self.descriptors(guid == GUID_METADATA_LIBRARY);
            } else if guid == GUID_COMMENT || guid == GUID_METADATA || guid == GUID_MARKER {
                // Descriptive metadata does not change stream mapping or packets.
            } else if guid == GUID_HEAD1 {
                let _ = self.reader.guid()?;
                self.reader.skip(6)?;
                continue;
            }
            let next = position.saturating_add(size);
            if next > self.reader.length() {
                return Err(Error::Eof);
            }
            self.reader.seek(next);
            if self.reader.position() >= self.reader.length() {
                return Err(invalid("ASF header has no data object"));
            }
        }
        // File ID, total data packets and the two reserved bytes.
        let _file_id = self.reader.guid()?;
        let _packets = self.reader.u64()?;
        let _reserved = self.reader.u16()?;
        self.data_offset = self.reader.position();
        self.packet_size = self.header.max_packet as u64;
        self.apply_languages();
        let pictures = std::mem::take(&mut self.pictures);
        let front = pictures
            .iter()
            .position(|(kind, _)| *kind == 3)
            .unwrap_or(0);
        self.attachments
            .extend(pictures.into_iter().nth(front).map(|(_, picture)| picture));
        Ok(())
    }

    /// Reads the `WM/Picture` attributes of an Extended Content Description object or, with
    /// `library`, of a Metadata Library object (where pictures over 64 KiB live).
    fn descriptors(&mut self, library: bool) -> Result<()> {
        let count = self.reader.u16()?;
        for _ in 0..count {
            let (name_len, kind, value_len) = if library {
                let _language = self.reader.u16()?;
                let _stream = self.reader.u16()?;
                let name_len = self.reader.u16()?;
                let kind = self.reader.u16()?;
                (name_len, kind, self.reader.u32()?)
            } else {
                let name_len = self.reader.u16()?;
                let name = self.reader.utf16(name_len as usize)?;
                let kind = self.reader.u16()?;
                let value_len = u32::from(self.reader.u16()?);
                self.picture(&name, kind, value_len)?;
                continue;
            };
            let name = self.reader.utf16(name_len as usize)?;
            self.picture(&name, kind, value_len)?;
        }
        Ok(())
    }

    /// Keeps a byte-array `WM/Picture` value: picture type, data size, UTF-16 media type and
    /// description, then the picture. Other attributes are skipped.
    fn picture(&mut self, name: &str, kind: u16, len: u32) -> Result<()> {
        if name != "WM/Picture" || kind != 1 || len as usize > rpv_core::cover::MAX_PICTURE {
            return self.reader.skip(u64::from(len));
        }
        let value = self.reader.vector(len as usize)?;
        if let Some(picture) = wm_picture(&value) {
            self.pictures.push(picture);
        }
        Ok(())
    }

    fn file_properties(&mut self) -> Result<()> {
        let _guid = self.reader.guid()?;
        self.header.file_size = self.reader.u64()?;
        let _created = self.reader.u64()?;
        let _packets = self.reader.u64()?;
        self.header.play_time = self.reader.u64()?;
        let _send_time = self.reader.u64()?;
        self.header.preroll = self.reader.u32()?;
        let _ignore = self.reader.u32()?;
        self.header.flags = self.reader.u32()?;
        self.header.min_packet = self.reader.u32()?;
        self.header.max_packet = self.reader.u32()?;
        if self.header.min_packet >= 1 << 29 {
            return Err(invalid("invalid ASF minimum packet size"));
        }
        let _bitrate = self.reader.u32()?;
        let actual = self.reader.length();
        let declared = self.header.file_size;
        let consistent =
            actual == 0 || declared == 0 || actual.abs_diff(declared) < actual.min(declared) / 20;
        if consistent && self.header.play_time > 0 {
            let millis = (self.header.play_time / 10_000) as i64 - self.header.preroll as i64;
            if millis > 0 {
                self.duration = Some(Duration::from_millis(millis as u64));
            }
        }
        Ok(())
    }

    fn stream_properties(&mut self, size: u64) -> Result<()> {
        if self.streams.len() >= MAX_STREAMS {
            return Err(invalid("too many ASF streams"));
        }
        let body_start = self.reader.position();
        let stream_type = self.reader.guid()?;
        let kind = if stream_type == GUID_AUDIO {
            Some(StreamKind::Audio)
        } else if stream_type == GUID_VIDEO || stream_type == GUID_JFIF {
            Some(StreamKind::Video)
        } else if stream_type == GUID_COMMAND {
            Some(StreamKind::Audio) // dropped like FFmpeg's data streams; not exposed
        } else if stream_type == GUID_EXT_EMBED {
            // DVR-MS embedded audio needs codec probing; the stream is not exposed.
            None
        } else {
            None
        };
        let _concealment = self.reader.guid()?;
        let _total = self.reader.u64()?;
        let type_size = self.reader.u32()? as usize;
        let _reserved = self.reader.u32()?;
        let asf_id = (self.reader.u16()? & 0x7f) as usize;
        let _reserved = self.reader.u32()?;

        let mut codec = Codec::Other("unknown".into());
        let mut width = 0u32;
        let mut height = 0u32;
        let mut sample_rate = 0u32;
        let mut channels = 0u16;
        let mut extradata = Vec::new();
        let mut coding = AudioCoding::default();
        let mut supported = kind.is_some();
        let mut ds = (0u32, 0u32, 0u32);
        match kind {
            Some(StreamKind::Audio) if stream_type == GUID_AUDIO => {
                let (name, rate, layout, extra, parameters) = self.wav_header(type_size)?;
                coding = parameters;
                codec = name;
                sample_rate = rate;
                channels = layout;
                extradata = extra;
                let current = self.reader.position();
                if size >= current - body_start + 8 + HEADER_SIZE as u64 {
                    ds.0 = self.reader.u8()? as u32;
                    ds.1 = self.reader.u16()? as u32;
                    ds.2 = self.reader.u16()? as u32;
                    let _data_size = self.reader.u16()?;
                    let _silence = self.reader.u8()?;
                }
            }
            Some(StreamKind::Video) => {
                let consumed = self.reader.position() - body_start;
                if size >= consumed + HEADER_SIZE as u64 + 51 {
                    let _encoded_width = self.reader.u32()?;
                    let _encoded_height = self.reader.u32()?;
                    let _flags = self.reader.u8()?;
                    let _format_size = self.reader.u16()?;
                    let size_x = self.reader.u32()?;
                    width = self.reader.u32()?;
                    height = self.reader.u32()?;
                    let _panes = self.reader.u16()?;
                    let _depth = self.reader.u16()?;
                    let tag = self.reader.u32()?;
                    self.reader.skip(20)?;
                    if size_x > 40 {
                        let extra_len = (size_x - 40) as usize;
                        if extra_len > MAX_OBJECT as usize {
                            return Err(invalid("ASF video extradata too large"));
                        }
                        let current = self.reader.position();
                        let remaining = body_start + size - HEADER_SIZE as u64 - current;
                        if extra_len as u64 > remaining {
                            return Err(invalid("ASF video extradata exceeds object"));
                        }
                        extradata = self.reader.vector(extra_len)?;
                    }
                    codec = if stream_type == GUID_JFIF {
                        Codec::Other("mjpeg".into())
                    } else {
                        bmp_codec(tag)
                    };
                } else {
                    supported = false;
                }
            }
            Some(StreamKind::Audio) => {
                // Command streams stay unexposed.
                supported = false;
            }
            _ => supported = false,
        }
        let stream = if supported {
            let index = self.streams.len() as u32;
            self.streams.push(StreamInfo {
                index,
                kind: kind.unwrap_or(StreamKind::Audio),
                codec,
                time_base: TIME_BASE,
                language: None,
                title: None,
                default: false,
                forced: false,
                extradata,
                width,
                height,
                sample_rate,
                channels,
            });
            self.audio_coding.push(coding);
            Some(index as usize)
        } else {
            None
        };
        if asf_id < self.tracks.len() {
            let track = &mut self.tracks[asf_id];
            track.stream = stream;
            track.kind = kind;
            track.ds_span = ds.0;
            track.ds_packet_size = ds.1;
            track.ds_chunk_size = ds.2;
            if ds.0 > 1 && (ds.2 == 0 || ds.1 / ds.2 <= 1 || !ds.1.is_multiple_of(ds.2)) {
                track.ds_span = 0;
            }
            self.asf_to_stream[asf_id] = stream;
        }
        let end = body_start + size - HEADER_SIZE as u64;
        if end <= self.reader.length() {
            self.reader.seek(end);
        }
        Ok(())
    }

    fn wav_header(&mut self, size: usize) -> Result<(Codec, u32, u16, Vec<u8>, AudioCoding)> {
        if size < 14 {
            return Err(invalid("ASF WAVEFORMATEX shorter than 14 bytes"));
        }
        if size > MAX_OBJECT as usize {
            return Err(invalid("ASF WAVEFORMATEX too large"));
        }
        let data = self.reader.vector(size)?;
        let id = u16::from_le_bytes(data[0..2].try_into().unwrap());
        let (tag, channels, rate, bits, extra_offset) = if id == 0xfffe && data.len() >= 40 {
            let mask = u32::from_le_bytes(data[20..24].try_into().unwrap());
            let sub = u16::from_le_bytes(data[24..26].try_into().unwrap());
            let channels = if mask.count_ones() > 0 {
                mask.count_ones() as u16
            } else {
                u16::from_le_bytes(data[2..4].try_into().unwrap())
            };
            (
                sub,
                channels,
                u32::from_le_bytes(data[4..8].try_into().unwrap()),
                u16::from_le_bytes(data[14..16].try_into().unwrap()),
                40,
            )
        } else {
            let channels = u16::from_le_bytes(data[2..4].try_into().unwrap());
            let rate = u32::from_le_bytes(data[4..8].try_into().unwrap());
            let bits = if data.len() >= 16 {
                u16::from_le_bytes(data[14..16].try_into().unwrap())
            } else {
                8
            };
            (id, channels, rate, bits, 18)
        };
        if rate == 0 {
            return Err(invalid("ASF audio stream has no sample rate"));
        }
        let mut extra = Vec::new();
        if data.len() >= extra_offset {
            let mut cb = if data.len() >= 18 {
                u16::from_le_bytes(data[16..18].try_into().unwrap()) as usize
            } else {
                0
            };
            if id == 0xfffe && extra_offset == 40 {
                // WAVEFORMATEXTENSIBLE stores 22 bytes before the codec-private data.
                cb = cb.saturating_sub(22);
            }
            let available = data.len().saturating_sub(extra_offset);
            let len = cb.min(available);
            if len > 0 {
                extra = data[extra_offset..extra_offset + len].to_vec();
            }
        }
        let coding = AudioCoding {
            block_align: u32::from(u16::from_le_bytes(data[12..14].try_into().unwrap())),
            bit_rate: u64::from(u32::from_le_bytes(data[8..12].try_into().unwrap())) * 8,
            bits_per_sample: u32::from(bits),
        };
        Ok((wav_codec(tag, bits), rate, channels, extra, coding))
    }

    fn ext_stream_properties(&mut self) -> Result<()> {
        let _start = self.reader.u64()?;
        let _end = self.reader.u64()?;
        let _leak_rate = self.reader.u32()?;
        let _bucket = self.reader.u32()?;
        let _fullness = self.reader.u32()?;
        let _alt_rate = self.reader.u32()?;
        let _alt_bucket = self.reader.u32()?;
        let _alt_fullness = self.reader.u32()?;
        let _max_object = self.reader.u32()?;
        let _flags = self.reader.u32()?;
        let stream = self.reader.u16()? as usize;
        let language = self.reader.u16()?;
        let _average_time = self.reader.u64()?;
        let name_count = self.reader.u16()?;
        let payload_count = self.reader.u16()?;
        if stream < self.tracks.len() {
            self.tracks[stream].language_index = language;
            self.tracks[stream].payloads.clear();
        }
        for _ in 0..name_count {
            let _lang = self.reader.u16()?;
            let len = self.reader.u16()? as usize;
            self.reader.skip(len as u64)?;
        }
        for _ in 0..payload_count {
            let guid = self.reader.guid()?;
            let size = self.reader.u16()?;
            let len = self.reader.u32()?;
            if len > MAX_OBJECT as u32 {
                return Err(invalid("ASF payload extension too large"));
            }
            self.reader.skip(len as u64)?;
            if stream < self.tracks.len() && self.tracks[stream].payloads.len() < 8 {
                self.tracks[stream].payloads.push((guid[0], size));
            }
        }
        Ok(())
    }

    /// The codec list is descriptive only: FFmpeg ignores it as well. Parsing is
    /// best-effort because the header loop seeks to the object end regardless.
    fn codec_list(&mut self) -> Result<()> {
        let Ok(count) = self.reader.u16() else {
            return Ok(());
        };
        for _ in 0..count.min(1024) {
            let Ok(_codec_type) = self.reader.u16() else {
                break;
            };
            let Ok(len) = self.reader.u16() else {
                break;
            };
            if len > 0 && self.reader.utf16(len as usize).is_err() {
                break;
            }
        }
        Ok(())
    }

    fn language_list(&mut self) -> Result<()> {
        let count = self.reader.u16()?;
        self.languages.clear();
        for _ in 0..count.min(128) {
            let len = self.reader.u8()? as usize;
            let language = if len == 0 {
                String::new()
            } else {
                self.reader.utf16(len)?
            };
            self.languages.push(language);
        }
        Ok(())
    }

    fn apply_languages(&mut self) {
        for track in &self.tracks {
            let Some(stream) = track.stream else {
                continue;
            };
            if track.language_index as usize >= self.languages.len() {
                continue;
            }
            let rfc = &self.languages[track.language_index as usize];
            if rfc.len() > 1 {
                let primary = rfc[..2].to_ascii_lowercase();
                if let Some(code) = iso639_2(&primary) {
                    self.streams[stream].language = Some(code.to_owned());
                }
            }
        }
    }

    fn reset_packet(&mut self) {
        self.packet_size_left = 0;
        self.packet_flags = 0;
        self.packet_property = 0;
        self.packet_timestamp = 0;
        self.packet_segsizetype = 0;
        self.packet_segments = 0;
        self.packet_replic_size = 0;
        self.packet_key_frame = false;
        self.packet_padsize = 0;
        self.packet_frag_offset = 0;
        self.packet_frag_size = 0;
        self.packet_frag_timestamp = 0;
        self.packet_multi_size = 0;
        self.packet_time_delta = 0;
        self.packet_time_start = 0;
        self.current = None;
        for track in &mut self.tracks {
            track.pending = None;
            track.object_size = 0;
            track.frag_offset = 0;
        }
    }

    /// `DO_2BITS` from `asfdec_f`: an optional length field whose width is selected by two
    /// flag bits; zero selects the default.
    fn two_bits(&mut self, flags: u8, default: u32) -> Result<(u32, u64)> {
        Ok(match flags & 3 {
            3 => (self.reader.u32()?, 4),
            2 => (self.reader.u16()? as u32, 2),
            1 => (self.reader.u8()? as u32, 1),
            _ => (default, 0),
        })
    }

    fn get_packet(&mut self) -> Result<bool> {
        let start = self.reader.position();
        self.packet_pos = start;
        let mut rsize = 8u64;
        let first;
        let second;
        if self.uses_std_ecc > 0 {
            let mut c = -1i32;
            let mut d = -1i32;
            let mut e = -1i32;
            let mut found = false;
            for _ in 0..32768 {
                c = d;
                d = e;
                e = self.reader.u8()? as i32;
                if c == 0x82 && d == 0 && e == 0 {
                    found = true;
                    break;
                }
            }
            if !found || c & 0x8f != 0x82 || d != 0 || e != 0 {
                return Ok(false);
            }
            first = self.reader.u8()?;
            second = self.reader.u8()?;
            rsize += 3;
        } else {
            let c = self.reader.u8()?;
            let mut d = -1i32;
            let mut e = -1i32;
            if c & 0x80 != 0 {
                rsize += 1;
                if c & 0x60 == 0 {
                    d = self.reader.u8()? as i32;
                    e = self.reader.u8()? as i32;
                    let skip = (c & 0x0f) as i64 - 2;
                    if skip > 0 {
                        self.reader.skip(skip as u64)?;
                    }
                    rsize += (c & 0x0f) as u64;
                }
                if self.uses_std_ecc == 0 {
                    self.uses_std_ecc = if c == 0x82 && d == 0 && e == 0 { 1 } else { -1 };
                }
                first = self.reader.u8()?;
            } else {
                self.uses_std_ecc = -1;
                first = c;
            }
            second = self.reader.u8()?;
        }
        self.packet_flags = first;
        self.packet_property = second;

        let (packet_length, used) =
            self.two_bits(self.packet_flags >> 5, self.packet_size as u32)?;
        rsize += used;
        let (_sequence, used) = self.two_bits(self.packet_flags >> 1, 0)?;
        rsize += used;
        let (mut padsize, used) = self.two_bits(self.packet_flags >> 3, 0)?;
        rsize += used;
        if packet_length == 0 || packet_length >= 1 << 29 {
            return Err(invalid("invalid ASF packet length"));
        }
        if padsize >= packet_length {
            return Err(invalid("invalid ASF padding size"));
        }
        self.packet_timestamp = self.reader.u32()?;
        let _duration = self.reader.u16()?;
        if self.packet_flags & 0x01 != 0 {
            self.packet_segsizetype = self.reader.u8()?;
            rsize += 1;
            self.packet_segments = (self.packet_segsizetype & 0x3f) as i32;
        } else {
            self.packet_segments = 1;
            self.packet_segsizetype = 0x80;
        }
        if rsize > packet_length.saturating_sub(padsize) as u64 {
            self.packet_size_left = 0;
            return Err(invalid("invalid ASF packet header length"));
        }
        self.packet_size_left = packet_length as i64 - padsize as i64 - rsize as i64;
        if packet_length < self.header.min_packet {
            padsize += self.header.min_packet - packet_length;
        }
        self.packet_padsize = padsize as i64;
        Ok(true)
    }

    fn frame_header(&mut self) -> Result<()> {
        let mut rsize = 1u64;
        self.packet_segments -= 1;
        let num = self.reader.u8()?;
        self.packet_key_frame = num >> 7 != 0;
        let asf_id = (num & 0x7f) as usize;
        let stream = self.asf_to_stream.get(asf_id).copied().flatten();
        if stream.is_some() {
            self.current = Some(asf_id);
        } else {
            self.current = None;
        }
        let (_, used) = self.two_bits(self.packet_property >> 4, 0)?;
        rsize += used;
        let (offset, used) = self.two_bits(self.packet_property >> 2, 0)?;
        self.packet_frag_offset = offset;
        rsize += used;
        let (replic, used) = self.two_bits(self.packet_property, 0)?;
        self.packet_replic_size = replic.min(u16::MAX as u32) as u16;
        rsize += used;
        if rsize + self.packet_replic_size as u64 > self.packet_size_left.max(0) as u64 {
            return Err(invalid("ASF replicated data exceeds packet"));
        }
        if self.packet_replic_size >= 8 {
            let end = self.reader.position() + self.packet_replic_size as u64;
            let object_size = self.reader.u32()?;
            if object_size >= 1 << 24 {
                return Err(invalid("invalid ASF media object size"));
            }
            self.tracks[asf_id].object_size = object_size as usize;
            self.packet_frag_timestamp = self.reader.u32()? as i64;
            let payloads = self.tracks[asf_id].payloads.clone();
            for (kind, size) in payloads {
                let mut size = size as usize;
                if size == 0xffff {
                    size = self.reader.u16()? as usize;
                }
                let payload_end = self.reader.position() + size as u64;
                if payload_end > end {
                    break;
                }
                match kind {
                    0x2a => {
                        self.reader.skip(8)?;
                        let first = self.reader.u64()?;
                        let _second = self.reader.u64()?;
                        if first != u64::MAX {
                            self.packet_frag_timestamp = (first as i64) / 10_000;
                        } else {
                            self.packet_frag_timestamp = NO_TIMESTAMP;
                        }
                        self.ts_is_pts = true;
                    }
                    0x54 => {
                        let _num = self.reader.u8()?;
                        let _den = self.reader.u8()?;
                    }
                    _ => {}
                }
                self.reader.seek(payload_end);
            }
            self.reader.seek(end);
            rsize += self.packet_replic_size as u64;
        } else if self.packet_replic_size == 1 {
            self.packet_time_start = self.packet_frag_offset as i64;
            self.packet_frag_offset = 0;
            self.packet_frag_timestamp = self.packet_timestamp as i64;
            self.packet_time_delta = self.reader.u8()? as i64;
            rsize += 1;
        } else if self.packet_replic_size != 0 {
            return Err(invalid("unexpected ASF replicated data size"));
        }
        if self.packet_flags & 0x01 != 0 {
            let (size, used) = self.two_bits(self.packet_segsizetype >> 6, 0)?;
            rsize += used;
            self.packet_frag_size = size;
            if rsize > self.packet_size_left.max(0) as u64 {
                return Err(invalid("invalid ASF fragment size"));
            }
            let available = self.packet_size_left - rsize as i64;
            if self.packet_frag_size as i64 > available {
                if self.packet_frag_size as i64 > available + self.packet_padsize {
                    return Err(invalid("invalid ASF fragment size"));
                }
                let diff = self.packet_frag_size as i64 - available;
                self.packet_size_left += diff;
                self.packet_padsize -= diff;
            }
        } else {
            self.packet_frag_size = (self.packet_size_left - rsize as i64).max(0) as u32;
        }
        if self.packet_replic_size == 1 {
            self.packet_multi_size = self.packet_frag_size as i64;
            if self.packet_multi_size > self.packet_size_left {
                return Err(invalid("invalid ASF subpayload size"));
            }
        }
        self.packet_size_left -= rsize as i64;
        Ok(())
    }

    fn parse_packet(&mut self) -> Result<Step> {
        loop {
            if self.reader.position() >= self.reader.length() {
                return Ok(Step::End);
            }
            if self.packet_size_left < 6
                || (self.packet_segments < 1 && self.packet_time_start == 0)
            {
                let skip = (self.packet_size_left + self.packet_padsize).max(0) as u64;
                let _ = self.reader.skip(skip);
                self.packet_pos = self.reader.position();
                if self.data_object_size != NO_SIZE
                    && self.packet_pos.saturating_sub(self.data_object_offset)
                        >= self.data_object_size
                {
                    return Ok(Step::End);
                }
                return Ok(Step::Need);
            }
            if self.packet_time_start == 0 {
                if self.frame_header().is_err() {
                    self.packet_time_start = 0;
                    self.packet_segments = 0;
                    continue;
                }
                let Some(asf_id) = self.current else {
                    self.packet_time_start = 0;
                    let _ = self.reader.skip(self.packet_frag_size as u64);
                    self.packet_size_left -= self.packet_frag_size as i64;
                    continue;
                };
                if self.tracks[asf_id].skip_to_key && !self.packet_key_frame {
                    self.packet_time_start = 0;
                    let _ = self.reader.skip(self.packet_frag_size as u64);
                    self.packet_size_left -= self.packet_frag_size as i64;
                    continue;
                }
                if self.packet_frag_offset == 0 {
                    self.tracks[asf_id].skip_to_key = false;
                }
            }
            let Some(asf_id) = self.current else {
                return Ok(Step::End);
            };
            if self.tracks[asf_id].frag_offset == 0 && self.packet_frag_offset != 0 {
                let _ = self.reader.skip(self.packet_frag_size as u64);
                self.packet_size_left -= self.packet_frag_size as i64;
                continue;
            }
            if self.packet_replic_size == 1 {
                self.packet_frag_timestamp = self.packet_time_start;
                self.packet_time_start += self.packet_time_delta;
                let Ok(size) = self.reader.u8() else {
                    return Ok(Step::End);
                };
                self.tracks[asf_id].object_size = size as usize;
                self.packet_frag_size = size as u32;
                self.packet_size_left -= 1;
                self.packet_multi_size -= 1;
                if self.packet_multi_size < self.tracks[asf_id].object_size as i64 {
                    self.packet_time_start = 0;
                    if self.packet_multi_size < 0 {
                        // The byte just read belongs to the next payload header (FFmpeg's
                        // avio_skip(pb, -1)); multi_size never drops below -1.
                        let back = self.reader.position().saturating_sub(1);
                        self.reader.seek(back);
                    } else {
                        let _ = self.reader.skip(self.packet_multi_size as u64);
                    }
                    self.packet_size_left -= self.packet_multi_size;
                    continue;
                }
                self.packet_multi_size -= self.tracks[asf_id].object_size as i64;
            }

            let pending_total: usize = self
                .tracks
                .iter()
                .filter_map(|track| track.pending.as_ref().map(|p| p.data.len()))
                .sum();
            let track = &mut self.tracks[asf_id];
            let object_size = track.object_size;
            let need_new = match &track.pending {
                Some(pending) => {
                    pending.data.len() != object_size
                        || track.frag_offset + self.packet_frag_size as usize > pending.data.len()
                }
                None => true,
            };
            if need_new {
                if object_size > MAX_OBJECT as usize {
                    return Err(invalid("ASF media object too large"));
                }
                // Incomplete media objects are kept per stream; cap their total so a corrupt
                // file cannot make the demuxer hold hundreds of megabytes.
                if pending_total.saturating_add(object_size) > 64 * 1024 * 1024 {
                    return Err(invalid("ASF pending packets exceed memory limit"));
                }
                let mut pts = None;
                let mut dts = None;
                if self.packet_frag_timestamp != NO_TIMESTAMP {
                    let time = self.packet_frag_timestamp - self.header.preroll as i64;
                    if self.ts_is_pts {
                        pts = Some(time);
                    } else {
                        dts = Some(time);
                        pts = Some(time);
                    }
                }
                track.frag_offset = 0;
                track.clean = false;
                track.pending = Some(Pending {
                    data: vec![0; object_size],
                    pts,
                    dts,
                    keyframe: self.packet_key_frame,
                    position: self.packet_pos,
                });
            }
            let force_key = self
                .tracks
                .get(asf_id)
                .and_then(|t| t.kind)
                .is_some_and(|kind| kind == StreamKind::Audio);
            if force_key {
                self.packet_key_frame = true;
            }
            if let Some(pending) = self.tracks[asf_id].pending.as_mut()
                && self.packet_key_frame
            {
                pending.keyframe = true;
            }
            let track = &mut self.tracks[asf_id];
            let frag_size = self.packet_frag_size as usize;
            self.packet_size_left -= frag_size as i64;
            if self.packet_size_left < 0 {
                continue;
            }
            let Some(pending) = track.pending.as_mut() else {
                continue;
            };
            if self.packet_frag_offset as usize >= pending.data.len()
                || frag_size > pending.data.len() - self.packet_frag_offset as usize
            {
                continue;
            }
            if self.packet_frag_offset as usize != track.frag_offset && !track.clean {
                pending.data[track.frag_offset..].fill(0);
                track.clean = true;
            }
            let read = match self.reader.take(frag_size) {
                Ok(bytes) => bytes.to_vec(),
                Err(Error::Eof) => {
                    let available = self
                        .reader
                        .length()
                        .saturating_sub(self.reader.position())
                        .min(frag_size as u64) as usize;
                    self.reader.take(available)?.to_vec()
                }
                Err(e) => return Err(e),
            };
            let offset = self.packet_frag_offset as usize;
            let copied = read.len().min(pending.data.len().saturating_sub(offset));
            pending.data[offset..offset + copied].copy_from_slice(&read[..copied]);
            let mut read_len = copied;
            if copied != frag_size {
                if offset + copied == 0 {
                    return Ok(Step::End);
                }
                if track.ds_span > 1 {
                    // Descrambled packets keep their declared size, zero-filled after the
                    // bytes that were actually present.
                    pending.data[offset + copied..].fill(0);
                    read_len = frag_size;
                }
            }
            track.frag_offset += read_len;
            if read_len != frag_size {
                pending.data.truncate(track.frag_offset);
            }
            if track.frag_offset == pending.data.len() {
                let span = track.ds_span;
                let packet_size = track.ds_packet_size;
                let chunk = track.ds_chunk_size;
                track.frag_offset = 0;
                let mut pending = track.pending.take().unwrap();
                if span > 1 {
                    let expected = packet_size as usize * span as usize;
                    if pending.data.len() == expected && chunk > 0 {
                        let mut out = vec![0u8; pending.data.len()];
                        let mut offset = 0;
                        while offset < pending.data.len() {
                            let index = offset / chunk as usize;
                            let row = index / span as usize;
                            let column = index % span as usize;
                            let source = row + column * (packet_size as usize / chunk as usize);
                            let source = source * chunk as usize;
                            if source + chunk as usize > pending.data.len() {
                                break;
                            }
                            out[offset..offset + chunk as usize]
                                .copy_from_slice(&pending.data[source..source + chunk as usize]);
                            offset += chunk as usize;
                        }
                        pending.data = out;
                    }
                }
                self.tracks[asf_id].pending = Some(pending);
                return Ok(Step::Packet);
            }
        }
    }

    fn take_packet(&mut self) -> Option<Packet> {
        let track = self.current?;
        let pending = self.tracks[track].pending.take()?;
        let stream = self.asf_to_stream[track]?;
        Some(Packet {
            stream: stream as u32,
            pts: pending.pts,
            dts: pending.dts,
            duration: None,
            keyframe: pending.keyframe,
            data: pending.data,
        })
    }

    fn build_simple_index(&mut self) {
        if self.index_read || self.data_object_size == NO_SIZE {
            return;
        }
        let start = self.data_object_offset + self.data_object_size;
        if start >= self.reader.length() {
            return;
        }
        self.reader.seek(start);
        while self.reader.position() + 24 <= self.reader.length() {
            let Ok(guid) = self.reader.guid() else {
                return;
            };
            let Ok(size) = self.reader.u64() else {
                return;
            };
            if guid == GUID_SIMPLE_INDEX {
                let _ = self.reader.guid();
                let interval = self.reader.u64().unwrap_or(0);
                let _percentage = self.reader.u32().unwrap_or(0);
                let count = self.reader.u32().unwrap_or(0);
                let mut last = u64::MAX;
                for i in 0..count.min(1_000_000) {
                    let Ok(packet_number) = self.reader.u32() else {
                        break;
                    };
                    if self.reader.u16().is_err() {
                        break;
                    }
                    let position = self
                        .data_offset
                        .saturating_add(self.packet_size.saturating_mul(packet_number as u64));
                    let time = (interval as i64 * i as i64 / 10_000)
                        .saturating_sub(self.header.preroll as i64)
                        .max(0);
                    if position != last {
                        self.index.push(IndexEntry { position, time });
                        last = position;
                    }
                }
                self.index_read = count > 1;
                return;
            }
            if size < 24 || self.reader.position() + size < self.reader.position() {
                return;
            }
            self.reader.seek(self.reader.position() + size - 24);
        }
    }

    /// Builds a keyframe index by reading the file once, for files without a simple index.
    fn scan_index(&mut self) {
        self.reset_packet();
        self.reader.seek(self.data_offset);
        while self.index.len() < 1_000_000 {
            match self.parse_packet() {
                Ok(Step::Packet) => {
                    let position = self
                        .current
                        .and_then(|id| self.tracks[id].pending.as_ref().map(|p| p.position));
                    if let Some(packet) = self.take_packet()
                        && self
                            .streams
                            .get(packet.stream as usize)
                            .is_some_and(|s| s.kind == StreamKind::Video)
                        && packet.keyframe
                        && packet.dts.is_some()
                        && let Some(position) = position
                    {
                        self.index.push(IndexEntry {
                            position,
                            time: packet.dts.unwrap_or(0),
                        });
                    }
                }
                Ok(Step::Need) => {
                    if !self.get_packet().unwrap_or(false) {
                        break;
                    }
                    self.packet_time_start = 0;
                }
                Ok(Step::End) | Err(_) => break,
            }
        }
        self.index_scanned = true;
    }
}

fn bmp_codec(tag: u32) -> Codec {
    let raw = tag.to_le_bytes();
    match &raw.map(|byte| byte.to_ascii_uppercase()) {
        b"WMV1" => Codec::Other("wmv1".into()),
        b"WMV2" => Codec::Other("wmv2".into()),
        b"WMV3" => Codec::Other("wmv3".into()),
        b"WVC1" => Codec::Vc1,
        b"WMVP" => Codec::Other("wmv3image".into()),
        b"MP43" => Codec::Other("msmpeg4v3".into()),
        b"MP42" => Codec::Other("msmpeg4v2".into()),
        b"MPG4" | b"MP41" => Codec::Other("msmpeg4v1".into()),
        b"MP4S" | b"XVID" | b"DIVX" | b"DX50" | b"FMP4" => Codec::Mpeg4Asp,
        b"H264" | b"X264" | b"AVC1" | b"DAVC" | b"VSSH" => Codec::H264,
        b"HEVC" | b"H265" => Codec::Hevc,
        b"MJPG" => Codec::Other("mjpeg".into()),
        b"MSS1" => Codec::Other("mss1".into()),
        b"MSS2" => Codec::Other("mss2".into()),
        b"CVID" => Codec::Other("cinepak".into()),
        b"DVR " => Codec::Mpeg2,
        _ => Codec::Other(String::from_utf8_lossy(&raw).into_owned()),
    }
}

fn wav_codec(tag: u16, bits: u16) -> Codec {
    match tag {
        0x0001 => match bits {
            8 => Codec::Other("pcm_u8".into()),
            16 => Codec::Pcm,
            24 => Codec::Other("pcm_s24le".into()),
            32 => Codec::Other("pcm_s32le".into()),
            64 => Codec::Other("pcm_s64le".into()),
            _ => Codec::Pcm,
        },
        0x0002 => Codec::Other("adpcm_ms".into()),
        0x0003 if bits == 64 => Codec::Other("pcm_f64le".into()),
        0x0003 => Codec::Other("pcm_f32le".into()),
        0x0006 => Codec::Other("pcm_alaw".into()),
        0x0007 => Codec::Other("pcm_mulaw".into()),
        0x000a => Codec::Other("wmavoice".into()),
        0x0011 => Codec::Other("adpcm_ima_wav".into()),
        0x0050 => Codec::Mp2,
        0x0055 => Codec::Mp3,
        0x00ff | 0x1600 | 0x706d | 0x4143 => Codec::Aac,
        0x1602 => Codec::Other("aac_latm".into()),
        0x0160 => Codec::Other("wmav1".into()),
        0x0161 => Codec::Other("wmav2".into()),
        0x0162 => Codec::Other("wmapro".into()),
        0x0163 => Codec::Other("wmalossless".into()),
        0x2000 => Codec::Ac3,
        0x2001 => Codec::Dts,
        other => Codec::Other(format!("wav_{other:04x}")),
    }
}

fn iso639_2(primary: &str) -> Option<&'static str> {
    Some(match primary {
        "en" => "eng",
        "pt" => "por",
        "es" => "spa",
        "fr" => "fra",
        "de" => "deu",
        "it" => "ita",
        "ja" => "jpn",
        "zh" => "zho",
        "ko" => "kor",
        "ru" => "rus",
        "ar" => "ara",
        "nl" => "nld",
        "pl" => "pol",
        "sv" => "swe",
        "no" => "nor",
        "da" => "dan",
        "fi" => "fin",
        "tr" => "tur",
        "cs" => "ces",
        "el" => "ell",
        "he" => "heb",
        "hi" => "hin",
        "hu" => "hun",
        "id" => "ind",
        "ro" => "ron",
        "sk" => "slk",
        "th" => "tha",
        "uk" => "ukr",
        "vi" => "vie",
        "fa" => "fas",
        _ => return None,
    })
}

impl Demuxer for AsfDemuxer {
    fn audio_coding(&self, stream: u32) -> AudioCoding {
        self.audio_coding
            .get(stream as usize)
            .copied()
            .unwrap_or_default()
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

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            let step = match self.parse_packet() {
                Ok(step) => step,
                Err(Error::Eof) => return Ok(None),
                Err(e) => return Err(e),
            };
            match step {
                Step::Packet => {
                    if let Some(packet) = self.take_packet() {
                        return Ok(Some(packet));
                    }
                }
                Step::Need => {
                    match self.get_packet() {
                        Ok(true) => {}
                        Ok(false) | Err(Error::Eof) => return Ok(None),
                        Err(e) => return Err(e),
                    }
                    self.packet_time_start = 0;
                }
                Step::End => return Ok(None),
            }
        }
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let target = to.as_millis().min(i64::MAX as u128) as i64;
        if target == 0 {
            self.reset_packet();
            self.reader.seek(self.data_offset);
            return Ok(());
        }
        if !self.index_scanned {
            self.build_simple_index();
            if !self.index_read {
                self.scan_index();
            }
            self.index_scanned = true;
        }
        if self.index.is_empty() {
            self.reset_packet();
            self.reader.seek(self.data_offset);
            return Ok(());
        }
        self.index.sort_by_key(|entry| entry.time);
        let position = self
            .index
            .iter()
            .rev()
            .find(|entry| entry.time <= target)
            .or_else(|| self.index.first())
            .map_or(self.data_offset, |entry| entry.position);
        self.reset_packet();
        self.reader.seek(position);
        for track in &mut self.tracks {
            if track.kind == Some(StreamKind::Video) {
                track.skip_to_key = true;
            }
        }
        Ok(())
    }
}

/// Picture type and cover of a `WM/Picture` value, whose picture data starts after the
/// NUL-terminated UTF-16 media type and description.
fn wm_picture(value: &[u8]) -> Option<(u8, Attachment)> {
    let kind = *value.first()?;
    let len = u32::from_le_bytes(value.get(1..5)?.try_into().ok()?) as usize;
    let mut at = 5;
    for _ in 0..2 {
        let end = value
            .get(at..)?
            .as_chunks::<2>()
            .0
            .iter()
            .position(|pair| pair == &[0, 0])?;
        at += end * 2 + 2;
    }
    let picture = value.get(at..at.checked_add(len)?)?;
    Some((kind, rpv_core::cover::attachment(picture)?))
}
