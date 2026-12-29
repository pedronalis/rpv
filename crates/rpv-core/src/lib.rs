#![deny(unsafe_code)]

pub mod best_effort;
pub mod clock;
pub mod cover;
pub mod hdr;
pub mod md5;
pub mod pool;
pub mod simd;
pub mod video_metadata;
pub use rpv_image::restore::level::{Codec as QuantizerCodec, Quantizer};
pub use video_metadata::{BlockQpMap, ScanMode, VideoMetadata};
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Invalid(String),
    Unsupported(String),
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    Vp9,
    Vp8,
    Mpeg2,
    Mpeg1,
    Mpeg4Asp,
    Vc1,
    Theora,
    ProRes,
    Aac,
    Ac3,
    Eac3,
    Dts,
    TrueHd,
    Flac,
    Opus,
    Vorbis,
    Mp2,
    Mp3,
    Alac,
    Pcm,
    Ass,
    Srt,
    MovText,
    Pgs,
    VobSub,
    WebVtt,
    DvbSub,
    Other(String),
}

#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub index: u32,
    pub kind: StreamKind,
    pub codec: Codec,
    pub time_base: Rational,
    pub language: Option<String>,
    pub title: Option<String>,
    pub default: bool,
    pub forced: bool,
    pub extradata: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u16,
}

/// A named point on the presentation timeline, on the same clock as the packets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chapter {
    pub start: std::time::Duration,
    pub end: Option<std::time::Duration>,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub data: std::sync::Arc<[u8]>,
}

#[derive(Clone, Debug)]
pub struct Packet {
    pub stream: u32,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub duration: Option<i64>,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

/// Container-side audio trimming: samples to drop at the head, and the exclusive sample index
/// where output should stop when the container states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioTrim {
    pub start: u64,
    pub end: Option<u64>,
}

#[derive(Clone, Copy)]
pub enum SeekMode {
    Keyframe,
    Exact,
}

/// Canonical parameters of a packet that continues a selected logical track.
pub struct PacketStreamInfo<'a> {
    /// Stable identity of this link/serial, including when parameters are unchanged.
    pub epoch: u64,
    pub info: &'a StreamInfo,
    /// Only the first coded packet of the link; false after a seek into its middle.
    pub at_start: bool,
}

/// Container parameters required by block-coded audio decoders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioCoding {
    pub block_align: u32,
    pub bit_rate: u64,
    /// Coded bits per sample when the container states it, else zero.
    pub bits_per_sample: u32,
}

pub trait Demuxer: Send {
    fn streams(&self) -> &[StreamInfo];
    fn attachments(&self) -> &[Attachment];
    /// Chapters in start order, on the packets' own clock (including `start_time`). Formats
    /// without chapters return none.
    fn chapters(&self) -> &[Chapter] {
        &[]
    }
    /// Length of the presentation, counted from `start_time`.
    fn duration(&self) -> Option<std::time::Duration>;
    fn read_packet(&mut self) -> Result<Option<Packet>>;
    /// `to` is on the packets' own clock, so it includes `start_time`, as in FFmpeg.
    fn seek(&mut self, to: std::time::Duration, mode: SeekMode) -> Result<()>;
    /// Timestamp of the first audio or video sample when the container's clock does not
    /// start at zero (FFmpeg's `start_time`): Blu-ray M2TS at 600 s, broadcast captures,
    /// Matroska cut from a longer recording. Packets keep these timestamps; the player
    /// subtracts this value once so its own clock starts at zero.
    fn start_time(&self) -> Option<std::time::Duration> {
        None
    }
    /// Whether this file has sequential stream segments with independent codec state.
    fn has_stream_segments(&self) -> bool {
        false
    }
    /// Parameters for the last returned packet if it continues `selected` across links.
    /// None means ordinary stream-index selection, not a new track to auto-select.
    fn packet_stream_info(&self, _selected: u32) -> Option<PacketStreamInfo<'_>> {
        None
    }
    /// Raw color/HDR declarations of this track, separate from decoded pictures.
    fn video_metadata(&self, _stream: u32) -> Option<video_metadata::FrameMetadata> {
        None
    }
    /// Picture shape (width:height) the container declares for a video stream whose
    /// pixels are not square (Matroska DisplayWidth:DisplayHeight).
    fn display_shape(&self, _stream: u32) -> Option<[u32; 2]> {
        None
    }
    /// Clockwise display rotation in degrees (0, 90, 180, or 270) declared by the container
    /// (for example, MP4 `tkhd` transformation matrix).
    fn rotation_degrees(&self, _stream: u32) -> u16 {
        0
    }
    /// Block alignment and coded bitrate; absent when the codec carries them itself.
    fn audio_coding(&self, _stream: u32) -> AudioCoding {
        AudioCoding::default()
    }
    /// Priming trim declared by the container for an audio stream (edit list, `iTunSMPB`).
    fn audio_trim(&self, _stream: u32) -> Option<AudioTrim> {
        None
    }
    /// Exclusive end of a continuous audio edit, in the stream's presentation time base.
    /// Unlike sample-count trim, this limit remains valid after seeking or an empty edit.
    fn audio_presentation_end(&self, _stream: u32) -> Option<i64> {
        None
    }
    /// `DiscardPadding` of the packet returned by the last `read_packet` call, in nanoseconds.
    fn packet_discard_padding(&self) -> Option<u64> {
        None
    }
    /// Encoded picture of a video stream that is cover art (an attached picture), not a
    /// playable track. A player never selects such a stream as the main video.
    fn attached_picture(&self, _stream: u32) -> Option<&[u8]> {
        None
    }
    /// Speaker mask (WAVE_FORMAT_EXTENSIBLE bits) the container states for an audio stream
    /// whose codec carries none.
    fn audio_channel_mask(&self, _stream: u32) -> Option<u64> {
        None
    }
    /// Dolby Vision profile (`dv_profile` in `dvcC`/`dvvC`/`dvwC` or Matroska
    /// `BlockAdditionMapping`), when declared by the container for this video stream.
    fn dolby_vision_profile(&self, _stream: u32) -> Option<u8> {
        None
    }
    /// `BlockAdditions` payload for `BlockAddID == id` on the packet returned by the last
    /// `read_packet` call (used by Matroska WebVTT cue settings/identifiers).
    fn packet_block_addition(&self, _id: u64) -> Option<&[u8]> {
        None
    }
    /// True when `stream` uses WebM WebVTT packet framing (`D_WEBVTT/*`) rather than
    /// Matroska (`S_TEXT/WEBVTT`).
    fn is_webm_subtitle(&self, _stream: u32) -> bool {
        false
    }
    /// Byte offset where the next unread cluster or block begins, when the container
    /// supports byte-bounded pre-seek subtitle recovery.
    fn stream_byte_position(&self) -> Option<u64> {
        None
    }
    /// Nominal picture duration declared by the container header (e.g. Matroska `DefaultDuration`),
    /// avoiding a second file open just to inspect frame step.
    fn default_frame_duration(&self, _stream: u32) -> Option<std::time::Duration> {
        None
    }
    /// Container-clock times of the keyframes `seek` anchors on, ascending, read only from the
    /// index already in memory (Matroska Cues, MP4 sync samples); `None` when there is none.
    fn keyframe_times(&self) -> Option<Vec<std::time::Duration>> {
        None
    }
    /// Re-checks the underlying file size for growing recordings; returns `Ok(true)` when new
    /// bytes became available past the previous EOF boundary.
    fn refresh_growing(&mut self) -> Result<bool> {
        Ok(false)
    }
    /// Flushes any streaming tail buffers (e.g. TS PES state) once EOF is confirmed final.
    fn finalize_eof(&mut self) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub enum PixelFormat {
    Yuv420p,
    Yuv420p10,
    Yuv420p12,
    Yuv422p,
    Yuv422p10,
    Yuv422p12,
    Yuv440p,
    Yuv440p10,
    Yuv440p12,
    Yuv444p,
    Yuv444p10,
    Yuv444p12,
    Gbrp10,
    Gbrp12,
    Nv12,
    P010,
}

#[derive(Clone, Copy, Debug)]
pub struct ColorInfo {
    pub matrix: u8,
    pub primaries: u8,
    pub transfer: u8,
    pub full_range: bool,
}

pub struct Plane {
    pub stride: usize,
    pub data: Vec<u8>,
}

pub struct VideoFrameParts {
    pub pts: i64,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color: ColorInfo,
    pub planes: Vec<Plane>,
}

/// Process-unique decoded-picture token. Repeated presentation must keep the
/// token; PTS, pool image handles and file-local indices are insufficient keys.
pub fn next_picture_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .expect("picture identity exhausted")
}
pub struct VideoFrame {
    identity: u64,
    metadata: Box<VideoMetadata>,
    block_qp: Option<std::sync::Arc<BlockQpMap>>,
    pub pts: i64,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color: ColorInfo,
    pub planes: Vec<Plane>,
}
impl VideoFrame {
    pub fn identity(&self) -> u64 {
        self.identity
    }
    pub fn new(parts: VideoFrameParts) -> Self {
        Self {
            identity: next_picture_id(),
            metadata: Box::new(VideoMetadata::legacy(parts.color, parts.format.bit_depth())),
            block_qp: None,
            pts: parts.pts,
            width: parts.width,
            height: parts.height,
            format: parts.format,
            color: parts.color,
            planes: parts.planes,
        }
    }
    pub fn metadata(&self) -> VideoMetadata {
        *self.metadata
    }
    pub fn block_qp(&self) -> Option<&std::sync::Arc<BlockQpMap>> {
        self.block_qp.as_ref()
    }
    pub fn set_block_qp(&mut self, map: Option<std::sync::Arc<BlockQpMap>>) {
        self.block_qp = map;
    }
    pub fn with_metadata(mut self, metadata: VideoMetadata) -> Self {
        self.metadata = Box::new(metadata);
        self
    }
    pub fn set_container_metadata(&mut self, container: Option<video_metadata::FrameMetadata>) {
        self.metadata.container = container;
    }
    pub fn set_cleanup_codec(&mut self, codec: Option<video_metadata::CleanupCodec>) {
        self.metadata.cleanup_codec = codec;
    }
    pub fn set_display_shape(&mut self, shape: Option<[u32; 2]>) {
        self.metadata.display_shape = shape;
    }
    pub fn set_rotation(&mut self, degrees: u16) {
        self.metadata.rotation = degrees;
    }
    pub fn set_scan_mode(&mut self, mode: ScanMode) {
        self.metadata.scan_mode = mode;
    }
    pub fn scan_mode(&self) -> ScanMode {
        self.metadata.scan_mode
    }
}

pub struct AudioFrame {
    pub pts: i64,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

pub trait VideoDecoder: Send {
    fn send(&mut self, pkt: &Packet) -> Result<()>;
    fn receive(&mut self) -> Result<Option<VideoFrame>>;
    fn flush(&mut self);
}

pub trait AudioDecoder: Send {
    fn send(&mut self, pkt: &Packet) -> Result<()>;
    fn receive(&mut self) -> Result<Option<AudioFrame>>;
    fn flush(&mut self);
    /// The speaker mask the stream itself states (WAVE_FORMAT_EXTENSIBLE bits), if any.
    fn channel_mask(&self) -> Option<u64> {
        None
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Invalid(e) => write!(f, "invalid: {e}"),
            Self::Unsupported(e) => write!(f, "unsupported: {e}"),
            Self::Eof => f.write_str("end of file"),
        }
    }
}
impl std::error::Error for Error {}
pub mod bits;
pub mod container;
