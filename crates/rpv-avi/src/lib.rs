//! Native AVI (RIFF) and OpenDML demuxer.
//!
//! AVI stores video and audio in interleaved `##dc` / `##wb` chunks and keeps an optional
//! index (`idx1`, or the OpenDML `indx`/`ix##` pair) for seeking. This demuxer follows the
//! same packet boundaries as FFmpeg's AVI demuxer, including its handling of split PCM
//! packets, `idx1` offsets that are relative to the `movi` list or absolute in the file, and
//! the timestamp it derives from the running frame counter.
//!
//! Packed DivX bitstreams (a P frame and its B frame in one chunk followed by an empty
//! N-VOP) are kept byte-identical by default, because that is what the container contains
//! and what `rpv-pktcmp` compares against the FFmpeg demuxer. [`AviDemuxer::open_unpacked`]
//! additionally splits them the way FFmpeg's `mpeg4_unpack_bframes` bitstream filter does,
//! which is what a decoder without packed-frame support needs.
#![forbid(unsafe_code)]
use rpv_core::{
    container::{Input, invalid},
    *,
};
use std::{collections::VecDeque, path::Path, time::Duration};

mod annexb;
mod audio;
mod codec;
mod mpeg4;

const AVI_HEADERS: [[u8; 4]; 6] = [
    *b"AVI ",
    *b"AVIX",
    [b'A', b'V', b'I', 0x19],
    *b"AMV ",
    *b"ON2 ",
    *b"ON2f",
];
const AVIF_MUSTUSEINDEX: u32 = 0x20;
const AVIIF_KEYFRAME: u32 = 0x10;
const MAX_ENTRIES: usize = 8_000_000;
const MAX_SUPER_DEPTH: usize = 8;
const MAX_OPEN_DML_ENTRIES: u32 = 1 << 20;
const CHUNK_HEADER: u64 = 8;

/// Demuxer switches that do not belong in the `Demuxer` contract.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AviOptions {
    /// Split DivX packed B-frames into the two frames stored in each chunk, emulating
    /// FFmpeg's `mpeg4_unpack_bframes` bitstream filter. Off by default so the packet list
    /// stays identical to the FFmpeg AVI demuxer's.
    pub unpack_packed: bool,
}

#[derive(Clone, Copy, Debug)]
struct IndexEntry {
    /// File offset of the chunk header (`##dc` / `##wb`).
    pos: u64,
    size: u32,
    /// Running counter in the same units as `strh` (`movi` frame/byte counter). For PCM it
    /// is a byte count; packet DTS divides it by `sample_size` when it is emitted.
    timestamp: i64,
    keyframe: bool,
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    start: u64,
    end: u64,
}

#[derive(Clone, Copy, Debug)]
struct Chunk {
    id: [u8; 4],
    size: u32,
    data_at: u64,
}

struct Track {
    ff_index: u32,
    /// Position in `streams`; `usize::MAX` for AVI data streams FFmpeg cannot map.
    stream: usize,
    supported: bool,
    kind: StreamKind,
    codec: Codec,
    time_base: Rational,
    sample_size: u32,
    block_align: u32,
    byte_rate: u32,
    frame_offset: i64,
    initial_offset: i64,
    /// Running counter while OpenDML indexes are being read.
    index_cum: i64,
    /// `strh.dwLength`: frame count for video/audio, byte count for PCM.
    length: u32,
    index: Vec<IndexEntry>,
    /// MPEG-4 VOL/picture state used to reproduce FFmpeg's PTS rules.
    low_delay: bool,
    vol_control: bool,
    pict_type: u8,
    splitter: audio::Splitter,
    /// Pending packed-B-frame bytes for `unpack_packed`.
    packed: Option<Vec<u8>>,
    /// OpenDML/idx1-driven non-interleaved reading state.
    packet_size: u32,
    remaining: u32,
}

struct Cursor {
    segment: usize,
    at: u64,
    /// Resume positions for nested `LIST rec ` chunks.
    stack: Vec<(u64, u64)>,
}

impl Cursor {
    fn new(segments: &[Segment]) -> Self {
        Self {
            segment: 0,
            at: segments.first().map_or(0, |s| s.start),
            stack: Vec::new(),
        }
    }

    fn reset(&mut self, segments: &[Segment], pos: u64) {
        self.stack.clear();
        self.segment = segments
            .iter()
            .position(|s| pos >= s.start && pos < s.end)
            .unwrap_or(0);
        self.at = pos;
    }
}

/// One packet produced by the current chunk, waiting to be handed out.
struct Pending {
    stream: u32,
    data: Vec<u8>,
    pts: Option<i64>,
    dts: Option<i64>,
    duration: Option<i64>,
    keyframe: bool,
}

pub struct AviDemuxer {
    input: Input,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    tracks: Vec<Track>,
    /// Original FFmpeg stream index -> position in `tracks`.
    by_ff_index: Vec<Option<usize>>,
    segments: Vec<Segment>,
    cursor: Cursor,
    queue: VecDeque<Pending>,
    duration: Option<Duration>,
    options: AviOptions,
    /// Remaining bytes of a PCM chunk that FFmpeg splits into 1024-sample packets.
    pcm: Option<PcmState>,
    /// Set after idx1/OpenDML was loaded or a scan index was built.
    indexed: bool,
    /// `idx1` was read but the file had duplicate offsets; FFmpeg switches to NI mode.
    non_interleaved: bool,
    /// The `movi` fourcc position, needed by the idx1 offset heuristic.
    movi_list: u64,
    /// Declared end of the first RIFF chunk; larger than the file length when truncated.
    riff_end: u64,
    /// Positions of idx1 chunks found while walking RIFFs.
    idx1_chunks: Vec<(u64, u64)>,
    truncated: bool,
}

struct PcmState {
    data: Vec<u8>,
    at: usize,
    base: i64,
    sample_size: u32,
    stream: u32,
}

impl AviDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_options(path, AviOptions::default())
    }

    /// Open and additionally unpack DivX packed B-frames as FFmpeg's
    /// `mpeg4_unpack_bframes` filter does. The default [`AviDemuxer::open`] keeps the chunks
    /// exactly as they are in the file.
    pub fn open_unpacked(path: &Path) -> Result<Self> {
        Self::open_with_options(
            path,
            AviOptions {
                unpack_packed: true,
            },
        )
    }

    pub fn open_with_options(path: &Path, options: AviOptions) -> Result<Self> {
        Self::parse(Input::open(path)?, options)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_bytes_with_options(data, AviOptions::default())
    }

    pub fn from_bytes_with_options(data: Vec<u8>, options: AviOptions) -> Result<Self> {
        Self::parse(Input::memory(data), options)
    }

    fn parse(mut input: Input, options: AviOptions) -> Result<Self> {
        if input.len < 12 {
            return Err(invalid("truncated RIFF header"));
        }
        let head = input.read(0, 12)?;
        if &head[0..4] != b"RIFF" {
            return Err(invalid("not a RIFF file"));
        }
        if !AVI_HEADERS.iter().any(|h| h == &head[8..12]) {
            return Err(invalid("not an AVI RIFF type"));
        }
        let riff_size = le32(&head, 4) as u64;
        let riff_end = 8 + riff_size;
        let truncated = input.len < riff_end;
        let mut this = Self {
            input,
            streams: Vec::new(),
            attachments: Vec::new(),
            tracks: Vec::new(),
            by_ff_index: Vec::new(),
            segments: Vec::new(),
            cursor: Cursor {
                segment: 0,
                at: 0,
                stack: Vec::new(),
            },
            queue: VecDeque::new(),
            duration: None,
            options,
            pcm: None,
            indexed: false,
            non_interleaved: false,
            movi_list: 0,
            riff_end,
            idx1_chunks: Vec::new(),
            truncated,
        };
        this.read_layout()?;
        if this.streams.is_empty() {
            return Err(invalid("AVI has no playable stream"));
        }
        this.cursor = Cursor::new(&this.segments);
        this.finish_index()?;
        this.detect_non_interleaved();
        this.lift_extradata();
        this.compute_duration();
        Ok(this)
    }

    /// Walk every top-level RIFF, parse the first `hdrl`, remember every `movi` segment and
    /// collect the position of `idx1` chunks.
    fn read_layout(&mut self) -> Result<()> {
        let len = self.input.len;
        let mut pos = 0u64;
        let mut first = true;
        let mut idx1 = Vec::new();
        while pos + CHUNK_HEADER <= len {
            let header = self.input.read(pos, CHUNK_HEADER)?;
            let id = [header[0], header[1], header[2], header[3]];
            let size = le32(&header, 4) as u64;
            let data = pos + CHUNK_HEADER;
            if &id == b"RIFF" {
                if size < 4 {
                    break;
                }
                let kind = self.input.read(data, 4)?;
                if !AVI_HEADERS.iter().any(|h| h == &kind[..]) {
                    break;
                }
                let riff_end = data + size;
                self.read_riff(data + 4, riff_end, first)?;
                first = false;
                pos = riff_end + (size & 1);
            } else if &id == b"idx1" {
                idx1.push((data, size));
                pos = data + size + (size & 1);
            } else {
                pos = data + size + (size & 1);
            }
        }
        if self.segments.is_empty() {
            return Err(invalid("AVI has no movi list"));
        }
        idx1.extend(self.idx1_chunks.iter().copied());
        // Parse idx1 only after all tracks exist and the first movi is known.
        if !self.indexed {
            for (at, size) in idx1 {
                if self.parse_idx1(at, size).is_ok() {
                    self.indexed = true;
                    break;
                }
            }
        }
        Ok(())
    }

    fn read_riff(&mut self, mut at: u64, end: u64, first: bool) -> Result<()> {
        while at + CHUNK_HEADER <= end {
            let Ok(header) = self.input.read(at, CHUNK_HEADER) else {
                break;
            };
            let id = [header[0], header[1], header[2], header[3]];
            let size = le32(&header, 4) as u64;
            let data = at + CHUNK_HEADER;
            let next = data + size + (size & 1);
            if &id == b"LIST" && size >= 4 {
                let kind = self.input.read(data, 4)?;
                if &kind == b"hdrl" && first {
                    self.parse_hdrl(data + 4, (data + size).min(end))?;
                } else if &kind == b"movi" {
                    let segment = Segment {
                        start: data + 4,
                        end: data + size,
                    };
                    if self.segments.is_empty() {
                        self.movi_list = data;
                    }
                    self.segments.push(segment);
                }
            } else if &id == b"idx1" {
                self.idx1_chunks.push((data, size));
            } else if &id == b"indx" {
                self.parse_stray_super_index(data, size)?;
            }
            at = next;
        }
        Ok(())
    }

    fn parse_hdrl(&mut self, mut at: u64, end: u64) -> Result<()> {
        let mut frame_period = 0u32;
        while at + CHUNK_HEADER <= end {
            let Ok(header) = self.input.read(at, CHUNK_HEADER) else {
                break;
            };
            let id = [header[0], header[1], header[2], header[3]];
            let size = le32(&header, 4) as u64;
            let data = at + CHUNK_HEADER;
            match &id {
                b"avih" if size >= 40 => {
                    let body = self.input.read(data, size.min(56))?;
                    frame_period = le32(&body, 0);
                    let flags = le32(&body, 12);
                    if flags & AVIF_MUSTUSEINDEX != 0 {
                        self.non_interleaved = true;
                    }
                }
                b"dmlh" if size >= 4 => {
                    let body = self.input.read(data, 4)?;
                    let _total_frames = le32(&body, 0);
                }
                b"LIST" if size >= 4 => {
                    let kind = self.input.read(data, 4)?;
                    if &kind == b"strl" {
                        self.parse_strl(data + 4, (data + size).min(end), frame_period)?;
                    }
                }
                _ => {}
            }
            at = data + size + (size & 1);
        }
        Ok(())
    }

    fn parse_strl(&mut self, mut at: u64, end: u64, frame_period: u32) -> Result<()> {
        let mut pending = None;
        while at + CHUNK_HEADER <= end {
            let Ok(header) = self.input.read(at, CHUNK_HEADER) else {
                break;
            };
            let id = [header[0], header[1], header[2], header[3]];
            let size = le32(&header, 4) as u64;
            let data = at + CHUNK_HEADER;
            match &id {
                b"strh" if size >= 48 => {
                    let fcc = self.input.read(data, 4)?;
                    if &fcc == b"pads" {
                        pending = None;
                    } else {
                        pending = Some(self.parse_strh(data, size, frame_period)?);
                    }
                }
                b"strf" => {
                    if let Some(track) = pending
                        && self.tracks[track].supported
                    {
                        self.parse_strf(track, data, size)?;
                    }
                }
                b"strn" => {
                    if let Some(track) = pending
                        && self.tracks[track].supported
                    {
                        let text = self.input.read(data, size.min(1 << 20))?;
                        self.streams[self.tracks[track].stream].title = Some(
                            String::from_utf8_lossy(&text)
                                .trim_end_matches('\0')
                                .to_owned(),
                        );
                    }
                }
                b"indx" => {
                    if let Some(track) = pending {
                        let _ = self.parse_super_index(track, data, size, 0);
                    }
                }
                _ => {}
            }
            at = data + size + (size & 1);
        }
        Ok(())
    }

    fn parse_strh(&mut self, data: u64, size: u64, frame_period: u32) -> Result<usize> {
        let body = self.input.read(data, size.min(56))?;
        let fcc_type = [body[0], body[1], body[2], body[3]];
        let handler = [body[4], body[5], body[6], body[7]];
        let (kind, supported) = match &fcc_type {
            b"vids" => (StreamKind::Video, true),
            b"auds" => (StreamKind::Audio, true),
            b"txts" => (StreamKind::Subtitle, true),
            _ => (StreamKind::Subtitle, false),
        };
        let mut scale = le32(&body, 20);
        let mut rate = le32(&body, 24);
        if scale == 0 || rate == 0 {
            if frame_period != 0 {
                rate = 1_000_000;
                scale = frame_period;
            } else {
                rate = 25;
                scale = 1;
            }
        }
        let start = le32(&body, 28);
        let length = le32(&body, 32);
        let mut sample_size = le32(&body, 44) as i32;
        if sample_size < 0 {
            sample_size = 0;
        }
        let sample_size = if kind == StreamKind::Video {
            0
        } else {
            sample_size as u32
        };
        let time_base = rational(scale, rate);
        let ff_index = self.tracks.len() as u32;
        let stream = if supported {
            let stream = self.streams.len();
            self.streams.push(StreamInfo {
                index: ff_index,
                kind,
                codec: Codec::Other("none".into()),
                time_base,
                language: None,
                title: None,
                default: false,
                forced: false,
                extradata: Vec::new(),
                width: 0,
                height: 0,
                sample_rate: 0,
                channels: 0,
            });
            stream
        } else {
            usize::MAX
        };
        let initial_offset = start as i64 * i64::from(sample_size.max(1));
        let track = Track {
            ff_index,
            stream,
            supported,
            kind,
            codec: Codec::Other("none".into()),
            time_base,
            sample_size,
            block_align: 0,
            byte_rate: 0,
            frame_offset: initial_offset,
            initial_offset,
            index_cum: initial_offset,
            length,
            index: Vec::new(),
            low_delay: true,
            vol_control: false,
            pict_type: 1,
            splitter: audio::Splitter::default(),
            packed: None,
            packet_size: 0,
            remaining: 0,
        };
        self.tracks.push(track);
        self.by_ff_index.push(Some(self.tracks.len() - 1));
        let track_index = self.tracks.len() - 1;
        // Keep the raw handler available through the codec tag on `strf`; for streams whose
        // `strh.fccHandler` is the only tag (rare), map it now.
        if supported && kind == StreamKind::Video {
            self.tracks[track_index].codec = codec::video(handler);
            self.streams[stream].codec = self.tracks[track_index].codec.clone();
        }
        Ok(track_index)
    }

    fn parse_strf(&mut self, track: usize, data: u64, size: u64) -> Result<()> {
        if size == 0 || !self.tracks[track].supported {
            return Ok(());
        }
        let body = self.input.read(data, size.min(1 << 30))?;
        let stream = self.tracks[track].stream;
        match self.tracks[track].kind {
            StreamKind::Video => self.parse_bitmap_header(track, &body),
            StreamKind::Audio => self.parse_wave_header(track, &body),
            StreamKind::Subtitle => {
                if body.len() >= 40 {
                    self.parse_bitmap_header(track, &body);
                }
            }
        }
        self.streams[stream].codec = self.tracks[track].codec.clone();
        if self.tracks[track].codec == Codec::Mpeg4Asp
            && let Some((control, low_delay)) =
                mpeg4::vol_low_delay(&self.streams[stream].extradata)
        {
            self.tracks[track].vol_control = control;
            self.tracks[track].low_delay = low_delay;
        }
        Ok(())
    }

    fn parse_bitmap_header(&mut self, track: usize, body: &[u8]) {
        if body.len() < 40 {
            return;
        }
        let width = le32(body, 4) as i32;
        let height = le32(body, 8) as i32;
        let bits = le16(body, 14);
        let tag = [body[16], body[17], body[18], body[19]];
        let stream = self.tracks[track].stream;
        let mut codec = codec::video(tag);
        let mut kind = StreamKind::Video;
        if &tag == b"DXSB" || &tag == b"DXSA" {
            codec = Codec::Other("xsub".into());
            kind = StreamKind::Subtitle;
        }
        self.tracks[track].codec = codec.clone();
        self.tracks[track].kind = kind;
        self.streams[stream].kind = kind;
        self.streams[stream].width = width.max(0) as u32;
        self.streams[stream].height = height.unsigned_abs();
        let header_size = le32(body, 0);
        let extra_len = if header_size == body.len() as u32 - 1 && header_size & 1 == 1 {
            header_size.saturating_sub(40) as usize
        } else {
            body.len().saturating_sub(40)
        };
        let mut extradata = if extra_len <= body.len().saturating_sub(40) {
            body[40..40 + extra_len].to_vec()
        } else {
            Vec::new()
        };
        // FFmpeg appends a marker so the raw decoder knows the bitmap is bottom-up.
        if tag == [0, 0, 0, 0] && self.streams[stream].height > 0 {
            extradata.extend_from_slice(b"BottomUp");
        }
        let _ = bits;
        self.streams[stream].extradata = extradata;
    }

    fn parse_wave_header(&mut self, track: usize, body: &[u8]) {
        if body.len() < 14 {
            return;
        }
        let id = le16(body, 0);
        let channels = le16(body, 2);
        let sample_rate = le32(body, 4);
        let block_align = le16(body, 12) as u32;
        let byte_rate = le32(body, 8);
        let bits = if body.len() >= 16 { le16(body, 14) } else { 8 };
        let mut extradata = Vec::new();
        let mut codec = codec::audio(id, bits);
        if body.len() >= 18 {
            let cb = (le16(body, 16) as usize).min(body.len() - 18);
            if id == 0xfffe && cb >= 22 {
                let sub = &body[18 + 6..18 + 22];
                let mut guid = [0u8; 16];
                guid.copy_from_slice(sub);
                if let Some(c) = codec::guid(&guid) {
                    codec = c;
                } else {
                    let tag = le16(&guid, 0);
                    codec = codec::audio(tag, bits);
                }
                let extra_at = 18 + 22;
                extradata = body[extra_at..18 + cb].to_vec();
            } else if cb > 0 {
                extradata = body[18..18 + cb].to_vec();
            }
        }
        let stream = self.tracks[track].stream;
        self.tracks[track].codec = codec.clone();
        self.tracks[track].block_align = block_align;
        self.tracks[track].byte_rate = byte_rate;
        // Several AVI muxers copy the codec frame size into dwSampleSize. FFmpeg
        // recognises the common MP3/AAC values and treats them as frame durations, not as
        // raw PCM sample sizes.
        let sample_size = self.tracks[track].sample_size;
        let frame_sized = matches!(
            (&codec, block_align, sample_size),
            (Codec::Mp3, 1152, 1152)
                | (Codec::Mp2, 1152, 1152)
                | (Codec::Aac, 1024, 1024)
                | (Codec::Aac, 4096, 4096)
        );
        if frame_sized {
            self.tracks[track].sample_size = 0;
            self.tracks[track].block_align = 0;
        } else if (matches!(codec, Codec::Aac | Codec::Flac | Codec::Mp2)
            || matches!(&codec, Codec::Other(name) if name == "ftr"))
            && block_align <= 4
            && block_align != 0
        {
            self.tracks[track].block_align = 0;
        }
        if self.tracks[track].sample_size != 0
            && block_align != 0
            && self.tracks[track].sample_size != block_align
        {
            // FFmpeg trusts the WAVE block alignment over a contradictory `dwSampleSize`.
            self.tracks[track].sample_size = block_align;
        }
        self.streams[stream].codec = codec;
        self.streams[stream].sample_rate = sample_rate;
        self.streams[stream].channels = channels;
        self.streams[stream].extradata = extradata;
    }

    fn parse_stray_super_index(&mut self, _data: u64, _size: u64) -> Result<()> {
        Ok(())
    }

    fn parse_super_index(
        &mut self,
        track: usize,
        data: u64,
        size: u64,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_SUPER_DEPTH {
            return Err(invalid("too deeply nested OpenDML index"));
        }
        let header = self.input.read(data, size.min(24))?;
        if header.len() < 24 {
            return Err(invalid("short OpenDML index header"));
        }
        let longs = le16(&header, 0);
        let sub_type = header[2];
        let index_type = header[3];
        let entries = le32(&header, 4);
        let chunk_id = [header[8], header[9], header[10], header[11]];
        let base = le64(&header, 12);
        if sub_type != 0 || index_type > 1 || entries > MAX_OPEN_DML_ENTRIES {
            return Err(invalid("unsupported OpenDML index"));
        }
        let (ff_index, stream_id) = decimal_stream(&chunk_id);
        if ff_index == 100
            || self.by_ff_index.get(ff_index as usize).copied().flatten() != Some(track)
        {
            return Err(invalid("OpenDML index for another stream"));
        }
        let _ = stream_id;
        if index_type == 1 && longs != 2 {
            return Err(invalid("OpenDML chunk index width"));
        }
        let entry_size: u64 = if index_type == 0 { 16 } else { 8 };
        let table = self
            .input
            .read(data + 24, entries as u64 * entry_size)
            .map_err(|_| invalid("truncated OpenDML index"))?;
        let file_size = self.input.len;
        if index_type == 0 {
            for i in 0..entries as usize {
                let at = i * 16;
                let offset = le64(&table, at);
                if offset >= file_size {
                    continue;
                }
                // The pointed-at `ix##` chunk has an 8-byte header; the standard index
                // header starts after it.
                if let Ok(inner) = self.input.read(offset, 8) {
                    if &inner[0..2] != b"ix" {
                        continue;
                    }
                    let inner_size = le32(&inner, 4) as u64;
                    let _ = self.parse_super_index(track, offset + 8, inner_size, depth + 1);
                }
            }
        } else {
            // `base` is the file offset of the first chunk's payload, so the header sits 8
            // bytes before that.
            let base = if base >= file_size {
                if (base >> 32) == (base & 0xffff_ffff) && (base & 0xffff_ffff) < file_size {
                    base & 0xffff_ffff
                } else {
                    return Err(invalid("invalid OpenDML base offset"));
                }
            } else {
                base
            };
            let track = &mut self.tracks[track];
            let mut cum = track.index_cum;
            let mut duplicate = false;
            let mut last_pos = None;
            for i in 0..entries as usize {
                let at = i * 8;
                let raw = le32(&table, at);
                let len = le32(&table, at + 4);
                let pos = i64::from(raw) + base as i64 - 8;
                let key = (len & 0x8000_0000) == 0;
                let len = len & 0x7fff_ffff;
                let pos = if pos < 0 { 0 } else { pos as u64 };
                if last_pos == Some(pos) || raw == 0 {
                    duplicate = true;
                }
                last_pos = Some(pos);
                let duration = get_duration(track, len);
                if len != 0 && track.index.len() < MAX_ENTRIES {
                    track.index.push(IndexEntry {
                        pos,
                        size: len,
                        timestamp: cum,
                        keyframe: key,
                    });
                }
                cum += duration;
            }
            track.index_cum = cum;
            if duplicate {
                self.non_interleaved = true;
            }
            self.indexed = true;
        }
        Ok(())
    }

    fn first_packet_pos(&mut self) -> Option<u64> {
        let segment = self.segments.first()?;
        let mut at = segment.start;
        while at + CHUNK_HEADER <= segment.end {
            let header = self.input.read(at, CHUNK_HEADER).ok()?;
            let id = [header[0], header[1], header[2], header[3]];
            let size = le32(&header, 4) as u64;
            let data = at + CHUNK_HEADER;
            if is_skippable(&id) {
                at = data + size + (size & 1);
                continue;
            }
            if &id == b"LIST" {
                at = data + 4;
                continue;
            }
            let (n, _) = decimal_stream(&id);
            if (n as usize) < self.by_ff_index.len() {
                return Some(at);
            }
            at = data + size + (size & 1);
        }
        None
    }

    fn parse_idx1(&mut self, data: u64, size: u64) -> Result<()> {
        if size < 16 {
            return Err(invalid("empty idx1"));
        }
        let entries = (size / 16) as usize;
        if entries > MAX_ENTRIES {
            return Err(invalid("idx1 too large"));
        }
        let table = self.input.read(data, entries as u64 * 16)?;
        let first_packet_pos = self
            .first_packet_pos()
            .ok_or_else(|| invalid("no first packet"))?;
        let mut first_packet = true;
        let mut data_offset: i64 = 0;
        let mut last_pos: i64 = -1;
        let mut last_idx: i64 = -1;
        let mut anykey = false;
        let mut cum: Vec<i64> = self
            .tracks
            .iter()
            .map(|track| track.initial_offset)
            .collect();
        for i in 0..entries {
            let at = i * 16;
            let tag = [table[at], table[at + 1], table[at + 2], table[at + 3]];
            let flags = le32(&table, at + 4);
            let mut pos = le32(&table, at + 8) as i64;
            let len = le32(&table, at + 12);
            let (ff_index, _) = decimal_stream(&tag);
            if ff_index as usize >= self.by_ff_index.len() {
                continue;
            }
            let Some(track_index) = self.by_ff_index[ff_index as usize] else {
                continue;
            };
            if (tag[2] == b'p' || tag[2] == b'P') && (tag[3] == b'c' || tag[3] == b'C') {
                continue;
            }
            if first_packet {
                if self.movi_list + 4 != pos as u64 || pos + 500 > first_packet_pos as i64 {
                    data_offset = first_packet_pos as i64 - pos;
                }
                first_packet = false;
            }
            pos += data_offset;
            let track = &mut self.tracks[track_index];
            if last_pos == pos {
                self.non_interleaved = true;
            }
            if last_idx != pos && len != 0 && pos >= 0 {
                track.index.push(IndexEntry {
                    pos: pos as u64,
                    size: len,
                    timestamp: cum[track_index],
                    keyframe: flags & AVIIF_KEYFRAME != 0,
                });
                last_idx = pos;
            }
            cum[track_index] += get_duration(track, len);
            last_pos = pos;
            anykey |= flags & AVIIF_KEYFRAME != 0;
        }
        if !anykey {
            for track in &mut self.tracks {
                if let Some(first) = track.index.first_mut() {
                    first.keyframe = true;
                }
            }
        }
        Ok(())
    }

    /// FFmpeg's `extract_extradata` bitstream filter turns the leading MPEG-4 headers of
    /// the first packet (visual object sequence, VOL, user data) into codec extradata
    /// before the stream is exposed. AVI stores none in `strf`, so reproduce that lift here.
    fn lift_extradata(&mut self) {
        let candidates: Vec<(usize, u32)> = self
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| {
                track.supported
                    && matches!(track.codec, Codec::Mpeg4Asp | Codec::H264 | Codec::Hevc)
                    && self.streams[track.stream].extradata.is_empty()
            })
            .map(|(i, track)| (i, track.ff_index))
            .collect();
        for (track_index, ff_index) in candidates {
            let first = self.tracks[track_index]
                .index
                .first()
                .map(|entry| (entry.pos + CHUNK_HEADER, entry.size));
            let first = first.or_else(|| self.first_media_chunk(ff_index));
            let Some((at, size)) = first else {
                continue;
            };
            let want = u64::from(size).min(1 << 20);
            let Ok(data) = self.input.read(at, want) else {
                continue;
            };
            let codec = self.tracks[track_index].codec.clone();
            if codec == Codec::Mpeg4Asp {
                if let Some(end) = mpeg4::extradata_len(&data) {
                    self.streams[self.tracks[track_index].stream].extradata = data[..end].to_vec();
                    if let Some((control, low_delay)) = mpeg4::vol_low_delay(&data[..end]) {
                        self.tracks[track_index].vol_control = control;
                        self.tracks[track_index].low_delay = low_delay;
                    }
                }
            } else if let Some(extra) = annexb::extradata(&codec, &data) {
                self.streams[self.tracks[track_index].stream].extradata = extra;
            }
        }
    }

    fn first_media_chunk(&mut self, ff_index: u32) -> Option<(u64, u32)> {
        let mut cursor = Cursor::new(&self.segments);
        while let Ok(Some(chunk)) = self.next_from(&mut cursor) {
            let (n, _) = decimal_stream(&chunk.id);
            if n == ff_index && chunk.size > 0 {
                return Some((chunk.data_at, chunk.size));
            }
        }
        None
    }

    fn finish_index(&mut self) -> Result<()> {
        for track in &mut self.tracks {
            track.index.sort_by_key(|entry| entry.timestamp);
        }
        Ok(())
    }

    fn compute_duration(&mut self) {
        let mut best = 0f64;
        for track in &self.tracks {
            if !track.supported || track.sample_size != 0 {
                continue;
            }
            let mut length = track.length;
            if length == 0
                && !self.truncated
                && let Some(last) = track.index.last()
            {
                length = last.timestamp.max(0) as u32 + 1;
            }
            let length = if self.truncated && length > 0 && self.riff_end > 0 {
                // FFmpeg scales the declared frame count by the bytes actually present.
                rescale(
                    i64::from(length),
                    self.input.len as i64,
                    self.riff_end as i64,
                    1,
                    1,
                )
                .max(0) as u32
            } else {
                length
            };
            let seconds =
                f64::from(length) * track.time_base.num as f64 / track.time_base.den.max(1) as f64;
            if seconds > best {
                best = seconds;
            }
        }
        if best == 0.0 {
            // Audio-only files without a frame count: FFmpeg estimates the duration from
            // the byte rate, and so do we.
            for track in &self.tracks {
                if track.byte_rate > 0 {
                    let seconds = self.input.len as f64 / f64::from(track.byte_rate);
                    if seconds > best {
                        best = seconds;
                    }
                }
            }
        }
        if best > 0.0 && best.is_finite() {
            self.duration = Some(Duration::from_secs_f64(best));
        }
    }

    fn chunk(&mut self) -> Result<Option<Chunk>> {
        loop {
            if let Some(&(resume, end)) = self.cursor.stack.last() {
                if self.cursor.at >= end {
                    self.cursor.stack.pop();
                    self.cursor.at = resume;
                    continue;
                }
            } else {
                let Some(segment) = self.segments.get(self.cursor.segment) else {
                    return Ok(None);
                };
                if self.cursor.at < segment.start {
                    self.cursor.at = segment.start;
                }
                if self.cursor.at + CHUNK_HEADER > segment.end {
                    self.cursor.segment += 1;
                    if let Some(next) = self.segments.get(self.cursor.segment) {
                        self.cursor.at = next.start;
                    }
                    continue;
                }
            }
            let bound = self.cursor.stack.last().map_or_else(
                || self.segments.get(self.cursor.segment).map_or(0, |s| s.end),
                |&(_, end)| end,
            );
            if self.cursor.at + CHUNK_HEADER > bound {
                self.cursor.at = bound;
                continue;
            }
            let Some(header) = self.input.read(self.cursor.at, CHUNK_HEADER).ok() else {
                self.cursor.at = bound;
                continue;
            };
            let id = [header[0], header[1], header[2], header[3]];
            let size = le32(&header, 4) as u64;
            let data = self.cursor.at + CHUNK_HEADER;
            let next = data + size + (size & 1);
            if &id == b"LIST" {
                if size >= 4
                    && let Ok(kind) = self.input.read(data, 4)
                    && &kind == b"rec "
                {
                    self.cursor.stack.push((next, bound));
                    self.cursor.at = data + 4;
                    continue;
                }
                self.cursor.at = next.min(bound);
                continue;
            }
            if is_skippable(&id) {
                self.cursor.at = next.min(bound);
                continue;
            }
            self.cursor.at = next;
            return Ok(Some(Chunk {
                id,
                size: size as u32,
                data_at: data,
            }));
        }
    }

    fn process(&mut self, chunk: Chunk) -> Result<()> {
        let (ff_index, _) = decimal_stream(&chunk.id);
        let suffix = [chunk.id[2], chunk.id[3]];
        let Some(mut track_index) = self.by_ff_index.get(ff_index as usize).copied().flatten()
        else {
            return Ok(());
        };
        if !self.tracks[track_index].supported {
            return Ok(());
        }
        let want = match suffix {
            [b'd', b'c'] | [b'd', b'b'] => Some(StreamKind::Video),
            [b'w', b'b'] => Some(StreamKind::Audio),
            [b't', b'x'] | [b's', b'b'] => Some(StreamKind::Subtitle),
            _ => None,
        };
        if let Some(want) = want {
            if self.tracks[track_index].kind != want {
                if let Some(alt) = self.tracks.iter().position(|track| track.kind == want) {
                    track_index = alt;
                } else {
                    return Ok(());
                }
            }
        } else {
            // Palette changes and unknown chunk ids are not packets.
            return Ok(());
        }
        let available = self.input.len.saturating_sub(chunk.data_at);
        let size = u64::from(chunk.size).min(available);
        let size = size.min(u64::from(u32::MAX)) as u32;
        let (base, duration, sample_size) = {
            let track = &self.tracks[track_index];
            (
                track.frame_offset / i64::from(track.sample_size.max(1)),
                get_duration(track, size),
                track.sample_size,
            )
        };
        self.tracks[track_index].frame_offset += duration;
        if size == 0 {
            return Ok(());
        }
        let keyframe = self.keyframe_at(track_index, chunk.data_at - CHUNK_HEADER);
        if self.tracks[track_index].kind == StreamKind::Audio && sample_size > 0 {
            let data = self
                .input
                .read(chunk.data_at, u64::from(size))
                .map_err(|_| invalid("truncated PCM chunk"))?;
            self.pcm = Some(PcmState {
                data,
                at: 0,
                base,
                sample_size,
                stream: self.tracks[track_index].ff_index,
            });
            return Ok(());
        }
        let data = self
            .input
            .read(chunk.data_at, u64::from(size))
            .map_err(|_| invalid("truncated media chunk"))?;
        self.emit(track_index, data, base, duration, keyframe, false)
    }

    /// Emit one chunk's payload. `raw_entry` is true when the bytes came from an index
    /// entry in non-interleaved mode and must not be split a second time.
    fn emit(
        &mut self,
        track_index: usize,
        data: Vec<u8>,
        base: i64,
        duration: i64,
        keyframe: bool,
        raw_entry: bool,
    ) -> Result<()> {
        if !self.tracks[track_index].supported {
            return Ok(());
        }
        let stream = self.tracks[track_index].ff_index;
        match self.tracks[track_index].kind {
            StreamKind::Video => {
                let info = mpeg4::inspect(&self.tracks[track_index].codec, &data);
                // Without an index FFmpeg's AVI demuxer still classifies an MPEG-4 frame
                // by its VOP header, so B frames are not keyframes.
                let keyframe = if self.tracks[track_index].index.is_empty()
                    && self.tracks[track_index].codec == Codec::Mpeg4Asp
                {
                    info.pict_type.is_none_or(|pict| pict == 1)
                } else {
                    keyframe
                };
                if let Some(pict) = info.pict_type {
                    self.tracks[track_index].pict_type = pict;
                }
                if let Some(low_delay) = info.low_delay {
                    self.tracks[track_index].low_delay = low_delay;
                    self.tracks[track_index].vol_control = info.vol_control;
                }
                let pts = self.video_pts(track_index, base);
                let data = if self.options.unpack_packed
                    && self.tracks[track_index].codec == Codec::Mpeg4Asp
                {
                    unpack(track_index, &mut self.tracks, data)
                } else {
                    data
                };
                self.queue.push_back(Pending {
                    stream,
                    data,
                    pts,
                    dts: Some(base),
                    duration: Some(1),
                    keyframe,
                });
            }
            StreamKind::Audio => {
                let sample_size = self.tracks[track_index].sample_size;
                if raw_entry && sample_size > 0 {
                    self.queue.push_back(Pending {
                        stream,
                        data,
                        pts: Some(base),
                        dts: Some(base),
                        duration: Some(duration.max(1)),
                        keyframe: true,
                    });
                    return Ok(());
                }
                let info = &self.streams[self.tracks[track_index].stream];
                let frames = self.tracks[track_index].splitter.push(&data, base, info);
                let active = self.tracks[track_index].splitter.active();
                if frames.is_empty() {
                    if !active {
                        // Codecs without a parser are handed to the decoder as one packet.
                        self.queue.push_back(Pending {
                            stream,
                            data,
                            pts: Some(base),
                            dts: Some(base),
                            duration: Some(duration.max(1)),
                            keyframe: true,
                        });
                    }
                } else {
                    for frame in frames {
                        self.queue.push_back(Pending {
                            stream,
                            data: frame.data,
                            pts: Some(frame.dts),
                            dts: Some(frame.dts),
                            duration: Some(frame.duration),
                            keyframe: true,
                        });
                    }
                }
            }
            StreamKind::Subtitle => {
                self.queue.push_back(Pending {
                    stream,
                    data,
                    pts: Some(base),
                    dts: Some(base),
                    duration: Some(1),
                    keyframe: true,
                });
            }
        }
        Ok(())
    }

    fn detect_non_interleaved(&mut self) {
        if self.non_interleaved {
            return;
        }
        let mut last_start: i64 = 0;
        let mut first_end: i64 = i64::MAX;
        let mut any = false;
        for track in &self.tracks {
            let Some(first) = track.index.first() else {
                continue;
            };
            let Some(last) = track.index.last() else {
                continue;
            };
            any = true;
            last_start = last_start.max(first.pos as i64);
            first_end = first_end.min(last.pos as i64);
        }
        if any && last_start > first_end {
            self.non_interleaved = true;
        }
        if self.non_interleaved {
            clean_index(&mut self.tracks);
        }
    }

    /// FFmpeg's `ni_prepare_read`: the next packet is the one whose next index timestamp
    /// is smallest, read straight from the index position instead of walking chunks.
    fn read_non_interleaved(&mut self) -> Result<bool> {
        let mut best: Option<(usize, i64, i64)> = None; // track, common timestamp, frame offset
        for (i, track) in self.tracks.iter().enumerate() {
            if track.index.is_empty() {
                continue;
            }
            let last_ts = track.index.last().map_or(0, |entry| entry.timestamp);
            if track.remaining == 0 && track.frame_offset > last_ts {
                continue;
            }
            let common = rescale(
                track.frame_offset,
                track.time_base.num,
                track.time_base.den * i64::from(track.sample_size.max(1)),
                1,
                1_000_000,
            );
            if best.is_none_or(|(_, best_ts, _)| common < best_ts) {
                best = Some((i, common, track.frame_offset));
            }
        }
        let Some((track_index, _, _)) = best else {
            return Ok(false);
        };
        let (last_ts, remaining, _packet_size, unit, time_base) = {
            let track = &self.tracks[track_index];
            (
                track.index.last().map_or(0, |entry| entry.timestamp),
                track.remaining,
                track.packet_size,
                i64::from(track.sample_size.max(1)),
                track.time_base,
            )
        };
        let ts = self.tracks[track_index].frame_offset;
        let Some(entry_index) = self.ni_entry(track_index, ts, remaining == 0) else {
            self.tracks[track_index].frame_offset = last_ts + 1;
            return Ok(true);
        };
        let (pos, entry_ts, entry_size, keyframe) = {
            let entry = self.tracks[track_index].index[entry_index];
            (entry.pos, entry.timestamp, entry.size, entry.keyframe)
        };
        if remaining == 0 {
            self.tracks[track_index].frame_offset = entry_ts;
            self.tracks[track_index].packet_size = entry_size;
            self.tracks[track_index].remaining = entry_size;
        }
        let packet_size = self.tracks[track_index].packet_size;
        let remaining = self.tracks[track_index].remaining;
        let consumed = packet_size.saturating_sub(remaining);
        let data_at = pos + CHUNK_HEADER + u64::from(consumed);
        let sample_size = self.tracks[track_index].sample_size;
        let want = if sample_size <= 1 {
            u64::from(remaining)
        } else if sample_size < 32 {
            (1024 * sample_size).min(remaining) as u64
        } else {
            u64::from(sample_size).min(u64::from(remaining))
        };
        let available = self.input.len.saturating_sub(data_at);
        let read_len = want.min(available);
        if read_len == 0 {
            self.tracks[track_index].frame_offset = last_ts + 1;
            return Ok(true);
        }
        let data = self.input.read(data_at, read_len)?;
        let base = self.tracks[track_index].frame_offset / unit;
        let duration = get_duration(&self.tracks[track_index], read_len as u32);
        self.tracks[track_index].frame_offset += duration;
        self.tracks[track_index].remaining = remaining.saturating_sub(read_len as u32);
        if self.tracks[track_index].remaining == 0 {
            self.tracks[track_index].packet_size = 0;
        }
        let _ = time_base;
        self.emit(track_index, data, base, duration, keyframe, sample_size > 0)?;
        Ok(true)
    }

    fn ni_entry(&self, track_index: usize, target: i64, backward: bool) -> Option<usize> {
        let entries = &self.tracks[track_index].index;
        if entries.is_empty() {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = entries.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if entries[mid].timestamp <= target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            // Without BACKWARD the search lands on the first entry when the target is
            // before it; with BACKWARD there is no usable entry.
            return if backward { None } else { Some(0) };
        }
        Some(lo - 1)
    }

    fn video_pts(&self, track_index: usize, dts: i64) -> Option<i64> {
        let track = &self.tracks[track_index];
        match track.codec {
            Codec::H264 | Codec::Hevc => None,
            Codec::Mpeg4Asp | Codec::Mpeg1 | Codec::Mpeg2 => {
                if track.low_delay || track.pict_type == 3 {
                    Some(dts)
                } else {
                    None
                }
            }
            _ => Some(dts),
        }
    }

    fn keyframe_at(&self, track_index: usize, pos: u64) -> bool {
        let track = &self.tracks[track_index];
        if track.index.is_empty() {
            return true;
        }
        match track.index.binary_search_by_key(&pos, |entry| entry.pos) {
            Ok(i) => track.index[i].keyframe,
            Err(_) => true,
        }
    }

    fn flush_audio(&mut self) -> bool {
        let mut queued = false;
        for track_index in 0..self.tracks.len() {
            if let Some(frame) = self.tracks[track_index].splitter.flush() {
                let stream = self.tracks[track_index].ff_index;
                self.queue.push_back(Pending {
                    stream,
                    data: frame.data,
                    pts: Some(frame.dts),
                    dts: Some(frame.dts),
                    duration: Some(frame.duration),
                    keyframe: true,
                });
                queued = true;
            }
        }
        queued
    }

    fn read_pcm(&mut self) -> Option<Pending> {
        let pcm = self.pcm.as_mut()?;
        if pcm.at >= pcm.data.len() {
            self.pcm = None;
            return None;
        }
        let stream = pcm.stream;
        let sample_size = pcm.sample_size as usize;
        let packet_size = if sample_size <= 1 {
            pcm.data.len()
        } else if sample_size < 32 {
            1024 * sample_size
        } else {
            sample_size
        };
        let end = (pcm.at + packet_size).min(pcm.data.len());
        let chunk = pcm.data[pcm.at..end].to_vec();
        let samples = (chunk.len() / sample_size.max(1)) as i64;
        let dts = pcm.base + (pcm.at / sample_size) as i64;
        pcm.at = end;
        if pcm.at >= pcm.data.len() {
            self.pcm = None;
        }
        Some(Pending {
            stream,
            data: chunk,
            pts: Some(dts),
            dts: Some(dts),
            duration: Some(samples),
            keyframe: true,
        })
    }

    fn build_scan_index(&mut self) {
        if self.indexed {
            return;
        }
        let mut cursor = Cursor::new(&self.segments);
        let mut cum: Vec<i64> = self.tracks.iter().map(|t| t.initial_offset).collect();
        while let Ok(Some(chunk)) = self.next_from(&mut cursor) {
            let (ff_index, _) = decimal_stream(&chunk.id);
            let Some(track_index) = self.by_ff_index.get(ff_index as usize).copied().flatten()
            else {
                continue;
            };
            let mut keyframe = true;
            if self.tracks[track_index].codec == Codec::Mpeg4Asp {
                let want = u64::from(chunk.size).min(64);
                if let Ok(data) = self.input.read(chunk.data_at, want)
                    && let Some(pict) = mpeg4::inspect(&Codec::Mpeg4Asp, &data).pict_type
                {
                    keyframe = pict == 1;
                }
            }
            let track = &mut self.tracks[track_index];
            let duration = get_duration(track, chunk.size);
            if chunk.size != 0 && track.index.len() < MAX_ENTRIES {
                track.index.push(IndexEntry {
                    pos: chunk.data_at - CHUNK_HEADER,
                    size: chunk.size,
                    timestamp: cum[track_index],
                    keyframe,
                });
            }
            cum[track_index] += duration;
        }
        self.indexed = true;
    }

    /// Same chunk walk as `chunk`, but over an independent cursor (used by the scan index).
    fn next_from(&mut self, cursor: &mut Cursor) -> Result<Option<Chunk>> {
        loop {
            if let Some(&(resume, end)) = cursor.stack.last()
                && cursor.at >= end
            {
                cursor.stack.pop();
                cursor.at = resume;
                continue;
            }
            let Some(segment) = self.segments.get(cursor.segment) else {
                return Ok(None);
            };
            if cursor.at < segment.start {
                cursor.at = segment.start;
            }
            if cursor.at + CHUNK_HEADER > segment.end {
                cursor.segment += 1;
                if let Some(next) = self.segments.get(cursor.segment) {
                    cursor.at = next.start;
                }
                continue;
            }
            let header = self.input.read(cursor.at, CHUNK_HEADER)?;
            let id = [header[0], header[1], header[2], header[3]];
            let size = le32(&header, 4) as u64;
            let data = cursor.at + CHUNK_HEADER;
            let next = data + size + (size & 1);
            if &id == b"LIST" {
                if size >= 4 {
                    let kind = self.input.read(data, 4)?;
                    if &kind == b"rec " {
                        cursor.stack.push((next, segment.end));
                        cursor.at = data + 4;
                        continue;
                    }
                }
                cursor.at = next.min(segment.end);
                continue;
            }
            if is_skippable(&id) {
                cursor.at = next.min(segment.end);
                continue;
            }
            cursor.at = next;
            return Ok(Some(Chunk {
                id,
                size: size as u32,
                data_at: data,
            }));
        }
    }

    fn seek_entry(&self, track_index: usize, target: i64, keyframes: bool) -> Option<usize> {
        let entries = &self.tracks[track_index].index;
        if entries.is_empty() {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = entries.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if entries[mid].timestamp <= target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if !keyframes {
            return Some(lo.saturating_sub(1));
        }
        let mut i = lo;
        while i > 0 {
            i -= 1;
            if entries[i].keyframe {
                return Some(i);
            }
        }
        // Before the first keyframe there is nothing decodable; start at the first one.
        entries.iter().position(|entry| entry.keyframe)
    }
}

impl Demuxer for AviDemuxer {
    fn audio_coding(&self, stream: u32) -> AudioCoding {
        self.tracks
            .iter()
            .find(|track| track.ff_index == stream && track.kind == StreamKind::Audio)
            .map(|track| AudioCoding {
                block_align: track.block_align,
                bit_rate: u64::from(track.byte_rate) * 8,
            })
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
            if let Some(pending) = self.queue.pop_front() {
                return Ok(Some(Packet {
                    stream: pending.stream,
                    pts: pending.pts,
                    dts: pending.dts,
                    duration: pending.duration,
                    keyframe: pending.keyframe,
                    data: pending.data,
                }));
            }
            if self.non_interleaved {
                if !self.read_non_interleaved()? {
                    if self.flush_audio() {
                        continue;
                    }
                    return Ok(None);
                }
                continue;
            }
            if self.pcm.is_some() {
                if let Some(pending) = self.read_pcm() {
                    return Ok(Some(Packet {
                        stream: pending.stream,
                        pts: pending.pts,
                        dts: pending.dts,
                        duration: pending.duration,
                        keyframe: pending.keyframe,
                        data: pending.data,
                    }));
                }
                continue;
            }
            let Some(chunk) = self.chunk()? else {
                if self.flush_audio() {
                    continue;
                }
                return Ok(None);
            };
            self.process(chunk)?;
        }
    }

    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        self.build_scan_index();
        if self.non_interleaved {
            return self.seek_non_interleaved(to, mode);
        }
        let micros = to.as_micros().min(i64::MAX as u128) as i64;
        let mut positions: Vec<(usize, u64)> = Vec::new();
        for (i, track) in self.tracks.iter().enumerate() {
            if track.index.is_empty() {
                continue;
            }
            let target = rescale(
                micros,
                1,
                1_000_000,
                track.time_base.num,
                track.time_base.den,
            ) * i64::from(track.sample_size.max(1));
            let keyframes = track.kind == StreamKind::Video || matches!(mode, SeekMode::Keyframe);
            if let Some(entry) = self.seek_entry(i, target, keyframes) {
                let pos = track.index[entry].pos;
                positions.push((i, pos));
            }
        }
        if positions.is_empty() {
            return Ok(());
        }
        let pos_min = positions.iter().map(|&(_, pos)| pos).min().unwrap_or(0);
        for (i, _) in positions {
            let (target, unit, offset) = {
                let track = &self.tracks[i];
                (
                    rescale(
                        micros,
                        1,
                        1_000_000,
                        track.time_base.num,
                        track.time_base.den,
                    ) * i64::from(track.sample_size.max(1)),
                    i64::from(track.sample_size.max(1)),
                    self.seek_entry(
                        i,
                        rescale(
                            micros,
                            1,
                            1_000_000,
                            track.time_base.num,
                            track.time_base.den,
                        ) * i64::from(track.sample_size.max(1)),
                        track.kind == StreamKind::Video || matches!(mode, SeekMode::Keyframe),
                    )
                    .map(|entry| track.index[entry].timestamp),
                )
            };
            let track = &mut self.tracks[i];
            if let Some(timestamp) = offset {
                track.frame_offset = timestamp;
            }
            let _ = (target, unit);
            track.splitter = audio::Splitter::default();
            track.packed = None;
        }
        self.queue.clear();
        self.pcm = None;
        self.cursor = Cursor {
            segment: 0,
            at: 0,
            stack: Vec::new(),
        };
        self.cursor.reset(&self.segments, pos_min);
        Ok(())
    }
}

impl AviDemuxer {
    fn seek_non_interleaved(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        let micros = to.as_micros().min(i64::MAX as u128) as i64;
        for track in &mut self.tracks {
            if track.index.is_empty() {
                continue;
            }
            let target = rescale(
                micros,
                1,
                1_000_000,
                track.time_base.num,
                track.time_base.den,
            ) * i64::from(track.sample_size.max(1));
            let mut lo = 0usize;
            let mut hi = track.index.len();
            while lo < hi {
                let mid = (lo + hi) / 2;
                if track.index[mid].timestamp <= target {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let mut entry = lo.saturating_sub(1);
            if track.kind == StreamKind::Video || matches!(mode, SeekMode::Keyframe) {
                while entry > 0 && !track.index[entry].keyframe {
                    entry -= 1;
                }
            }
            track.frame_offset = track.index[entry].timestamp;
            track.remaining = 0;
            track.packet_size = 0;
            track.splitter = audio::Splitter::default();
            track.packed = None;
        }
        self.queue.clear();
        self.pcm = None;
        Ok(())
    }
}

/// FFmpeg's `clean_index`: a non-interleaved stream with a single index entry and a
/// nonzero sample size is split into 1024-byte sub-entries inside that chunk.
fn clean_index(tracks: &mut [Track]) {
    for track in tracks {
        if track.index.len() != 1 || track.sample_size == 0 {
            continue;
        }
        let entry = track.index[0];
        let mut max = track.sample_size;
        while max < 1024 {
            max += max;
        }
        if max == 0 || usize::try_from(entry.size.div_ceil(max)).map_or(true, |n| n > MAX_ENTRIES) {
            continue;
        }
        let mut split = Vec::new();
        let mut j = 0u32;
        while j < entry.size {
            split.push(IndexEntry {
                pos: entry.pos + u64::from(j),
                size: max.min(entry.size - j),
                timestamp: entry.timestamp + i64::from(j),
                keyframe: true,
            });
            j += max;
        }
        track.index = split;
    }
}

fn unpack(track_index: usize, tracks: &mut [Track], mut data: Vec<u8>) -> Vec<u8> {
    const MAX_NVOP: usize = 19;
    let scan = mpeg4::scan(&data);
    let mut saved = tracks[track_index].packed.take();
    let mut consumed_saved = false;
    if let Some(pos2) = scan.second_vop {
        // The second VOP belongs to the next packet slot; an older pending B frame
        // is discarded exactly like the FFmpeg filter does.
        saved = Some(data[pos2..].to_vec());
        data.truncate(pos2);
    } else if scan.vops <= 1 {
        if let Some(b_frame) = saved.take() {
            let old = std::mem::replace(&mut data, b_frame);
            consumed_saved = true;
            if old.len() > MAX_NVOP {
                tracks[track_index].packed = Some(old);
            }
        } else if let Some(pos) = scan.packed_marker
            && pos < data.len()
        {
            data[pos] = 0;
        }
    }
    if !consumed_saved {
        tracks[track_index].packed = saved;
    }
    data
}

fn is_skippable(id: &[u8; 4]) -> bool {
    id == b"JUNK"
        || id == b"idx1"
        || id == b"indx"
        || id == b"RIFF"
        || (id[0] == b'i' && id[1] == b'x' && id[2].is_ascii_digit() && id[3].is_ascii_digit())
}

fn decimal_stream(id: &[u8; 4]) -> (u32, bool) {
    if id[0].is_ascii_digit() && id[1].is_ascii_digit() {
        (u32::from(id[0] - b'0') * 10 + u32::from(id[1] - b'0'), true)
    } else {
        (100, false)
    }
}

fn get_duration(track: &Track, len: u32) -> i64 {
    if track.sample_size != 0 {
        i64::from(len)
    } else if track.block_align != 0 {
        (i64::from(len) + i64::from(track.block_align) - 1) / i64::from(track.block_align)
    } else {
        1
    }
}

fn rational(scale: u32, rate: u32) -> Rational {
    let g = gcd(scale as u64, rate as u64).max(1) as u32;
    Rational {
        num: i64::from((scale / g).max(1)),
        den: i64::from((rate / g).max(1)),
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

pub(crate) fn rescale(value: i64, from_num: i64, from_den: i64, to_num: i64, to_den: i64) -> i64 {
    let num = i128::from(value) * i128::from(from_num) * i128::from(to_den);
    let den = i128::from(from_den) * i128::from(to_num);
    if den == 0 {
        return 0;
    }
    let rounded = if num >= 0 {
        (num + den / 2) / den
    } else {
        (num - den / 2) / den
    };
    rounded.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

pub(crate) fn rescale_down(
    value: i64,
    from_num: i64,
    from_den: i64,
    to_num: i64,
    to_den: i64,
) -> i64 {
    let num = i128::from(value) * i128::from(from_num) * i128::from(to_den);
    let den = i128::from(from_den) * i128::from(to_num);
    if den == 0 {
        return 0;
    }
    (num.div_euclid(den)).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

fn le16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn le32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn le64(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([
        data[at],
        data[at + 1],
        data[at + 2],
        data[at + 3],
        data[at + 4],
        data[at + 5],
        data[at + 6],
        data[at + 7],
    ])
}

#[cfg(test)]
mod tests;
