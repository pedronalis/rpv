use crate::playback_audio::Decoder as AudioDecoder;
use rpv_core::*;
use rpv_vkvideo::{DeviceContext, GpuFrame, VkDecoder};
use std::{
    collections::VecDeque,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

#[path = "playback_video.rs"]
mod video;
use video::Video;
#[path = "playback_buffered.rs"]
mod buffered;
pub use buffered::{Jump, Playback};

/// The container format of `path` (for example "Matroska"), when the player recognizes it.
pub fn container_name(path: &Path) -> Option<&'static str> {
    crate::playback_source::container(path)
}

pub enum Frame {
    Cpu(VideoFrame),
    Gpu(GpuFrame),
}
impl Frame {
    pub fn identity(&self) -> u64 {
        match self {
            Self::Cpu(f) => f.identity(),
            Self::Gpu(f) => f.identity(),
        }
    }
    pub fn metadata(&self) -> VideoMetadata {
        match self {
            Self::Cpu(f) => f.metadata(),
            Self::Gpu(f) => f.metadata(),
        }
    }
    pub fn block_qp(&self) -> Option<&std::sync::Arc<rpv_core::BlockQpMap>> {
        match self {
            Self::Cpu(f) => f.block_qp(),
            Self::Gpu(_) => None,
        }
    }
    pub fn set_container_metadata(
        &mut self,
        metadata: Option<rpv_core::video_metadata::FrameMetadata>,
    ) {
        match self {
            Self::Cpu(f) => f.set_container_metadata(metadata),
            Self::Gpu(f) => f.set_container_metadata(metadata),
        }
    }
    fn set_cleanup_codec(&mut self, codec: Option<video_metadata::CleanupCodec>) {
        match self {
            Self::Cpu(f) => f.set_cleanup_codec(codec),
            Self::Gpu(f) => f.set_cleanup_codec(codec),
        }
    }

    pub fn set_display_shape(&mut self, shape: Option<[u32; 2]>) {
        match self {
            Self::Cpu(f) => f.set_display_shape(shape),
            Self::Gpu(f) => f.set_display_shape(shape),
        }
    }
    /// Shape the picture is drawn at (see [`crate::display_shape`]).
    pub fn display_shape(&self) -> Option<[u32; 2]> {
        self.metadata().display_shape
    }
    pub fn set_rotation(&mut self, degrees: u16) {
        match self {
            Self::Cpu(f) => f.set_rotation(degrees),
            Self::Gpu(f) => f.set_rotation(degrees),
        }
    }
    /// Clockwise display rotation in degrees (`0`, `90`, `180`, or `270`).
    pub fn rotation_degrees(&self) -> u16 {
        self.metadata().rotation
    }
    pub fn set_scan_mode(&mut self, mode: ScanMode) {
        match self {
            Self::Cpu(f) => f.set_scan_mode(mode),
            Self::Gpu(f) => f.set_scan_mode(mode),
        }
    }
    /// Declared scan order / field dominance when signaled by the decoder.
    pub fn scan_mode(&self) -> ScanMode {
        self.metadata().scan_mode
    }
    pub fn pts(&self) -> i64 {
        match self {
            Self::Cpu(f) => f.pts,
            Self::Gpu(f) => f.pts,
        }
    }
    pub fn width(&self) -> u32 {
        match self {
            Self::Cpu(f) => f.width,
            Self::Gpu(f) => f.width,
        }
    }
    pub fn height(&self) -> u32 {
        match self {
            Self::Cpu(f) => f.height,
            Self::Gpu(f) => f.height,
        }
    }
}

/// The length of the file at `path`, read from its container without decoding.
/// For Matroska files starting at 0, uses the lightweight open that skips font attachments.
pub fn duration_of(path: &Path) -> Option<f64> {
    if crate::cadence::is_mkv(path)
        && let Ok(mkv) = rpv_mkv::MkvDemuxer::open_subtitle_only(path)
        && mkv.start_time().is_none()
        && let Some(d) = mkv.duration()
    {
        return Some(d.as_secs_f64());
    }
    let source = crate::playback_source::open(path).ok()?;
    crate::playback_source::rebase(source.demux)
        .duration()
        .map(|d| d.as_secs_f64())
}
/// The start screen's picture of `path` where it was left, at `at` seconds, for a file
/// watched before the player kept one: [`crate::controls::PICTURE`] RGB rows.
pub fn picture_at(path: &Path, at: f64) -> Option<Vec<u8>> {
    let frame = video::picture_at(path, at)?;
    let sample = sampler(&frame)?;
    // Cut the card from the picture as it is seen: stretch the columns to the declared shape.
    let visible = [frame.width, frame.height];
    let [width, height] = crate::display_shape::seen_size(visible, frame.metadata().display_shape);
    if width == visible[0] {
        return Some(crate::controls::picture_from(width, height, sample));
    }
    Some(crate::controls::picture_from(width, height, |x, y| {
        let column = (u64::from(x) * u64::from(visible[0]) / u64::from(width)) as u32;
        sample(column.min(visible[0] - 1), y)
    }))
}

/// Reads the RGB color of a decoded picture's pixel: the picture's matrix and range, its
/// transfer as is (an HDR picture comes out dim, which a card's thumbnail tolerates).
fn sampler(frame: &VideoFrame) -> Option<impl Fn(u32, u32) -> [u8; 3] + '_> {
    use PixelFormat::*;
    // Bits, chroma subsampling (x, y shifts) and whether chroma is interleaved (NV12, P010).
    let (bits, shift, interleaved) = match frame.format {
        Yuv420p => (8, (1, 1), false),
        Yuv422p => (8, (1, 0), false),
        Yuv440p => (8, (0, 1), false),
        Yuv444p => (8, (0, 0), false),
        Yuv420p10 => (10, (1, 1), false),
        Yuv422p10 => (10, (1, 0), false),
        Yuv440p10 => (10, (0, 1), false),
        Yuv444p10 | Gbrp10 => (10, (0, 0), false),
        Yuv420p12 => (12, (1, 1), false),
        Yuv422p12 => (12, (1, 0), false),
        Yuv440p12 => (12, (0, 1), false),
        Yuv444p12 | Gbrp12 => (12, (0, 0), false),
        Nv12 => (8, (1, 1), true),
        P010 => (16, (1, 1), true),
    };
    let planes = &frame.planes;
    if planes.len() < if interleaved { 2 } else { 3 } {
        return None;
    }
    let wide = bits > 8;
    let read = move |plane: usize, x: usize, y: usize| -> f32 {
        let p = &planes[plane];
        let at = y * p.stride + if wide { x * 2 } else { x };
        let v = if wide {
            u16::from_le_bytes([
                p.data.get(at).copied().unwrap_or(0),
                p.data.get(at + 1).copied().unwrap_or(0),
            ])
        } else {
            u16::from(p.data.get(at).copied().unwrap_or(0))
        };
        v as f32 / ((1u32 << bits) - 1) as f32
    };
    let gbr = matches!(frame.format, Gbrp10 | Gbrp12);
    let full = frame.color.full_range;
    // Kr and Kb of the picture's matrix; unspecified follows the picture's height.
    let (kr, kb) = match frame.color.matrix {
        1 => (0.2126, 0.0722),
        5 | 6 => (0.299, 0.114),
        9 | 10 => (0.2627, 0.0593),
        _ if frame.height >= 720 => (0.2126, 0.0722),
        _ => (0.299, 0.114),
    };
    Some(move |x: u32, y: u32| -> [u8; 3] {
        let (x, y) = (x as usize, y as usize);
        let (cx, cy) = (x >> shift.0, y >> shift.1);
        let rgb = if gbr {
            [read(2, x, y), read(0, x, y), read(1, x, y)]
        } else {
            let luma = read(0, x, y);
            let (cb, cr) = if interleaved {
                (read(1, cx * 2, cy), read(1, cx * 2 + 1, cy))
            } else {
                (read(1, cx, cy), read(2, cx, cy))
            };
            let (luma, cb, cr) = if full {
                (luma, cb - 0.5, cr - 0.5)
            } else {
                (
                    (luma - 16.0 / 255.0) * 255.0 / 219.0,
                    (cb - 128.0 / 255.0) * 255.0 / 224.0,
                    (cr - 128.0 / 255.0) * 255.0 / 224.0,
                )
            };
            let r = luma + 2.0 * (1.0 - kr) * cr;
            let b = luma + 2.0 * (1.0 - kb) * cb;
            let g = (luma - kr * r - kb * b) / (1.0 - kr - kb);
            [r, g, b]
        };
        rgb.map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
    })
}

fn set_pts(frame: &mut Frame, pts: i64) {
    match frame {
        Frame::Cpu(f) => f.pts = pts,
        Frame::Gpu(f) => f.pts = pts,
    }
}
pub fn seconds(pts: i64, tb: Rational) -> f64 {
    pts as f64 * tb.num as f64 / tb.den as f64
}

/// The picture an audio-only file shows for its whole length, like mpv: its cover, decoded
/// once, or a plain black frame.
struct Still {
    width: u32,
    height: u32,
    format: PixelFormat,
    color: ColorInfo,
    metadata: VideoMetadata,
    planes: Vec<(usize, Vec<u8>)>,
    has_cover: bool,
}
impl Still {
    /// Longest side of a decoded cover; larger pictures are scaled down once.
    const MAX_SIDE: u32 = 4096;
    fn of(demux: &dyn Demuxer) -> Self {
        let picture = demux
            .streams()
            .iter()
            .filter(|s| s.kind == StreamKind::Video)
            .find_map(|s| demux.attached_picture(s.index))
            .or_else(|| rpv_core::cover::choose(demux.attachments()).map(|a| a.data.as_ref()));
        // Native JPEG/PNG first; the bridge only for other formats or what the native
        // decoder declines (arithmetic coding, 12-bit JPEG, ...).
        let decoded = picture.map(|data| {
            rpv_still::picture(data, Self::MAX_SIDE).or_else(|native| {
                crate::ffmpeg::decode_picture(data, Self::MAX_SIDE)
                    .map_err(|bridge| Error::Invalid(format!("{native}; bridge: {bridge}")))
            })
        });
        match decoded {
            Some(Ok(frame)) => {
                eprintln!("rpv: cover {}x{}", frame.width, frame.height);
                Self {
                    width: frame.width,
                    height: frame.height,
                    format: frame.format,
                    color: frame.color,
                    metadata: frame.metadata(),
                    planes: frame
                        .planes
                        .into_iter()
                        .map(|p| (p.stride, p.data))
                        .collect(),
                    has_cover: true,
                }
            }
            failed => {
                if let Some(Err(error)) = failed {
                    eprintln!("rpv: cover picture: {error}");
                }
                Self::black()
            }
        }
    }
    fn black() -> Self {
        let (width, height) = (320, 180);
        let color = ColorInfo {
            matrix: 1,
            primaries: 1,
            transfer: 1,
            full_range: false,
        };
        let size = (width * height) as usize;
        Self {
            width,
            height,
            format: PixelFormat::Yuv444p,
            color,
            metadata: VideoMetadata::decoded(color, 8),
            planes: [16, 128, 128]
                .into_iter()
                .map(|value| (width as usize, vec![value; size]))
                .collect(),
            has_cover: false,
        }
    }
    fn cover_picture(&self, max_side: u32) -> Option<crate::ui::draw::Picture> {
        if !self.has_cover || self.width == 0 || self.height == 0 || max_side == 0 {
            return None;
        }
        let scale = (max_side as f64 / self.width.max(self.height) as f64).min(1.0);
        let out_w = ((self.width as f64 * scale).round() as u32).max(1);
        let out_h = ((self.height as f64 * scale).round() as u32).max(1);
        let (kr, kb) = match self.color.matrix {
            1 => (0.2126f32, 0.0722f32),
            9 | 10 => (0.2627f32, 0.0593f32),
            _ => (0.299f32, 0.114f32),
        };
        let kg = 1.0 - kr - kb;
        let sample_yuv = |sx: usize, sy: usize| -> Option<(f32, f32, f32)> {
            match self.format {
                PixelFormat::Yuv444p => {
                    let (y_s, y_p) = self.planes.first()?;
                    let (u_s, u_p) = self.planes.get(1)?;
                    let (v_s, v_p) = self.planes.get(2)?;
                    let y = *y_p.get(sy * *y_s + sx)? as f32;
                    let u = *u_p.get(sy * *u_s + sx)? as f32;
                    let v = *v_p.get(sy * *v_s + sx)? as f32;
                    Some((y, u, v))
                }
                PixelFormat::Yuv420p => {
                    let (y_s, y_p) = self.planes.first()?;
                    let (u_s, u_p) = self.planes.get(1)?;
                    let (v_s, v_p) = self.planes.get(2)?;
                    let y = *y_p.get(sy * *y_s + sx)? as f32;
                    let u = *u_p.get((sy / 2) * *u_s + sx / 2)? as f32;
                    let v = *v_p.get((sy / 2) * *v_s + sx / 2)? as f32;
                    Some((y, u, v))
                }
                PixelFormat::Yuv422p => {
                    let (y_s, y_p) = self.planes.first()?;
                    let (u_s, u_p) = self.planes.get(1)?;
                    let (v_s, v_p) = self.planes.get(2)?;
                    let y = *y_p.get(sy * *y_s + sx)? as f32;
                    let u = *u_p.get(sy * *u_s + sx / 2)? as f32;
                    let v = *v_p.get(sy * *v_s + sx / 2)? as f32;
                    Some((y, u, v))
                }
                PixelFormat::Nv12 => {
                    let (y_s, y_p) = self.planes.first()?;
                    let (uv_s, uv_p) = self.planes.get(1)?;
                    let y = *y_p.get(sy * *y_s + sx)? as f32;
                    let uv_at = (sy / 2) * *uv_s + (sx / 2) * 2;
                    let u = *uv_p.get(uv_at)? as f32;
                    let v = *uv_p.get(uv_at + 1)? as f32;
                    Some((y, u, v))
                }
                _ => None,
            }
        };
        let mut rgb = Vec::with_capacity((out_w * out_h * 3) as usize);
        for oy in 0..out_h {
            let sy = (((oy as f64 + 0.5) * self.height as f64 / out_h as f64) as usize)
                .min(self.height as usize - 1);
            for ox in 0..out_w {
                let sx = (((ox as f64 + 0.5) * self.width as f64 / out_w as f64) as usize)
                    .min(self.width as usize - 1);
                let (y, u, v) = sample_yuv(sx, sy)?;
                let (yn, cb, cr) = if self.color.full_range {
                    (y / 255.0, (u - 128.0) / 255.0, (v - 128.0) / 255.0)
                } else {
                    ((y - 16.0) / 219.0, (u - 128.0) / 224.0, (v - 128.0) / 224.0)
                };
                let r = yn + 2.0 * (1.0 - kr) * cr;
                let b = yn + 2.0 * (1.0 - kb) * cb;
                let g = yn - (2.0 * kb * (1.0 - kb) / kg) * cb - (2.0 * kr * (1.0 - kr) / kg) * cr;
                rgb.push((r.clamp(0.0, 1.0) * 255.0).round() as u8);
                rgb.push((g.clamp(0.0, 1.0) * 255.0).round() as u8);
                rgb.push((b.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
        crate::ui::draw::Picture::from_rgb(out_w, out_h, &rgb)
    }
    fn frame(&self) -> VideoFrame {
        VideoFrame::new(VideoFrameParts {
            pts: 0,
            width: self.width,
            height: self.height,
            format: self.format,
            color: self.color,
            planes: self
                .planes
                .iter()
                .map(|(stride, data)| Plane {
                    stride: *stride,
                    data: data.clone(),
                })
                .collect(),
        })
        .with_metadata(self.metadata)
    }
}
pub(super) struct Decoder {
    pub demux: Box<dyn Demuxer>,
    /// The main video decoder; absent for an audio-only file, which shows `still` instead.
    video: Option<Video>,
    still: Option<Still>,
    /// The still picture must be queued again (after opening or a seek).
    still_due: bool,
    video_time_base: Rational,
    video_segment: Option<u64>,
    device: Option<Arc<DeviceContext>>,
    pub video_index: u32,
    pub time_base: Rational,
    pub current: Option<Frame>,
    pub previous: Option<Frame>,
    pending: VecDeque<Frame>,
    deferred_video: VecDeque<Packet>,
    deferred_bytes: usize,
    read_ahead: (usize, usize),
    alternate_video: bool,
    pub eof: bool,
    decoded_end: f64,
    decoded_audio_end: f64,
    // The clock can run while the display is still before the first picture.
    leading_audio: bool,
    startup_video_probe: Option<std::path::PathBuf>,
    last_video_pts: Option<f64>,
    frame_step: f64,
    /// `cadence-dedup`: pictures pass through it before they get a place in `pending`.
    cadence: Option<crate::cadence::Dedup<Frame>>,
    #[cfg(test)]
    disable_seek_skip: bool,
    /// The last seek, until the worker logs it.
    seek_stats: Option<SeekStats>,
    /// The pause state a seek in progress gives back at its end.
    seek_paused: Option<bool>,
    pub subtitle_index: Option<u32>,
    pub secondary_subtitle_index: Option<u32>,
    pub subtitles_visible: bool,
    discard_audio_before: Option<f64>,
    pub subtitle_cues: Vec<crate::subtitle::Cue>,
    cues_version: u64,
    pub secondary_subtitle_cues: Vec<crate::subtitle::Cue>,
    secondary_cues_version: u64,
    subtitle_decoder: Option<(u32, crate::subtitle_decode::SubtitleDecoder)>,
    secondary_subtitle_decoder: Option<(u32, crate::subtitle_decode::SubtitleDecoder)>,
    subtitle_source: Option<std::path::PathBuf>,
    subtitle_lookback_demux: Option<rpv_mkv::MkvDemuxer>,
    subtitle_reader: Option<crate::subtitle_decode::SubtitleReader>,
    secondary_subtitle_reader: Option<crate::subtitle_decode::SubtitleReader>,
    subtitle_lookback_end: Option<u64>,
    secondary_subtitle_lookback_end: Option<u64>,
    subtitle_pending: VecDeque<(Packet, Option<Vec<u8>>)>,
    secondary_subtitle_pending: VecDeque<(Packet, Option<Vec<u8>>)>,
    subtitle_demux_deferred: VecDeque<(Packet, Option<Vec<u8>>)>,
    secondary_subtitle_demux_deferred: VecDeque<(Packet, Option<Vec<u8>>)>,
    pub(super) cancel: Option<Arc<std::sync::atomic::AtomicU64>>,
    pub(super) cancel_epoch: u64,
    demux_horizon: f64,
    demux_eof: bool,
    demux_finalized: bool,
    pub(super) file_grew: bool,
    growing_since: Option<Instant>,
    pub(super) waiting_for_growth: bool,
    sidecar: Option<crate::subtitle::SidecarTrack>,
    sidecar_paths: Vec<std::path::PathBuf>,
    pub audio: crate::audio::Audio,
    refused_audio: Vec<u32>,
    pub audio_decoder: Option<AudioDecoder>,
    pub audio_index: Option<u32>,
    pub audio_time_base: Rational,
}
impl Decoder {
    /// Opens `path` with the default track languages.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, &Default::default())
    }
    /// Opens `path` with the tracks `prefs` prefers (the player passes `rpv.conf`'s).
    pub fn open_with(path: &Path, prefs: &crate::tracks::Preferences) -> Result<Self> {
        Self::open_with_options(path, prefs, false, None)
    }
    /// Opens `path` with optional deferred software video initialization (for `use_device`) or an
    /// already-initialized Vulkan Video device context.
    pub fn open_with_options(
        path: &Path,
        prefs: &crate::tracks::Preferences,
        defer_video: bool,
        video_device: Option<&Arc<DeviceContext>>,
    ) -> Result<Self> {
        Self::from_source_with(
            path,
            crate::playback_source::open(path)?,
            prefs,
            defer_video,
            video_device,
        )
    }
    #[cfg(test)]
    pub(super) fn from_source(
        path: &Path,
        source: crate::playback_source::Source,
        prefs: &crate::tracks::Preferences,
    ) -> Result<Self> {
        Self::from_source_with(path, source, prefs, false, None)
    }
    fn from_source_with(
        path: &Path,
        source: crate::playback_source::Source,
        prefs: &crate::tracks::Preferences,
        defer_video: bool,
        video_device: Option<&Arc<DeviceContext>>,
    ) -> Result<Self> {
        eprintln!("rpv: demux={}", source.backend);
        let subtitle_source = source.matroska.then(|| path.to_owned());
        let demux = crate::playback_source::rebase(source.demux);
        // Cover art travels as an attached-picture video stream; it is never the main video.
        let mut video = None;
        let mut info = None;
        let mut refusal = None;
        for stream in demux
            .streams()
            .iter()
            .filter(|s| s.kind == StreamKind::Video && demux.attached_picture(s.index).is_none())
        {
            let decoder = match (video_device, defer_video) {
                (Some(ctx), _) => Video::new(stream, Some(ctx)),
                (None, true) => Video::new_deferred(stream),
                (None, false) => Video::new(stream, None),
            };
            match decoder {
                Ok(ready) => {
                    info = Some(stream.clone());
                    video = Some(ready);
                    break;
                }
                Err(e @ Error::Unsupported(_)) => {
                    refusal.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
        let alternate_video = refusal.is_some();
        if video.is_none()
            && let Some(error) = refusal
        {
            return Err(error);
        }
        let still = info.is_none().then(|| Still::of(demux.as_ref()));
        let candidates = crate::tracks::ordered_audio(demux.streams(), &prefs.audio);
        let mut audio_decoder = None;
        let mut audio_info = None;
        let mut refused_audio = Vec::new();
        let mut first_error = None;
        for stream in candidates {
            match AudioDecoder::from_demux(stream, demux.as_ref(), true) {
                Ok(ready) => {
                    audio_decoder = Some(ready);
                    audio_info = Some(stream);
                    break;
                }
                Err(e @ Error::Unsupported(_)) => {
                    eprintln!("rpv: audio stream {} skipped: {e}", stream.index);
                    refused_audio.push(stream.index);
                    first_error.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
        if video.is_none()
            && audio_info.is_none()
            && let Some(error) = first_error
        {
            return Err(error);
        }
        let subtitle_index = crate::tracks::choose_subtitle(
            demux.streams(),
            &prefs.subtitle,
            audio_info
                .and_then(crate::tracks::track_language)
                .as_deref(),
        );
        let audio_index = audio_info.map(|s| s.index);
        if video.is_none() && audio_index.is_none() {
            return Err(Error::Invalid("no video or audio stream".into()));
        }
        let audio_time_base = audio_info.map_or(Rational { num: 1, den: 1 }, |s| s.time_base);
        let audio = crate::audio::Audio::new(
            cfg!(test)
                || audio_index.is_none()
                || std::env::var_os("RPV_TEST_AUDIO_CLOCK").is_some(),
        );
        // A sidecar that cannot be read never stops the video from opening.
        let (sidecar, sidecar_paths) = crate::subtitle::discover_ordered(path, &prefs.subtitle);
        Ok(Self {
            discard_audio_before: None,
            subtitle_cues: vec![],
            cues_version: 0,
            secondary_subtitle_cues: vec![],
            secondary_cues_version: 0,
            subtitle_decoder: None,
            secondary_subtitle_decoder: None,
            subtitle_source,
            subtitle_lookback_demux: None,
            subtitle_reader: None,
            secondary_subtitle_reader: None,
            subtitle_lookback_end: None,
            secondary_subtitle_lookback_end: None,
            subtitle_pending: VecDeque::new(),
            secondary_subtitle_pending: VecDeque::new(),
            subtitle_demux_deferred: VecDeque::new(),
            secondary_subtitle_demux_deferred: VecDeque::new(),
            cancel: None,
            cancel_epoch: 0,
            demux_horizon: 0.0,
            demux_eof: false,
            demux_finalized: false,
            file_grew: false,
            growing_since: None,
            waiting_for_growth: false,
            sidecar,
            sidecar_paths,
            subtitle_index,
            secondary_subtitle_index: None,
            subtitles_visible: true,
            audio,
            audio_decoder,
            refused_audio,
            audio_index,
            audio_time_base,
            video_index: info.as_ref().map_or(u32::MAX, |info| info.index),
            time_base: match &info {
                _ if demux.has_stream_segments() => Rational {
                    num: 1,
                    den: 1_000_000_000,
                },
                Some(info) => info.time_base,
                None => Rational { num: 1, den: 1000 },
            },
            video_time_base: info
                .as_ref()
                .map_or(Rational { num: 1, den: 1000 }, |info| info.time_base),
            video_segment: None,
            device: video_device.cloned(),
            demux,
            video,
            still_due: still.is_some(),
            still,
            current: None,
            previous: None,
            pending: VecDeque::new(),
            deferred_video: VecDeque::new(),
            deferred_bytes: 0,
            read_ahead: (0, 0),
            alternate_video,
            eof: false,
            decoded_end: 0.0,
            decoded_audio_end: 0.0,
            leading_audio: false,
            startup_video_probe: None,
            last_video_pts: None,
            frame_step: 1.0 / 24.0,
            cadence: None,
            #[cfg(test)]
            disable_seek_skip: false,
            seek_stats: None,
            seek_paused: None,
        })
    }
    /// Starts `cadence-dedup` on the software decoder, before the first picture.
    pub fn set_cadence(&mut self, state: Arc<std::sync::atomic::AtomicU8>, step: f64) {
        self.cadence = Some(crate::cadence::Dedup::new(state, step, self.time_base));
    }
    pub(super) fn cover_picture(&self) -> Option<crate::ui::draw::Picture> {
        self.still.as_ref()?.cover_picture(480)
    }
    pub fn has_device(&self) -> bool {
        self.device.is_some()
    }
    /// Bind before decoding starts; the renderer and decoder must share this device.
    pub fn use_device(&mut self, ctx: &Arc<DeviceContext>) -> Result<()> {
        if self.current.is_some() || !self.pending.is_empty() {
            return Err(Error::Invalid(
                "cannot replace a running video decoder".into(),
            ));
        }
        if self.video.is_some() {
            let info = self
                .demux
                .streams()
                .iter()
                .find(|s| s.index == self.video_index)
                .unwrap();
            self.video = Some(Video::new(info, Some(ctx))?);
        }
        self.device = Some(ctx.clone());
        Ok(())
    }
    pub fn advance(&mut self, time: f64) -> Result<()> {
        self.pump(time, true, 16)
    }
    fn fill_one(&mut self, output_stalled: bool) -> Result<()> {
        let time = self.audio.clock();
        let awaiting_first = self.last_video_pts.is_none();
        self.pump_for(time, false, 1, None, output_stalled, false)?;
        if awaiting_first && self.audio_before_first_picture(time) {
            self.leading_audio = true;
        }
        Ok(())
    }
    fn audio_before_first_picture(&self, time: f64) -> bool {
        self.video.is_some()
            && self.audio_decoder.is_some()
            && self.pending.front().is_some_and(|frame| {
                // Allow ordinary priming and timestamp quantization, even when the previous
                // VFR frame lasted much longer than a typical 24 fps source frame.
                const PRIMING_TOLERANCE: f64 = 1.0 / 24.0;
                seconds(frame.pts(), self.time_base) > time + PRIMING_TOLERANCE
            })
    }
    fn audio_buffer_full(&self, time: f64) -> bool {
        let video_reserved = self.decoded_end >= time + 0.5;
        self.decoded_audio_end > time + if video_reserved { 1.0 } else { 2.0 }
            || self.audio.queued_duration() > if video_reserved { 2.0 } else { 4.0 }
    }
    fn pump(&mut self, time: f64, present: bool, limit: usize) -> Result<()> {
        self.pump_for(time, present, limit, None, false, false)
            .map(drop)
    }
    fn decode_subtitle_packet(&mut self, packet: &Packet, addition: Option<&[u8]>, time: f64) {
        let Some(stream) = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index == packet.stream)
        else {
            return;
        };
        if self
            .subtitle_decoder
            .as_ref()
            .is_none_or(|(index, _)| *index != stream.index)
        {
            self.subtitle_decoder = Some((
                stream.index,
                crate::subtitle_decode::SubtitleDecoder::new(stream),
            ));
        }
        let webm = self.demux.is_webm_subtitle(stream.index);
        let cue = self
            .subtitle_decoder
            .as_mut()
            .unwrap()
            .1
            .decode_with_side(stream, packet, addition, webm);
        if let Some(cue) = cue {
            crate::subtitle::push_cue(&mut self.subtitle_cues, cue, time);
            self.cues_version = self.cues_version.wrapping_add(1);
        }
    }
    fn recover_subtitles_before(
        &mut self,
        index: u32,
        time: f64,
        end_byte: u64,
        cancel: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
    ) -> Result<crate::subtitle_decode::SubtitleRecovery> {
        let Some(path) = self.subtitle_source.as_deref() else {
            return Err(Error::Invalid("missing subtitle lookback source".into()));
        };
        if self.subtitle_lookback_demux.is_none() {
            self.subtitle_lookback_demux = Some(rpv_mkv::MkvDemuxer::open_subtitle_only(path)?);
        }
        let result = crate::subtitle_decode::SubtitleReader::recover_before_with_demux(
            self.subtitle_lookback_demux.as_mut().unwrap(),
            index,
            time,
            end_byte,
            &mut self.subtitle_cues,
            cancel,
        );
        if result.is_err() {
            self.subtitle_lookback_demux = None;
        }
        result
    }
    /// Switches the active subtitle track live at `time` without seeking video/audio or dropping
    /// buffered frames. Returns `Ok(false)` when live recovery isn't supported for `index`.
    pub(crate) fn switch_subtitle_live(&mut self, index: Option<u32>, time: f64) -> Result<bool> {
        let end_byte = if index.is_some() {
            if self.subtitle_source.is_none() {
                return Ok(false);
            }
            let Some(pos) = self.demux.stream_byte_position() else {
                return Ok(false);
            };
            Some(pos)
        } else {
            None
        };
        self.choose_subtitle(index)?;
        self.subtitle_cues.clear();
        self.subtitle_decoder = None;
        self.subtitle_reader = None;
        self.subtitle_pending.clear();
        self.subtitle_demux_deferred.clear();
        self.subtitle_lookback_end = None;
        self.cues_version = self.cues_version.wrapping_add(1);
        if let (Some(idx), Some(end_byte)) = (index, end_byte) {
            let cancel = self.cancel.as_ref().map(|c| (c.clone(), self.cancel_epoch));
            if cancel
                .as_ref()
                .is_none_or(|(c, epoch)| c.load(std::sync::atomic::Ordering::Acquire) == *epoch)
            {
                match self.recover_subtitles_before(idx, time, end_byte, cancel) {
                    Ok(rec) => {
                        self.subtitle_decoder = Some((idx, rec.decoder));
                        self.subtitle_pending.extend(rec.future);
                    }
                    Err(error) => eprintln!("rpv: subtitle recovery: {error}"),
                }
            }
        }
        self.drain_pending_subtitles(time);
        self.prune_subtitles(time);
        Ok(true)
    }
    fn maybe_recover_subtitles(&mut self, time: f64) {
        let Some(end_byte) = self.subtitle_lookback_end else {
            return;
        };
        self.subtitle_lookback_end = None;
        let Some(index) = self.subtitle_index else {
            self.subtitle_demux_deferred.clear();
            return;
        };
        if self.subtitle_source.is_none() {
            self.subtitle_demux_deferred.clear();
            return;
        }
        let cancel = self.cancel.as_ref().map(|c| (c.clone(), self.cancel_epoch));
        if cancel
            .as_ref()
            .is_some_and(|(c, epoch)| c.load(std::sync::atomic::Ordering::Acquire) != *epoch)
        {
            self.subtitle_demux_deferred.clear();
            return;
        }
        match self.recover_subtitles_before(index, time, end_byte, cancel) {
            Ok(rec) => {
                self.subtitle_decoder = Some((index, rec.decoder));
                if rec.changed {
                    self.cues_version = self.cues_version.wrapping_add(1);
                }
                self.subtitle_pending.extend(rec.future);
                self.subtitle_pending
                    .append(&mut self.subtitle_demux_deferred);
            }
            Err(error) => {
                eprintln!("rpv: subtitle recovery: {error}");
                self.subtitle_pending
                    .append(&mut self.subtitle_demux_deferred);
            }
        }
    }
    fn drain_pending_subtitles(&mut self, time: f64) {
        if self.subtitle_pending.is_empty() {
            return;
        }
        let Some(index) = self.subtitle_index else {
            self.subtitle_pending.clear();
            return;
        };
        let Some(tb) = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index == index)
            .map(|s| s.time_base)
        else {
            self.subtitle_pending.clear();
            return;
        };
        let ahead = time + 0.2;
        let mut remaining = VecDeque::new();
        while let Some((packet, addition)) = self.subtitle_pending.pop_front() {
            if packet.stream != index {
                continue;
            }
            if packet.pts.is_some_and(|pts| seconds(pts, tb) > ahead) {
                remaining.push_back((packet, addition));
                continue;
            }
            self.decode_subtitle_packet(&packet, addition.as_deref(), time);
        }
        self.subtitle_pending = remaining;
    }
    fn poll_stalled_subtitle_fallback(&mut self, time: f64, output_stalled: bool, blocked: bool) {
        let (Some(path), Some(index)) = (&self.subtitle_source, self.subtitle_index) else {
            return;
        };
        // Only engage the independent subtitle reader when playback output is genuinely stalled
        // (synthetic EOF before demux EOF, or full frame queue while the clock advances far ahead
        // of what the main demuxer read). Never trigger during normal playback or transient I/O
        // catch-up, where `output_stalled` is false.
        let stalled = !self.demux_eof
            && (self.eof || (output_stalled && blocked && time > self.demux_horizon + 1.5));
        if self.subtitle_reader.is_none() && !stalled {
            return;
        }
        if self
            .subtitle_reader
            .as_ref()
            .is_none_or(|r| r.index() != index)
        {
            match crate::subtitle_decode::SubtitleReader::open_at(path, index, time) {
                Ok(reader) => {
                    self.subtitle_reader = Some(reader);
                    self.subtitle_pending.clear();
                    if !self.subtitle_cues.is_empty() {
                        self.subtitle_cues.clear();
                        self.cues_version = self.cues_version.wrapping_add(1);
                    }
                }
                Err(error) => {
                    eprintln!("rpv: subtitle recovery: {error}");
                    return;
                }
            }
        }
        match self
            .subtitle_reader
            .as_mut()
            .unwrap()
            .read_until(time, &mut self.subtitle_cues)
        {
            Ok(true) => self.cues_version = self.cues_version.wrapping_add(1),
            Ok(false) => (),
            Err(error) => eprintln!("rpv: subtitle recovery: {error}"),
        }
    }
    fn prune_subtitles(&mut self, time: f64) {
        let count = self.subtitle_cues.len();
        crate::subtitle::prune(&mut self.subtitle_cues, time);
        if self.subtitle_cues.len() != count {
            self.cues_version = self.cues_version.wrapping_add(1);
        }
        let sec_count = self.secondary_subtitle_cues.len();
        crate::subtitle::prune(&mut self.secondary_subtitle_cues, time);
        if self.secondary_subtitle_cues.len() != sec_count {
            self.secondary_cues_version = self.secondary_cues_version.wrapping_add(1);
        }
    }
    fn clear_secondary_subtitle_state(&mut self) {
        if !self.secondary_subtitle_cues.is_empty() {
            self.secondary_subtitle_cues.clear();
            self.secondary_cues_version = self.secondary_cues_version.wrapping_add(1);
        }
        self.secondary_subtitle_decoder = None;
        self.secondary_subtitle_reader = None;
        self.secondary_subtitle_pending.clear();
        self.secondary_subtitle_demux_deferred.clear();
        self.secondary_subtitle_lookback_end = None;
    }
    fn decode_secondary_subtitle_packet(
        &mut self,
        packet: &Packet,
        addition: Option<&[u8]>,
        time: f64,
    ) {
        let Some(stream) = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index == packet.stream)
        else {
            return;
        };
        if self
            .secondary_subtitle_decoder
            .as_ref()
            .is_none_or(|(index, _)| *index != stream.index)
        {
            self.secondary_subtitle_decoder = Some((
                stream.index,
                crate::subtitle_decode::SubtitleDecoder::new(stream),
            ));
        }
        let webm = self.demux.is_webm_subtitle(stream.index);
        let cue = self
            .secondary_subtitle_decoder
            .as_mut()
            .unwrap()
            .1
            .decode_with_side(stream, packet, addition, webm);
        if let Some(cue) = cue {
            crate::subtitle::push_cue(&mut self.secondary_subtitle_cues, cue, time);
            self.secondary_cues_version = self.secondary_cues_version.wrapping_add(1);
        }
    }
    fn recover_secondary_subtitles_before(
        &mut self,
        index: u32,
        time: f64,
        end_byte: u64,
        cancel: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>,
    ) -> Result<crate::subtitle_decode::SubtitleRecovery> {
        let Some(path) = self.subtitle_source.as_deref() else {
            return Err(Error::Invalid("missing subtitle lookback source".into()));
        };
        if self.subtitle_lookback_demux.is_none() {
            self.subtitle_lookback_demux = Some(rpv_mkv::MkvDemuxer::open_subtitle_only(path)?);
        }
        let result = crate::subtitle_decode::SubtitleReader::recover_before_with_demux(
            self.subtitle_lookback_demux.as_mut().unwrap(),
            index,
            time,
            end_byte,
            &mut self.secondary_subtitle_cues,
            cancel,
        );
        if result.is_err() {
            self.subtitle_lookback_demux = None;
        }
        result
    }
    /// Switches the secondary subtitle track live at `time` without seeking video/audio.
    /// Returns `Ok(false)` when live recovery isn't supported for `index`.
    pub(crate) fn switch_secondary_subtitle_live(
        &mut self,
        index: Option<u32>,
        time: f64,
    ) -> Result<bool> {
        let target = index.filter(|&idx| Some(idx) != self.subtitle_index);
        let end_byte = if target.is_some() {
            if self.subtitle_source.is_none() {
                return Ok(false);
            }
            let Some(pos) = self.demux.stream_byte_position() else {
                return Ok(false);
            };
            Some(pos)
        } else {
            None
        };
        self.choose_secondary_subtitle(target)?;
        self.secondary_subtitle_cues.clear();
        self.secondary_subtitle_decoder = None;
        self.secondary_subtitle_reader = None;
        self.secondary_subtitle_pending.clear();
        self.secondary_subtitle_demux_deferred.clear();
        self.secondary_subtitle_lookback_end = None;
        self.secondary_cues_version = self.secondary_cues_version.wrapping_add(1);
        if let (Some(idx), Some(end_byte)) = (target, end_byte) {
            let cancel = self.cancel.as_ref().map(|c| (c.clone(), self.cancel_epoch));
            if cancel
                .as_ref()
                .is_none_or(|(c, epoch)| c.load(std::sync::atomic::Ordering::Acquire) == *epoch)
            {
                match self.recover_secondary_subtitles_before(idx, time, end_byte, cancel) {
                    Ok(rec) => {
                        self.secondary_subtitle_decoder = Some((idx, rec.decoder));
                        self.secondary_subtitle_pending.extend(rec.future);
                    }
                    Err(error) => eprintln!("rpv: secondary subtitle recovery: {error}"),
                }
            }
        }
        self.drain_pending_secondary_subtitles(time);
        self.prune_subtitles(time);
        Ok(true)
    }
    fn maybe_recover_secondary_subtitles(&mut self, time: f64) {
        let Some(end_byte) = self.secondary_subtitle_lookback_end else {
            return;
        };
        self.secondary_subtitle_lookback_end = None;
        let Some(index) = self.secondary_subtitle_index else {
            self.secondary_subtitle_demux_deferred.clear();
            return;
        };
        if self.subtitle_source.is_none() {
            self.secondary_subtitle_demux_deferred.clear();
            return;
        }
        let cancel = self.cancel.as_ref().map(|c| (c.clone(), self.cancel_epoch));
        if cancel
            .as_ref()
            .is_some_and(|(c, epoch)| c.load(std::sync::atomic::Ordering::Acquire) != *epoch)
        {
            self.secondary_subtitle_demux_deferred.clear();
            return;
        }
        match self.recover_secondary_subtitles_before(index, time, end_byte, cancel) {
            Ok(rec) => {
                self.secondary_subtitle_decoder = Some((index, rec.decoder));
                if rec.changed {
                    self.secondary_cues_version = self.secondary_cues_version.wrapping_add(1);
                }
                self.secondary_subtitle_pending.extend(rec.future);
                self.secondary_subtitle_pending
                    .append(&mut self.secondary_subtitle_demux_deferred);
            }
            Err(error) => {
                eprintln!("rpv: secondary subtitle recovery: {error}");
                self.secondary_subtitle_pending
                    .append(&mut self.secondary_subtitle_demux_deferred);
            }
        }
    }
    fn drain_pending_secondary_subtitles(&mut self, time: f64) {
        if self.secondary_subtitle_pending.is_empty() {
            return;
        }
        let Some(index) = self.secondary_subtitle_index else {
            self.secondary_subtitle_pending.clear();
            return;
        };
        let Some(tb) = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index == index)
            .map(|s| s.time_base)
        else {
            self.secondary_subtitle_pending.clear();
            return;
        };
        let ahead = time + 0.2;
        let mut remaining = VecDeque::new();
        while let Some((packet, addition)) = self.secondary_subtitle_pending.pop_front() {
            if packet.stream != index {
                continue;
            }
            if packet.pts.is_some_and(|pts| seconds(pts, tb) > ahead) {
                remaining.push_back((packet, addition));
                continue;
            }
            self.decode_secondary_subtitle_packet(&packet, addition.as_deref(), time);
        }
        self.secondary_subtitle_pending = remaining;
    }
    fn poll_stalled_secondary_subtitle_fallback(
        &mut self,
        time: f64,
        output_stalled: bool,
        blocked: bool,
    ) {
        let (Some(path), Some(index)) = (&self.subtitle_source, self.secondary_subtitle_index)
        else {
            return;
        };
        let stalled = !self.demux_eof
            && (self.eof || (output_stalled && blocked && time > self.demux_horizon + 1.5));
        if self.secondary_subtitle_reader.is_none() && !stalled {
            return;
        }
        if self
            .secondary_subtitle_reader
            .as_ref()
            .is_none_or(|r| r.index() != index)
        {
            match crate::subtitle_decode::SubtitleReader::open_at(path, index, time) {
                Ok(reader) => {
                    self.secondary_subtitle_reader = Some(reader);
                    self.secondary_subtitle_pending.clear();
                    if !self.secondary_subtitle_cues.is_empty() {
                        self.secondary_subtitle_cues.clear();
                        self.secondary_cues_version = self.secondary_cues_version.wrapping_add(1);
                    }
                }
                Err(error) => {
                    eprintln!("rpv: secondary subtitle recovery: {error}");
                    return;
                }
            }
        }
        match self
            .secondary_subtitle_reader
            .as_mut()
            .unwrap()
            .read_until(time, &mut self.secondary_subtitle_cues)
        {
            Ok(true) => self.secondary_cues_version = self.secondary_cues_version.wrapping_add(1),
            Ok(false) => (),
            Err(error) => eprintln!("rpv: secondary subtitle recovery: {error}"),
        }
    }
    /// `pump` that also returns, false, at `until` once it has read a packet; true when done.
    /// A presenting pump is done once it holds a 0.25 s reserve past `time`; a `landing` one
    /// as soon as the picture shown at `time` is known: one at it (within 1 ms) or one past it.
    fn pump_for(
        &mut self,
        time: f64,
        present: bool,
        limit: usize,
        until: Option<Instant>,
        output_stalled: bool,
        landing: bool,
    ) -> Result<bool> {
        let reserve = if landing { 0.0 } else { 0.25 };
        let mut read = false;
        if self.still_due {
            self.still_due = false;
            self.pending
                .push_back(Frame::Cpu(self.still.as_ref().unwrap().frame()));
        }
        // Defer pre-seek subtitle lookback until the first preview picture is decoded so seek
        // previews never stall behind disk scans of prior clusters; lookback still completes
        // before landing (cancellably on quit or newer seek).
        if until.is_none() || self.current.is_some() {
            self.maybe_recover_subtitles(time);
            self.maybe_recover_secondary_subtitles(time);
        }
        if self.subtitle_lookback_end.is_none() {
            self.drain_pending_subtitles(time);
        }
        if self.secondary_subtitle_lookback_end.is_none() {
            self.drain_pending_secondary_subtitles(time);
        }
        loop {
            self.prune_subtitles(time);
            if present && self.current.is_none() && self.audio_before_first_picture(time) {
                self.leading_audio = true;
            }
            while present
                && self.pending.front().is_some_and(|f| {
                    (self.current.is_none() && !self.leading_audio)
                        || seconds(f.pts(), self.time_base) <= time
                })
            {
                let next = self.pending.pop_front();
                if let Some(prev) = self.current.replace(next.unwrap()) {
                    self.previous = Some(prev);
                }
            }
            let full = self.pending.len() >= limit
                || present
                    && self
                        .pending
                        .back()
                        .is_some_and(|f| seconds(f.pts(), self.time_base) > time + reserve);
            if !full {
                self.read_ahead = (0, 0);
            }
            // Poorly interleaved program streams can put the next audio packet
            // behind a whole GOP. Hold compressed packets, never GPU surfaces.
            // A single final packet can cross the byte/time watermark.
            let need_audio = full
                && (present || output_stalled)
                && !self.demux_eof
                && self.audio_decoder.is_some()
                && (self.decoded_audio_end < time + 0.15
                    || (self.decoded_audio_end < time + 0.45
                        && self.audio.transient_gap_pending()))
                && !self.demux.has_stream_segments()
                // Count *every* packet, including unselected streams. Hold
                // this budget until video actually has room again.
                && self.read_ahead.0 < 4096
                && self.read_ahead.1 < 16 * 1024 * 1024
                && self.deferred_video.len() < 128
                && self.deferred_bytes < 16 * 1024 * 1024
                && self
                    .deferred_video
                    .back()
                    .and_then(|p| p.pts)
                    .is_none_or(|pts| seconds(pts, self.time_base) < time + 2.0);
            let audio_full = self.audio_buffer_full(time);
            if audio_full && self.video.is_some() && self.last_video_pts.is_none() {
                self.leading_audio = true;
            }
            if self.eof
                // Audio and reordered video share demux order. An audio lace may
                // cross the soft horizon before packets needed by the next video
                // frame. Permit bounded extra audio until video has a reserve;
                // the hard horizon also bounds audio-only tails and broken input.
                || audio_full
                || full && !need_audio
                || landing
                    && (self
                        .current
                        .as_ref()
                        .is_some_and(|f| seconds(f.pts(), self.time_base) > time - 1e-3)
                        || self.current.is_none() && self.leading_audio && !self.pending.is_empty())
            {
                self.maybe_recover_subtitles(time);
                self.drain_pending_subtitles(time);
                self.poll_stalled_subtitle_fallback(time, output_stalled, !read);
                self.maybe_recover_secondary_subtitles(time);
                self.drain_pending_secondary_subtitles(time);
                self.poll_stalled_secondary_subtitle_fallback(time, output_stalled, !read);
                self.prune_subtitles(time);
                return Ok(true);
            }
            if read && until.is_some_and(|until| Instant::now() >= until) {
                return Ok(false);
            }
            read = true;
            if !full && let Some(packet) = self.deferred_video.pop_front() {
                self.deferred_bytes -= packet.data.len();
                self.decode_video_packet(&packet)?;
                continue;
            }
            match if self.demux_eof {
                None
            } else {
                self.demux.read_packet()?
            } {
                Some(packet) => {
                    if need_audio {
                        self.read_ahead.0 += 1;
                        self.read_ahead.1 += packet.data.len();
                    }
                    if let Some(pts) = packet.pts
                        && let Some(tb) = self
                            .demux
                            .streams()
                            .iter()
                            .find(|s| s.index == packet.stream)
                            .map(|s| s.time_base)
                    {
                        let secs = seconds(pts, tb);
                        if secs.is_finite() && secs > self.demux_horizon {
                            self.demux_horizon = secs;
                        }
                    }
                    if need_audio && packet.stream == self.video_index {
                        self.deferred_bytes += packet.data.len();
                        self.deferred_video.push_back(packet);
                    } else if self.prepare_video_packet(&packet)? {
                        self.decode_video_packet(&packet)?;
                    } else if self.route_audio_packet(&packet)? {
                    } else if Some(packet.stream) == self.subtitle_index {
                        if self.subtitle_reader.is_some() {
                            continue;
                        }
                        let addition = self.demux.packet_block_addition(1).map(|b| b.to_vec());
                        if self.subtitle_lookback_end.is_some() {
                            self.subtitle_demux_deferred.push_back((packet, addition));
                        } else {
                            let tb = self
                                .demux
                                .streams()
                                .iter()
                                .find(|s| s.index == packet.stream)
                                .map(|s| s.time_base);
                            let future = tb.is_some_and(|tb| {
                                packet.pts.is_some_and(|pts| seconds(pts, tb) > time + 0.2)
                            });
                            if future {
                                self.subtitle_pending.push_back((packet, addition));
                            } else {
                                self.decode_subtitle_packet(&packet, addition.as_deref(), time);
                            }
                        }
                    } else if Some(packet.stream) == self.secondary_subtitle_index {
                        if self.secondary_subtitle_reader.is_some() {
                            continue;
                        }
                        let addition = self.demux.packet_block_addition(1).map(|b| b.to_vec());
                        if self.secondary_subtitle_lookback_end.is_some() {
                            self.secondary_subtitle_demux_deferred
                                .push_back((packet, addition));
                        } else {
                            let tb = self
                                .demux
                                .streams()
                                .iter()
                                .find(|s| s.index == packet.stream)
                                .map(|s| s.time_base);
                            let future = tb.is_some_and(|tb| {
                                packet.pts.is_some_and(|pts| seconds(pts, tb) > time + 0.2)
                            });
                            if future {
                                self.secondary_subtitle_pending
                                    .push_back((packet, addition));
                            } else {
                                self.decode_secondary_subtitle_packet(
                                    &packet,
                                    addition.as_deref(),
                                    time,
                                );
                            }
                        }
                    }
                }
                None => {
                    if !self.demux_eof {
                        if matches!(self.demux.refresh_growing(), Ok(true)) {
                            self.file_grew = true;
                            self.growing_since = None;
                            self.waiting_for_growth = false;
                            continue;
                        }
                        if self.file_grew {
                            let since = *self.growing_since.get_or_insert_with(Instant::now);
                            if since.elapsed() < Duration::from_secs(3) {
                                self.waiting_for_growth = true;
                                return Ok(false);
                            }
                            self.waiting_for_growth = false;
                            self.growing_since = None;
                        }
                        if !self.demux_finalized {
                            self.demux_finalized = true;
                            let _ = self.demux.finalize_eof();
                            continue;
                        }
                        self.demux_eof = true;
                    }
                    if !self.deferred_video.is_empty() {
                        continue;
                    }
                    if let Some(mut decoder) = self.audio_decoder.take() {
                        let result = decoder.finish();
                        let result = recover_decode(result);
                        if result.is_ok() {
                            while let Some((frame, mask)) =
                                recover_decode(decoder.receive_with_mask())?.flatten()
                            {
                                self.queue_audio(frame, mask, decoder.time_base());
                            }
                        }
                        self.audio_decoder = Some(decoder);
                        result?;
                    }
                    self.audio.finish();
                    if let Some(video) = &mut self.video {
                        let _ = recover_decode(video.finish())?;
                    }
                    while let Some(frame) = match &mut self.video {
                        Some(video) => recover_decode(video.receive())?.flatten(),
                        None => None,
                    } {
                        self.queue_video(frame);
                    }
                    self.flush_cadence();
                    self.eof = true;
                }
            }
        }
    }
    fn decode_video_packet(&mut self, packet: &Packet) -> Result<()> {
        if recover_decode(self.video.as_mut().unwrap().send(packet))?.is_some() {
            while let Some(frame) =
                recover_decode(self.video.as_mut().unwrap().receive())?.flatten()
            {
                self.queue_video(frame);
            }
            // Empty Theora packets keep the previous picture on screen. The
            // decoder emits no new surface, but the presentation still advances.
            if self.video.as_ref().is_some_and(Video::is_theora)
                && let Some(previous) = self.last_video_pts
                && let Some((pts, duration)) = packet.pts.zip(packet.duration)
                && duration > 0
            {
                let start = seconds(pts, self.video_time_base);
                let step = seconds(duration, self.video_time_base);
                let expected = if packet.data.is_empty() {
                    previous + step
                } else {
                    previous
                };
                if (start - expected).abs() <= 1e-6 {
                    self.last_video_pts = Some(start);
                    self.frame_step = step;
                    self.decoded_end = start + step;
                }
            }
        }
        Ok(())
    }
    fn prepare_video_packet(&mut self, packet: &Packet) -> Result<bool> {
        let Some(video) = &mut self.video else {
            return Ok(false);
        };
        let change = self.demux.packet_stream_info(self.video_index);
        if change.is_none() {
            return Ok(packet.stream == self.video_index);
        }
        let change = change.unwrap();
        if self.video_segment != Some(change.epoch) {
            let epoch = change.epoch;
            let info = change.info.clone();
            let replacement = Video::new(&info, self.device.as_ref())?;
            video.finish()?;
            while let Some(frame) = self.video.as_mut().unwrap().receive()? {
                self.queue_video(frame);
            }
            self.flush_cadence();
            self.video = Some(replacement);
            self.video_index = info.index;
            self.video_time_base = info.time_base;
            self.video_segment = Some(epoch);
        }
        Ok(true)
    }
    fn route_audio_packet(&mut self, packet: &Packet) -> Result<bool> {
        let Some(mut decoder) = self.audio_decoder.take() else {
            return Ok(false);
        };
        #[cfg(test)]
        let allow_skip = !self.disable_seek_skip;
        #[cfg(not(test))]
        let allow_skip = true;
        if allow_skip
            && let Some(target) = self.discard_audio_before
            && let Some(priming) = decoder.seek_priming_seconds()
            && target > priming
            && packet.stream == decoder.stream_index()
            && self
                .demux
                .packet_stream_info(decoder.stream_index())
                .is_none()
            && let Some(pts) = packet.pts
        {
            let packet_end = match packet.duration {
                Some(d) if d > 0 => seconds(pts.saturating_add(d), decoder.time_base()),
                _ => seconds(pts, decoder.time_base()),
            };
            if packet_end < target - priming {
                self.audio_decoder = Some(decoder);
                return Ok(true);
            }
        }
        let result =
            decoder.send_demuxed_with_mask(packet, self.demux.as_ref(), |frame, mask, tb| {
                Self::enqueue_audio(
                    &mut self.audio,
                    &mut self.discard_audio_before,
                    &mut self.decoded_audio_end,
                    frame,
                    mask,
                    tb,
                );
            });
        self.audio_index = Some(decoder.stream_index());
        self.audio_time_base = decoder.time_base();
        self.audio_decoder = Some(decoder);
        Ok(recover_decode(result)?.unwrap_or(true))
    }
    fn queue_audio(&mut self, frame: AudioFrame, mask: u64, tb: Rational) {
        Self::enqueue_audio(
            &mut self.audio,
            &mut self.discard_audio_before,
            &mut self.decoded_audio_end,
            frame,
            mask,
            tb,
        );
    }
    fn enqueue_audio(
        audio: &mut crate::audio::Audio,
        discard_before: &mut Option<f64>,
        end: &mut f64,
        mut frame: AudioFrame,
        mask: u64,
        tb: Rational,
    ) {
        let mut pts = seconds(frame.pts, tb);
        if let Some(target) = *discard_before {
            if !trim_audio(&mut frame, &mut pts, target) {
                return;
            }
            *discard_before = None;
        }
        *end = end.max(
            pts + frame.samples.len() as f64
                / frame.channels.max(1) as f64
                / frame.sample_rate.max(1) as f64,
        );
        audio.enqueue_with_mask(&frame, mask, pts);
    }
    pub fn duration(&self) -> Option<Duration> {
        let live = (self.decoded_end.max(self.decoded_audio_end) > 0.0)
            .then(|| Duration::from_secs_f64(self.decoded_end.max(self.decoded_audio_end)));
        if self.file_grew {
            return match (self.demux.duration(), live) {
                (Some(d), Some(l)) => Some(d.max(l)),
                (d, l) => d.or(l),
            };
        }
        self.demux
            .duration()
            .or_else(|| self.eof.then_some(live).flatten())
    }
    fn queue_video(&mut self, mut frame: Frame) {
        if let Some(stats) = &mut self.seek_stats {
            stats.first_picture.get_or_insert_with(Instant::now);
        }
        frame.set_cleanup_codec(self.video.as_ref().and_then(Video::cleanup_codec));
        frame.set_container_metadata(self.demux.video_metadata(self.video_index));
        frame.set_display_shape(self.demux.display_shape(self.video_index));
        frame.set_rotation(self.demux.rotation_degrees(self.video_index));
        if self.video_time_base != self.time_base {
            let pts = (seconds(frame.pts(), self.video_time_base) * self.time_base.den as f64
                / self.time_base.num as f64)
                .round() as i64;
            set_pts(&mut frame, pts);
        }
        let Some(cadence) = &mut self.cadence else {
            return self.emit_video(frame);
        };
        if frame.scan_mode().is_interlaced() {
            self.flush_cadence();
            return self.emit_video(frame);
        }
        let out = cadence.push(frame.pts(), frame, |frame| match frame {
            Frame::Cpu(f) => crate::cadence::reduce(f),
            Frame::Gpu(_) => None,
        });
        for (pts, mut frame) in out {
            set_pts(&mut frame, pts);
            self.emit_video(frame);
        }
    }
    fn flush_cadence(&mut self) {
        let out = self.cadence.as_mut().map(|c| c.flush()).unwrap_or_default();
        for (_, frame) in out {
            self.emit_video(frame);
        }
    }
    /// Queues a picture at its final time; the step and the decoded end follow it.
    fn emit_video(&mut self, frame: Frame) {
        let pts = seconds(frame.pts(), self.time_base);
        if let Some(previous) = self.last_video_pts {
            let step = pts - previous;
            if (0.001..=1.0).contains(&step) {
                self.frame_step = step;
            }
        }
        self.last_video_pts = Some(pts);
        self.decoded_end = pts + self.frame_step;
        self.pending.push_back(frame);
    }
    pub fn restore(&mut self, saved: &crate::controls::Position) -> Result<()> {
        self.choose_saved_tracks(saved);
        self.seek(saved.seconds)
    }
    /// The saved position's tracks, where the file still has them; the caller then seeks.
    pub(crate) fn choose_saved_tracks(&mut self, saved: &crate::controls::Position) {
        if let Ok(index) = u32::try_from(saved.audio_idx)
            && self.audio_index != Some(index)
            && let Err(e) = self.choose_audio(index)
        {
            eprintln!("rpv: saved audio stream {index} skipped: {e}");
        }
        self.subtitle_index = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index as i32 == saved.sub_idx && s.kind == StreamKind::Subtitle)
            .map(|s| s.index);
    }
}

/// What one seek cost: the worker prints it as the `rpv: busca=` line.
struct SeekStats {
    time: f64,
    /// When the first video picture after the reposition came out of the decoder.
    first_picture: Option<Instant>,
    /// Video packets handed to the decoder.
    packets: usize,
    /// Video packets skipped by the disposable-packet discard.
    discarded: usize,
}

impl SeekStats {
    /// `received` is when the worker took the seek command, `done` when its reply was ready.
    fn line(&self, received: Instant, done: Instant) -> String {
        let ms = |at: Instant| at.saturating_duration_since(received).as_secs_f64() * 1000.0;
        let preview = self
            .first_picture
            .map_or("-".into(), |at| format!("{:.1}", ms(at)));
        format!(
            "rpv: busca={:.3} previa={preview} destino={:.1} pacotes={} descartados={}",
            self.time,
            ms(done),
            self.packets,
            self.discarded
        )
    }
    /// A seek a newer command replaced before it landed.
    fn cancelled_line(&self, received: Instant, at: Instant) -> String {
        format!(
            "rpv: busca={:.3} cancelada={:.1}",
            self.time,
            at.saturating_duration_since(received).as_secs_f64() * 1000.0
        )
    }
}

impl Decoder {
    pub fn seek(&mut self, time: f64) -> Result<()> {
        let time = self.seek_begin(time)?;
        let ready = self.advance(time);
        self.seek_end();
        ready
    }
    /// Repositions at the keyframe before `time` and holds the clock there; returns the target,
    /// clamped to the file. `seek_step` then decodes up to it and `seek_end` closes the seek.
    pub(crate) fn seek_begin(&mut self, time: f64) -> Result<f64> {
        let time = time
            .max(0.0)
            .min(self.duration().map_or(f64::MAX, |d| d.as_secs_f64()));
        // A seek this one replaces keeps holding the clock: its pause state carries over, so
        // the output never resumes at the abandoned position in between.
        let held = self.seek_paused;
        if let Some(video) = self.video.as_mut() {
            video.set_seek_discard_before(None);
            video.set_seek_target(None);
        }
        self.seek_stats = None;
        // Demux keyframe indexes belong to the first video track.
        let anchor = if self.alternate_video { 0.0 } else { time };
        self.demux
            .seek(Duration::from_secs_f64(anchor), SeekMode::Keyframe)?;
        self.deferred_video.clear();
        self.deferred_bytes = 0;
        self.read_ahead = (0, 0);
        if let Some(video) = &mut self.video {
            video.flush();
            video.take_packet_counts();
        }
        self.seek_stats = Some(SeekStats {
            time,
            first_picture: None,
            packets: 0,
            discarded: 0,
        });
        self.still_due = self.still.is_some();
        self.video_segment = None;
        self.audio_decoder = self
            .demux
            .streams()
            .iter()
            .find(|info| Some(info.index) == self.audio_index)
            .map(|info| AudioDecoder::from_demux(info, self.demux.as_ref(), time <= 0.0))
            .transpose()?;
        if !self.subtitle_cues.is_empty() {
            self.subtitle_cues.clear();
            self.cues_version = self.cues_version.wrapping_add(1);
        }
        self.subtitle_decoder = None;
        self.subtitle_reader = None;
        self.subtitle_pending.clear();
        self.subtitle_demux_deferred.clear();
        if !self.secondary_subtitle_cues.is_empty() {
            self.secondary_subtitle_cues.clear();
            self.secondary_cues_version = self.secondary_cues_version.wrapping_add(1);
        }
        self.secondary_subtitle_decoder = None;
        self.secondary_subtitle_reader = None;
        self.secondary_subtitle_pending.clear();
        self.secondary_subtitle_demux_deferred.clear();
        self.demux_horizon = 0.0;
        self.demux_eof = false;
        self.demux_finalized = false;
        self.growing_since = None;
        self.waiting_for_growth = false;
        self.subtitle_lookback_end =
            if self.subtitle_source.is_some() && self.subtitle_index.is_some() {
                self.demux.stream_byte_position()
            } else {
                None
            };
        self.secondary_subtitle_lookback_end =
            if self.subtitle_source.is_some() && self.secondary_subtitle_index.is_some() {
                self.demux.stream_byte_position()
            } else {
                None
            };
        self.pending.clear();
        self.current = None;
        self.previous = None;
        self.eof = false;
        self.decoded_end = 0.0;
        self.decoded_audio_end = 0.0;
        self.leading_audio = false;
        self.last_video_pts = None;
        if let Some(cadence) = &mut self.cadence {
            cadence.reset();
        }
        self.discard_audio_before = Some(time);
        // Decoding from a far keyframe takes seconds: the clock starts when the target is ready.
        self.seek_paused = Some(held.unwrap_or(self.audio.paused()));
        self.audio.pause(true);
        self.audio.reset(time);
        #[cfg(test)]
        let allow_skip = !self.disable_seek_skip;
        #[cfg(not(test))]
        let allow_skip = true;
        if allow_skip
            && self.cadence.is_none()
            && time > 0.25
            && let Some(video) = self.video.as_mut()
        {
            video.set_seek_discard_before(Some(time - 0.25));
            video.set_seek_target(Some(time));
        }
        // Set last, after every step that can fail: only a begun seek ever ends it.
        if let Some(video) = self.video.as_mut() {
            video.set_seeking(true);
        }
        Ok(time)
    }
    /// Decodes toward the target for about `slice`, at least one packet; true once it is there.
    /// Steps until true give the same picture as `advance(time)` in one call; they stop once that
    /// picture is known, so playback resumes without a 0.25 s decode reserve.
    pub(crate) fn seek_step(&mut self, time: f64, slice: Duration) -> Result<bool> {
        self.pump_for(time, true, 16, Some(Instant::now() + slice), false, true)
    }
    /// Ends the seek begun last, landed or not: the discard stops and the pause state returns.
    pub(crate) fn seek_end(&mut self) {
        let Some(paused) = self.seek_paused.take() else {
            return;
        };
        self.finish_seek_video();
        self.audio.pause(paused);
    }
    /// Ends an async seek without unpausing audio: the UI thread resumes via `resume_after(until)`
    /// once the landed picture is actually submitted, eliminating worker-vs-Space races.
    pub(crate) fn seek_end_held(&mut self) {
        self.seek_paused = None;
        self.finish_seek_video();
    }
    fn finish_seek_video(&mut self) {
        if let Some(video) = self.video.as_mut() {
            video.set_seek_discard_before(None);
            video.set_seek_target(None);
            video.set_seeking(false);
            if let Some(stats) = &mut self.seek_stats {
                (stats.packets, stats.discarded) = video.take_packet_counts();
            }
        }
    }
}

impl Decoder {
    #[cfg(test)]
    pub fn select_audio(&mut self, index: u32) -> Result<()> {
        self.choose_audio(index)?;
        self.seek(self.audio.clock())
    }
    /// Plays `index` from the next seek on; the caller then seeks.
    pub(crate) fn choose_audio(&mut self, index: u32) -> Result<()> {
        let info = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index == index && s.kind == StreamKind::Audio)
            .ok_or_else(|| Error::Invalid("audio stream index".into()))?;
        if self.audio_index != Some(index) {
            AudioDecoder::check(info, self.demux.as_ref())?;
        }
        self.audio_index = Some(index);
        self.audio_time_base = info.time_base;
        Ok(())
    }
    #[cfg(test)]
    pub fn cycle_audio(&mut self) -> Result<()> {
        let indices: Vec<_> = self
            .demux
            .streams()
            .iter()
            .filter(|s| s.kind == StreamKind::Audio)
            .map(|s| s.index)
            .collect();
        if !indices.is_empty() {
            let next = self
                .audio_index
                .and_then(|id| indices.iter().position(|i| *i == id))
                .map_or(0, |i| (i + 1) % indices.len());
            self.select_audio(indices[next])?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn cycle_subtitle(&mut self) -> Result<()> {
        let mut indices = vec![None];
        indices.extend(
            self.demux
                .streams()
                .iter()
                .filter(|s| s.kind == StreamKind::Subtitle)
                .map(|s| Some(s.index)),
        );
        let next = indices
            .iter()
            .position(|i| *i == self.subtitle_index)
            .map_or(0, |i| (i + 1) % indices.len());
        self.select_subtitle(indices[next])
    }
    #[cfg(test)]
    /// Shows the subtitle stream `index`, or none.
    pub fn select_subtitle(&mut self, index: Option<u32>) -> Result<()> {
        self.choose_subtitle(index)?;
        self.seek(self.audio.clock())
    }
    /// Shows `index`, or none, from the next seek on; the caller then seeks.
    pub(crate) fn choose_subtitle(&mut self, index: Option<u32>) -> Result<()> {
        if let Some(index) = index
            && !self
                .demux
                .streams()
                .iter()
                .any(|s| s.index == index && s.kind == StreamKind::Subtitle)
        {
            return Err(Error::Invalid("subtitle stream index".into()));
        }
        self.subtitle_index = index;
        if index.is_some() && index == self.secondary_subtitle_index {
            self.secondary_subtitle_index = None;
            self.clear_secondary_subtitle_state();
        }
        Ok(())
    }
    /// Shows `index` as the secondary subtitle stream, or none, from the next seek on.
    /// Rejects invalid stream indices; clears secondary if it matches the active primary.
    pub(crate) fn choose_secondary_subtitle(&mut self, index: Option<u32>) -> Result<()> {
        if let Some(index) = index
            && !self
                .demux
                .streams()
                .iter()
                .any(|s| s.index == index && s.kind == StreamKind::Subtitle)
        {
            return Err(Error::Invalid("subtitle stream index".into()));
        }
        if index.is_some() && index == self.subtitle_index {
            self.secondary_subtitle_index = None;
            self.clear_secondary_subtitle_state();
        } else {
            self.secondary_subtitle_index = index;
        }
        Ok(())
    }
}

fn trim_audio(frame: &mut AudioFrame, pts: &mut f64, target: f64) -> bool {
    if frame.sample_rate == 0 || frame.channels == 0 {
        return false;
    }
    let frames = frame.samples.len() / frame.channels as usize;
    let trim = (((target - *pts).max(0.0) * frame.sample_rate as f64) - 1e-7)
        .ceil()
        .max(0.0) as usize;
    if trim >= frames {
        return false;
    }
    if trim > 0 {
        frame.samples.drain(..trim * frame.channels as usize);
        *pts += trim as f64 / frame.sample_rate as f64;
    }
    true
}
#[cfg(test)]
mod seek_audio_tests {
    use super::*;
    #[test]
    fn seeking_discards_pre_target_samples_on_channel_boundaries() {
        let mut frame = AudioFrame {
            pts: 0,
            sample_rate: 10,
            channels: 2,
            samples: (0..20).map(|n| n as f32).collect(),
        };
        let mut pts = 1.0;
        assert!(trim_audio(&mut frame, &mut pts, 1.31));
        assert_eq!(pts, 1.4);
        assert_eq!(frame.samples[0], 8.0);
        assert_eq!(frame.samples.len(), 12);
        assert!(!trim_audio(&mut frame, &mut pts, 9.0));
    }
}

#[cfg(test)]
mod seek_parity_tests {
    use super::*;

    fn snapshot(f: &Frame) -> (i64, Vec<u8>) {
        let Frame::Cpu(c) = f else {
            panic!("software frame expected in seek parity test");
        };
        let mut bytes = Vec::new();
        for p in &c.planes {
            bytes.extend_from_slice(&p.data);
        }
        (c.pts, bytes)
    }

    #[test]
    fn skipping_disposable_packets_during_seek_preserves_exact_landing_frame() {
        for (rel, times) in [
            ("../../test-data/hevc.mkv", [0.6, 1.2, 1.8].as_slice()),
            ("../../test-data/hevc.mp4", [0.6, 1.2, 1.8].as_slice()),
            (
                "../../test-data/hevc-fragmented.mp4",
                [0.6, 1.2, 1.8].as_slice(),
            ),
            ("../../test-data/ts-hevc-ac3.ts", [0.6, 1.2, 1.8].as_slice()),
            ("../../test-data/h264.mkv", [0.6, 1.2, 1.8].as_slice()),
            ("../../test-data/av1.mkv", [0.6, 1.2, 1.8].as_slice()),
            (
                "../../test-data/matrix-av1-aac.mkv",
                [1.0, 2.5, 4.0].as_slice(),
            ),
            ("../../test-data/mp4-vp9.mp4", [0.6, 1.2, 1.8].as_slice()),
            (
                "../../test-data/controls.mkv",
                [15.0, 55.0, 100.0].as_slice(),
            ),
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
            let mut fast = Decoder::open(&path).unwrap();
            let mut full = Decoder::open(&path).unwrap();
            full.disable_seek_skip = true;
            for &t in times {
                fast.seek(t).unwrap();
                full.seek(t).unwrap();
                let a = snapshot(fast.current.as_ref().unwrap());
                let b = snapshot(full.current.as_ref().unwrap());
                assert_eq!(a.0, b.0, "{rel} at {t}s PTS mismatch");
                assert_eq!(a.1, b.1, "{rel} at {t}s pixel mismatch");
            }
        }
    }

    #[test]
    fn an_arrow_on_a_cpu_decoded_file_lands_on_a_keyframe_without_decoding_its_gop() {
        // Keyframes every 2.001 s, indexed by Cues: 54.027, 56.028, ...
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/controls.mkv");
        let playback = buffered::Playback::from_decoder(Decoder::open(&path).unwrap());
        let (from, target) = (50.9, 55.9);
        let key = playback.demux.snap_keyframe(from, target).unwrap();
        assert!((key - 56.028).abs() < 1e-3, "{key}");
        let mut snapped = Decoder::open(&path).unwrap();
        let mut exact = Decoder::open(&path).unwrap();
        snapped.seek(key).unwrap();
        exact.seek(target).unwrap();
        let landed = seconds(snapped.current.as_ref().unwrap().pts(), snapped.time_base);
        assert!((landed - 56.028).abs() < 1e-3, "{landed}");
        let packets = |d: &Decoder| d.seek_stats.as_ref().unwrap().packets;
        let (fast, slow) = (packets(&snapped), packets(&exact));
        // Both also decode the ~0.25 s read past the landing; the exact one adds the GOP before it.
        assert!(
            fast * 3 < slow,
            "keyframe seek {fast} packets, exact {slow}"
        );
    }

    #[test]
    fn a_stepped_seek_resumes_once_the_picture_after_the_target_is_decoded() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/controls.mkv");
        let mut media = Decoder::open(&path).unwrap();
        // Just past the 56.028 s keyframe, as an arrow lands.
        let target = media.seek_begin(56.028 + 1e-6).unwrap();
        while !media.seek_step(target, Duration::ZERO).unwrap() {}
        media.seek_end();
        let landed = seconds(media.current.as_ref().unwrap().pts(), media.time_base);
        assert!((landed - 56.028).abs() < 1e-3, "{landed}");
        assert!(
            media.pending.len() <= 2,
            "{} pictures decoded past the target before resuming",
            media.pending.len()
        );
    }

    #[test]
    fn a_seek_replacing_one_in_flight_keeps_the_clock_held_and_restores_the_first_state() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/controls.mkv");
        let mut media = Decoder::open(&path).unwrap();
        media.audio.pause(false);
        let first = media.seek_begin(55.0).unwrap();
        media.seek_step(first, Duration::ZERO).unwrap();
        let second = media.seek_begin(15.0).unwrap();
        assert!(media.audio.paused(), "the replaced seek let the clock run");
        while !media.seek_step(second, Duration::ZERO).unwrap() {}
        media.seek_end();
        assert!(!media.audio.paused());
    }

    #[test]
    fn a_seek_in_one_packet_slices_lands_where_one_call_does() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/controls.mkv");
        let mut whole = Decoder::open(&path).unwrap();
        let mut sliced = Decoder::open(&path).unwrap();
        for paused in [false, true] {
            whole.audio.pause(paused);
            sliced.audio.pause(paused);
            for t in [15.0, 55.0, 100.0] {
                whole.seek(t).unwrap();
                let target = sliced.seek_begin(t).unwrap();
                assert!(sliced.audio.paused());
                let mut slices = 1;
                while !sliced.seek_step(target, Duration::ZERO).unwrap() {
                    slices += 1;
                }
                sliced.seek_end();
                assert!(slices > 10, "at {t}s the seek took {slices} slices");
                assert_eq!(sliced.audio.paused(), paused);
                assert_eq!(
                    snapshot(whole.current.as_ref().unwrap()),
                    snapshot(sliced.current.as_ref().unwrap()),
                    "at {t}s"
                );
                // Frame threads finish pictures at their own pace: how many after the target
                // came out by the stop differs, never which ones.
                let pts = |d: &Decoder| d.pending.iter().map(Frame::pts).collect::<Vec<_>>();
                let (a, b) = (pts(&whole), pts(&sliced));
                let n = a.len().min(b.len());
                assert!(n > 0 && a[..n] == b[..n], "at {t}s: {a:?} {b:?}");
                if paused {
                    assert_eq!(whole.audio.clock(), sliced.audio.clock());
                }
            }
        }
    }

    #[test]
    fn skipping_pre_target_audio_during_seek_preserves_exact_samples() {
        for (rel, times, expect_skip_eligible) in [
            (
                "../../test-data/matrix-av1-aac.mkv",
                [1.5].as_slice(),
                false,
            ),
            (
                "../../test-data/matrix-h264-ac3.mkv",
                [1.5].as_slice(),
                false,
            ),
            (
                "../../test-data/matrix-h264-eac3.mkv",
                [1.5].as_slice(),
                false,
            ),
            (
                "../../test-data/matrix-h264-flac.mkv",
                [1.5].as_slice(),
                true,
            ),
            (
                "../../test-data/matrix-h264-libopus.mkv",
                [1.5].as_slice(),
                false,
            ),
            ("../../test-data/mp4-mp3.mp4", [1.0].as_slice(), false),
            ("../../test-data/mp4-alac.mp4", [1.0].as_slice(), true),
            ("../../test-data/pcm16be.mka", [1.0].as_slice(), true),
            ("../../test-data/ts-mpeg2-mp2.ts", [1.5].as_slice(), false),
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
            let mut fast = Decoder::open(&path).unwrap();
            let mut full = Decoder::open(&path).unwrap();
            full.disable_seek_skip = true;
            fast.audio.enable_test_buffer();
            full.audio.enable_test_buffer();
            fast.audio.pause(true);
            full.audio.pause(true);
            for &t in times {
                fast.seek(t).unwrap();
                full.seek(t).unwrap();
                if expect_skip_eligible {
                    assert!(
                        fast.audio_decoder
                            .as_ref()
                            .unwrap()
                            .seek_priming_seconds()
                            .is_some(),
                        "{rel} should opt into bounded pre-target audio skip"
                    );
                }
                fast.advance(t + 0.5).unwrap();
                full.advance(t + 0.5).unwrap();
                let a = fast.audio.control().test_queued_samples();
                let b = full.audio.control().test_queued_samples();
                let n = a.len().min(b.len());
                assert!(n >= 9_600, "{rel} at {t}s produced only {n} shared samples");
                assert_eq!(a[..n], b[..n], "{rel} at {t}s audio sample parity mismatch");
            }
        }
    }

    #[test]
    fn reused_subtitle_lookback_demux_matches_fresh_lookback_across_seeks() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subtitles.mkv");
        let mut reused = Decoder::open(&path).unwrap();
        let sub_idx = reused
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Subtitle)
            .map(|s| s.index)
            .expect("subtitle stream in fixture");
        reused.choose_subtitle(Some(sub_idx)).unwrap();
        reused.audio.pause(true);
        for t in [1.0, 3.0, 2.0] {
            reused.seek(t).unwrap();
            reused.maybe_recover_subtitles(t);
            assert!(
                reused.subtitle_lookback_demux.is_some(),
                "lookback demux should stay open after seek to {t}s"
            );
            let mut fresh = Decoder::open(&path).unwrap();
            fresh.choose_subtitle(Some(sub_idx)).unwrap();
            fresh.audio.pause(true);
            fresh.seek(t).unwrap();
            fresh.maybe_recover_subtitles(t);
            let reused_times: Vec<_> = reused
                .subtitle_cues
                .iter()
                .map(|c| (c.start, c.end, c.text.clone()))
                .collect();
            let fresh_times: Vec<_> = fresh
                .subtitle_cues
                .iter()
                .map(|c| (c.start, c.end, c.text.clone()))
                .collect();
            assert_eq!(reused_times, fresh_times, "cues mismatch at {t}s");
        }
    }
}

#[cfg(test)]
mod seek_stats_tests {
    use super::*;

    #[test]
    fn seek_line_reports_times_from_the_command_and_both_packet_counts() {
        let received = Instant::now();
        let mut stats = SeekStats {
            time: 225.325,
            first_picture: Some(received + Duration::from_micros(12_340)),
            packets: 240,
            discarded: 96,
        };
        let done = received + Duration::from_millis(4300);
        assert_eq!(
            stats.line(received, done),
            "rpv: busca=225.325 previa=12.3 destino=4300.0 pacotes=240 descartados=96"
        );
        stats.first_picture = None;
        assert_eq!(
            stats.line(received, done),
            "rpv: busca=225.325 previa=- destino=4300.0 pacotes=240 descartados=96"
        );
    }

    #[test]
    fn seek_counts_every_video_packet_as_delivered_or_discarded() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/controls.mkv");
        let mut fast = Decoder::open(&path).unwrap();
        let mut full = Decoder::open(&path).unwrap();
        full.disable_seek_skip = true;
        for t in [15.0, 55.0] {
            fast.seek(t).unwrap();
            full.seek(t).unwrap();
            let (fast, full) = (
                fast.seek_stats.take().unwrap(),
                full.seek_stats.take().unwrap(),
            );
            assert_eq!(fast.time, t);
            assert!(fast.first_picture.is_some());
            assert!(full.packets > 0);
            assert_eq!(full.discarded, 0);
            // Frame threads finish the horizon picture at their own pace, up to one packet per
            // thread (8 in a seek) apart.
            let counted = fast.packets + fast.discarded;
            assert!(
                counted.abs_diff(full.packets) <= 8,
                "at {t}s: {counted} vs {}",
                full.packets
            );
        }
    }
}

#[cfg(test)]
mod cadence_tests {
    use super::*;
    use std::sync::atomic::AtomicU8;

    /// Every picture the decoder queues, with its time and reduced luma.
    fn drain(p: &mut Decoder) -> Vec<(f64, Vec<u8>)> {
        let tb = p.time_base;
        let mut out = Vec::new();
        let mut time = 0.0;
        while !p.eof || !p.pending.is_empty() {
            p.pump(time, false, 16).unwrap();
            for frame in p.pending.drain(..) {
                let Frame::Cpu(f) = &frame else {
                    panic!("software pictures expected")
                };
                out.push((seconds(f.pts, tb), crate::cadence::reduce(f).unwrap()));
            }
            time += 0.05;
            assert!(time < 120.0, "the sample never ended");
        }
        out
    }

    #[test]
    #[ignore = "needs the portao2 samples in target/imagem3"]
    fn cadence_dedup_retimes_the_shurato_sample_to_even_steps() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/imagem3/portao2/amostras-bruto");
        let path = dir.join("shurato-como-esta.mkv");
        let gate = crate::cadence::gate(&path).unwrap();
        let mut p = Decoder::open(&path).unwrap();
        p.set_cadence(Arc::new(AtomicU8::new(crate::cadence::YES)), gate.step);
        let start = std::time::Instant::now();
        let ours = drain(&mut p);
        let seconds = start.elapsed().as_secs_f64();
        let step = 1.25 * gate.step;
        let steps: Vec<f64> = ours.windows(2).map(|w| w[1].0 - w[0].0).collect();
        let worst = steps.iter().map(|s| (s - step).abs()).fold(0.0, f64::max);
        let end = p.duration().unwrap().as_secs_f64();
        let last = ours.last().unwrap().0;
        let theirs = drain(&mut Decoder::open(&dir.join("shurato-sem-repetido.mkv")).unwrap());
        let same = ours
            .iter()
            .zip(&theirs)
            .filter(|(a, b)| crate::cadence::difference(&a.1, &b.1) < 1.0)
            .count();
        eprintln!(
            "cadence sample: {} pictures, step {:.3} ms, worst {:.3} ms off, last {last:.3} s, \
             end {end:.3} s, {same} of {} match ffmpeg, {seconds:.1} s to decode",
            ours.len(),
            step * 1e3,
            worst * 1e3,
            theirs.len()
        );
        assert!((715..=725).contains(&ours.len()), "{} pictures", ours.len());
        assert!(worst <= 0.001, "a step {worst} s away from {step}");
        assert!(
            end - last >= 0.0 && end - last <= step + 0.001,
            "last {last} end {end}"
        );
    }
}

#[cfg(test)]
mod resume_eof_tests {
    use super::*;
    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(name)
    }
    #[test]
    fn drained_file_without_container_duration_has_a_finite_end() {
        let mut p = Decoder::open(&fixture("no-duration.mkv")).unwrap();
        assert!(p.demux.duration().is_none());
        p.advance(10.0).unwrap();
        assert!(p.eof);
        assert!((1.9..2.1).contains(&p.duration().unwrap().as_secs_f64()));
    }

    #[test]
    fn unknown_duration_includes_audio_that_outlasts_video() {
        let mut p = Decoder::open(&fixture("audio-tail.mkv")).unwrap();
        p.advance(10.0).unwrap();
        assert!(p.eof);
        assert!((3.0..3.1).contains(&p.duration().unwrap().as_secs_f64()));
    }
    #[test]
    fn restoring_a_file_restores_track_indices_and_position() {
        let mut p = Decoder::open(&fixture("matrix-h264-aac.mkv")).unwrap();
        p.restore(&crate::controls::Position {
            path: fixture("matrix-h264-aac.mkv"),
            seconds: 0.5,
            audio_idx: 1,
            sub_idx: 3,
            up_next: false,
        })
        .unwrap();
        assert_eq!(p.audio_index, Some(1));
        assert_eq!(p.subtitle_index, Some(3));
        // The simulated clock keeps running on wall time, so a loaded test host can only push it later.
        let clock = p.audio.clock();
        assert!((0.4..2.0).contains(&clock), "restored clock {clock}");
    }
    #[test]
    fn a_chosen_track_is_selected_directly_and_a_wrong_kind_is_refused() {
        let mut p = Playback::open(&fixture("matrix-h264-aac.mkv")).unwrap();
        p.select_subtitle(Some(3)).unwrap();
        assert_eq!(p.subtitle_index, Some(3));
        p.select_subtitle(None).unwrap();
        assert_eq!(p.subtitle_index, None);
        p.select_audio(1).unwrap();
        assert_eq!(p.audio_index, Some(1));
        // The video stream is neither audio nor subtitle.
        assert!(p.select_subtitle(Some(0)).is_err());
        assert!(p.select_audio(0).is_err());
        assert_eq!((p.audio_index, p.subtitle_index), (Some(1), None));
    }
    #[test]
    fn sidecars_follow_language_and_cycle_before_none() {
        let dir = std::env::temp_dir().join(format!("rpv-languages-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("ep.ogv");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ogg/a.ogv"),
            &video,
        )
        .unwrap();
        for (lang, text) in [("en", "English"), ("pt-BR", "Português")] {
            std::fs::write(
                dir.join(format!("ep.{lang}.srt")),
                format!("1\n00:00:00,000 --> 00:00:05,000\n{text}\n"),
            )
            .unwrap();
        }
        std::fs::write(dir.join("ep.por.srt"), "").unwrap();
        let prefs = crate::tracks::Preferences {
            subtitle: vec!["pt".into(), "en".into()],
            ..Default::default()
        };
        let mut playback = Playback::open_with(&video, &prefs).unwrap();
        assert_eq!(playback.subtitle(1.0), "Português");
        playback.cycle_subtitle().unwrap();
        assert_eq!(playback.subtitle(1.0), "English");
        playback.subtitles_visible = false;
        let selected = playback.saved_subtitle();
        let mut reopened = Playback::open_with(&video, &prefs).unwrap();
        reopened.restore_subtitle(selected);
        assert!(!reopened.subtitles_visible);
        reopened.subtitles_visible = true;
        assert_eq!(reopened.subtitle(1.0), "English");
        playback.subtitles_visible = true;
        playback.cycle_subtitle().unwrap();
        assert!(!playback.sidecar_shown && playback.subtitle_index.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn the_subtitle_file_beside_the_video_is_a_track_of_its_own() {
        let dir = std::env::temp_dir().join(format!("rpv-sidecar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("ep.mkv");
        std::fs::copy(fixture("matrix-h264-aac.mkv"), &video).unwrap();
        std::fs::write(
            dir.join("ep.srt"),
            "1\n00:00:00,000 --> 00:00:05,000\nde fora\n",
        )
        .unwrap();
        let mut p = Playback::open(&video).unwrap();
        // It shows from the start, plain text, whatever embedded track the file chose.
        assert!(p.has_sidecar() && p.sidecar_shown);
        assert_eq!(p.subtitle(1.0), "de fora");
        assert!(p.plain_subtitles() && !p.rich_subtitles());
        // An embedded pick replaces it; showing it again stops the embedded track.
        p.select_subtitle(Some(3)).unwrap();
        assert!(!p.sidecar_shown);
        assert_ne!(p.subtitle(1.0), "de fora");
        let before = p.subtitle_revision();
        p.show_sidecar().unwrap();
        assert!(p.sidecar_shown);
        assert_eq!(p.subtitle_index, None);
        assert_ne!(p.subtitle_revision(), before);
        assert_eq!(p.subtitle(1.0), "de fora");
        // `j`: the file, then none, then each embedded track, then the file again.
        p.cycle_subtitle().unwrap();
        assert!(!p.sidecar_shown);
        assert_eq!(p.subtitle_index, None);
        let embedded: Vec<u32> = p
            .demux
            .streams()
            .iter()
            .filter(|s| s.kind == StreamKind::Subtitle)
            .map(|s| s.index)
            .collect();
        for index in &embedded {
            p.cycle_subtitle().unwrap();
            assert_eq!((p.sidecar_shown, p.subtitle_index), (false, Some(*index)));
        }
        p.cycle_subtitle().unwrap();
        assert!(p.sidecar_shown);
        // A file without one refuses it.
        let mut plain = Playback::open(&fixture("matrix-h264-aac.mkv")).unwrap();
        assert!(!plain.has_sidecar() && !plain.sidecar_shown);
        assert!(plain.show_sidecar().is_err());
        drop(p);
        std::fs::remove_dir_all(&dir).ok();
    }
    #[test]
    fn a_file_opens_with_the_languages_it_is_given() {
        let prefer = |subtitle: &str| crate::tracks::Preferences {
            audio: vec!["jpn".into()],
            subtitle: vec![subtitle.into()],
        };
        let path = fixture("matrix-h264-aac.mkv");
        assert_eq!(
            Playback::open_with(&path, &prefer("ara"))
                .unwrap()
                .subtitle_index,
            Some(3)
        );
        assert_eq!(
            Playback::open_with(&path, &prefer("pt"))
                .unwrap()
                .subtitle_index,
            Some(2)
        );
    }
}

#[cfg(test)]
mod mp4_corruption_tests {
    use super::*;
    #[test]
    fn broken_aac_packet_does_not_stop_later_video() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let mut demux = rpv_mp4::Mp4Demuxer::open(&source).unwrap();
        let mut seen = 0;
        let bad = loop {
            let p = demux.read_packet().unwrap().unwrap();
            if p.stream == 1 {
                seen += 1;
                if seen == 20 {
                    break p.data;
                }
            }
        };
        let mut bytes = std::fs::read(source).unwrap();
        let at = bytes.windows(bad.len()).position(|w| w == bad).unwrap();
        bytes[at..at + bad.len()].fill(0xff);
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/corrupt-aac-{}.mp4",
            std::process::id()
        ));
        std::fs::write(&path, bytes).unwrap();
        let mut p = Decoder::open(&path).unwrap();
        let result = p.advance(10.0);
        std::fs::remove_file(path).unwrap();
        result.expect("one corrupt packet must not terminate playback");
        assert!(p.eof);
        assert!(seconds(p.current.as_ref().unwrap().pts(), p.time_base) > 1.9);
    }
}

#[cfg(test)]
#[path = "playback_sample_tests.rs"]
mod sample_tests;
#[cfg(test)]
#[path = "playback_start_tests.rs"]
mod start_tests;

// A damaged compressed packet must not terminate subsequent audio/video playback.
fn recover_decode<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::Invalid(e)) => {
            eprintln!("rpv: skipping corrupt compressed packet: {e}");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod native_audio_tests {
    use super::*;

    /// A video file's streams plus a DSD file's audio as stream 100, interleaved by time.
    /// The player needs a video stream, and no video container can carry DSD.
    pub(crate) struct WithDsd {
        video: Box<dyn Demuxer>,
        dsd: Box<dyn Demuxer>,
        streams: Vec<StreamInfo>,
        next: [Option<Packet>; 2],
    }
    impl WithDsd {
        pub(crate) fn open(video: &Path, dsd: &Path) -> Self {
            let video = crate::playback_source::open(video).unwrap().demux;
            let dsd = crate::playback_source::open(dsd).unwrap().demux;
            let mut streams = video.streams().to_vec();
            let mut audio = dsd.streams()[0].clone();
            audio.index = 100;
            streams.retain(|s| s.kind == StreamKind::Video);
            streams.push(audio);
            Self {
                video,
                dsd,
                streams,
                next: [None, None],
            }
        }
        fn time(&self, which: usize) -> Option<f64> {
            let packet = self.next[which].as_ref()?;
            let stream = self.streams.iter().find(|s| s.index == packet.stream)?;
            Some(seconds(
                packet.pts.or(packet.dts).unwrap_or(0),
                stream.time_base,
            ))
        }
    }
    impl Demuxer for WithDsd {
        fn streams(&self) -> &[StreamInfo] {
            &self.streams
        }
        fn attachments(&self) -> &[Attachment] {
            &[]
        }
        fn duration(&self) -> Option<Duration> {
            self.dsd.duration()
        }
        fn audio_coding(&self, _stream: u32) -> AudioCoding {
            self.dsd.audio_coding(0)
        }
        fn read_packet(&mut self) -> Result<Option<Packet>> {
            while self.next[0].is_none() {
                match self.video.read_packet()? {
                    Some(p) if self.streams.iter().any(|s| s.index == p.stream) => {
                        self.next[0] = Some(p)
                    }
                    Some(_) => (),
                    None => break,
                }
            }
            if self.next[1].is_none() {
                self.next[1] = self.dsd.read_packet()?.map(|mut p| {
                    p.stream = 100;
                    p
                });
            }
            let which = match (self.time(0), self.time(1)) {
                (Some(v), Some(a)) => usize::from(a < v),
                (Some(_), None) => 0,
                _ => 1,
            };
            Ok(self.next[which].take())
        }
        fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
            self.next = [None, None];
            self.video.seek(to, mode)?;
            self.dsd.seek(to, mode)
        }
    }

    /// The player decoder of `video` with `dsd`'s audio selected, converting to a 48 kHz
    /// stereo device without opening one.
    pub(crate) fn with_dsd(video: &Path, dsd: &Path) -> Decoder {
        let mut media = Decoder::open(video).unwrap();
        media.demux = Box::new(WithDsd::open(video, dsd));
        let info = media.demux.streams().last().unwrap().clone();
        media.audio_decoder =
            Some(AudioDecoder::from_demux(&info, media.demux.as_ref(), true).unwrap());
        media.audio_index = Some(info.index);
        media.audio_time_base = info.time_base;
        media.audio.simulated = false;
        media.audio.rate = 48_000;
        media.audio.channels = 2;
        media
    }

    pub(crate) fn fixture(path: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
    }

    #[test]
    fn theora_holds_at_sixty_hz_from_the_first_frame() {
        let mut media = Decoder::open(&fixture("tests/fixtures/ogg/a.ogv")).unwrap();
        let mut picture = loop {
            let packet = media.demux.read_packet().unwrap().unwrap();
            if media.prepare_video_packet(&packet).unwrap() {
                break packet;
            }
        };
        media.video_time_base = Rational { num: 1, den: 60 };
        media.time_base = media.video_time_base;
        picture.pts = Some(0);
        media.decode_video_packet(&picture).unwrap();
        assert!((media.decoded_end - 1.0 / 60.0).abs() < 1e-6);
        let repeat = Packet {
            pts: Some(1),
            dts: Some(1),
            data: Vec::new(),
            keyframe: false,
            ..picture.clone()
        };
        media.decode_video_packet(&repeat).unwrap();
        assert_eq!(media.pending.len(), 1);
        assert!((media.decoded_end - 2.0 / 60.0).abs() < 1e-6);
        picture.pts = Some(2);
        picture.dts = Some(2);
        media.decode_video_packet(&picture).unwrap();
        assert!((media.decoded_end - 0.05).abs() < 1e-6);
    }

    #[test]
    fn theora_holds_the_last_picture_for_repeat_packets() {
        for (file, end) in [
            ("tests/fixtures/ogg/a.ogv", 0.5),
            ("tests/fixtures/audio/container.ogg", 0.25),
        ] {
            let mut media = Decoder::open(&fixture(file)).unwrap();
            media.audio.pause(true);
            for tick in 0..=48 {
                media.advance(tick as f64 / 48.0).unwrap();
                if media.eof && media.pending.is_empty() {
                    break;
                }
            }
            assert!(media.eof && media.last_video_pts.is_some());
            assert!(
                (media.decoded_end - end).abs() < 1e-6,
                "{file} {}",
                media.decoded_end
            );
            assert!((media.last_video_pts.unwrap() + media.frame_step - end).abs() < 1e-6);
        }
    }

    #[test]
    #[cfg(not(feature = "ffmpeg"))]
    fn unsupported_preferred_audio_keeps_a_playable_alternative() {
        let path = fixture("tests/fixtures/ogg/a.ogv");
        let mut source = crate::playback_source::open(&path).unwrap();
        let mut mux = WithDsd::open(&path, &fixture("tests/fixtures/audio/aac.mka"));
        let mut bad = mux.streams.last().unwrap().clone();
        bad.index = 99;
        bad.language = Some("jpn".into());
        bad.channels = 6;
        bad.codec = Codec::Other("unavailable_audio".into());
        mux.streams.push(bad);
        let mut unsupported = mux.streams[0].clone();
        unsupported.index = 101;
        unsupported.codec = Codec::Other("unavailable".into());
        mux.streams.insert(0, unsupported);
        source.demux = Box::new(mux);
        let prefs = crate::tracks::Preferences {
            audio: vec!["ja".into()],
            subtitle: vec![],
        };
        let mut media = Decoder::from_source(&path, source, &prefs).unwrap();
        assert!(media.alternate_video);
        assert_eq!(media.audio_index, Some(100));
        media.choose_saved_tracks(&crate::controls::Position {
            path,
            seconds: 0.0,
            audio_idx: 99,
            sub_idx: -1,
            up_next: false,
        });
        assert_eq!(media.audio_index, Some(100));
        assert!(media.choose_audio(99).is_err());
        assert_eq!(media.audio_index, Some(100));
        media.advance(1.0).unwrap();
        assert!(media.decoded_audio_end > 0.1);
    }

    #[test]
    fn dsd64_decodes_natively_through_the_player_pump_to_its_end() {
        let dsd = fixture("../rpv-dsd/tests/data/stereo-lsbf.dsf");
        let mut media = with_dsd(&fixture("tests/fixtures/ogg/a.ogv"), &dsd);
        assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
        media.advance(3.0).unwrap();
        assert!(media.eof);
        assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
        // 21168 samples at 352.8 kHz: every packet was decoded.
        assert!(
            (media.decoded_audio_end - 0.06).abs() < 1e-6,
            "{}",
            media.decoded_audio_end
        );
    }

    #[test]
    fn old_ape_decodes_natively_through_the_player_pump_to_its_end() {
        let ape = fixture("../rpv-ape/tests/data/old/v3800-c2000.ape");
        let mut media = with_dsd(&fixture("tests/fixtures/ogg/a.ogv"), &ape);
        assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
        media.advance(3.0).unwrap();
        assert!(media.eof);
        assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
        // Two frames of 9216 samples at 44.1 kHz: every packet was decoded.
        let end = 18432.0 / 44100.0;
        assert!(
            (media.decoded_audio_end - end).abs() < 1e-6,
            "{}",
            media.decoded_audio_end
        );
    }

    #[test]
    fn aac_ltp_decodes_natively_through_the_player_pump_to_its_end() {
        let ltp = fixture("../rpv-aac/tests/data/family/ltp-short.m4a");
        let mut media = with_dsd(&fixture("tests/fixtures/ogg/a.ogv"), &ltp);
        assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
        media.advance(3.0).unwrap();
        assert!(media.eof);
        assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
        // 19 frames of 1024 samples at 48 kHz, FFmpeg's length: every packet was decoded.
        let end = 19456.0 / 48000.0;
        assert!(
            (media.decoded_audio_end - end).abs() < 1e-6,
            "{}",
            media.decoded_audio_end
        );
    }

    /// CPU seconds this thread has used, from `/proc/thread-self/stat`.
    fn thread_cpu() -> f64 {
        let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
        let fields: Vec<&str> = stat.rsplit_once(") ").unwrap().1.split(' ').collect();
        let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
        ticks as f64 / 100.0
    }

    /// The player's cost for DSD64: demux, DSD conversion and the 352.8 to 48 kHz converter.
    /// Make the file with `crates/rpv-dsd/tests/data/generate.py --long 60 <file>`.
    #[test]
    #[ignore = "set RPV_DSD_LONG to a long DSD64 DSF"]
    fn long_dsd64_cpu_cost() {
        let path = std::path::PathBuf::from(std::env::var_os("RPV_DSD_LONG").unwrap());
        let mut media = with_dsd(&fixture("tests/fixtures/ogg/a.ogv"), &path);
        let (cpu, wall) = (thread_cpu(), std::time::Instant::now());
        let mut time = 0.0;
        while !media.eof {
            time += 1.0;
            media.advance(time).unwrap();
        }
        let (cpu, wall) = (thread_cpu() - cpu, wall.elapsed().as_secs_f64());
        let seconds = media.decoded_audio_end;
        assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
        // Decoding alone, without the device-rate converter.
        let mut demux = crate::playback_source::open(&path).unwrap().demux;
        let info = demux.streams()[0].clone();
        let mut decoder = AudioDecoder::from_demux(&info, demux.as_ref(), true).unwrap();
        let decode_cpu = thread_cpu();
        let mut samples = 0usize;
        while let Some(packet) = demux.read_packet().unwrap() {
            decoder.send(&packet, None).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                samples += frame.samples.len();
            }
        }
        let decode_cpu = thread_cpu() - decode_cpu;
        eprintln!(
            "DSD64: {seconds:.2} s of audio; player path {cpu:.2} s CPU ({:.2}% of one core in \
             real time, wall {wall:.2} s); DSD conversion alone {decode_cpu:.2} s CPU ({:.2}%), \
             {samples} samples",
            100.0 * cpu / seconds,
            100.0 * decode_cpu / seconds,
        );
        assert!(seconds > 59.0);
        assert_eq!(samples, (seconds * 352_800.0).round() as usize * 2);
    }

    #[test]
    fn native_container_audio_survives_seek_restore_and_eof() {
        let root =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        // The FLV and ASF fixtures' videos are Sorenson H.263 and WMV2, which only FFmpeg
        // decodes.
        for extension in ["ts", "vob", "avi", "flv", "asf", "ogg"]
            .into_iter()
            .filter(|e| cfg!(feature = "ffmpeg") || !matches!(*e, "flv" | "asf"))
        {
            let path = root.join(format!("container.{extension}"));
            let mut media = Decoder::open(&path).unwrap();
            let index = media.audio_index.expect(extension);
            assert_eq!(
                media.audio_decoder.as_ref().unwrap().backend(),
                "native",
                "{extension}"
            );
            media.seek(0.1).unwrap();
            assert_eq!(media.audio_index, Some(index), "{extension}");
            assert_eq!(
                media.audio_decoder.as_ref().unwrap().backend(),
                "native",
                "{extension}"
            );
            media
                .restore(&crate::controls::Position {
                    path: path.clone(),
                    seconds: 0.0,
                    audio_idx: index as i32,
                    sub_idx: -1,
                    up_next: false,
                })
                .unwrap();
            media.advance(3.0).unwrap();
            assert!(media.eof, "{extension}");
            assert!(
                media.decoded_audio_end >= 0.2,
                "{extension}: no decoded audio tail"
            );
            assert_eq!(
                media.audio_decoder.as_ref().unwrap().backend(),
                "native",
                "{extension}"
            );
        }
    }

    #[test]
    fn native_audio_survives_open_seek_restore_and_track_changes() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/audio/player.mkv");
        let mut media = Decoder::open(&path).unwrap();
        assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
        media.advance(0.0).unwrap();
        let tracks: Vec<_> = media
            .demux
            .streams()
            .iter()
            .filter(|stream| stream.kind == StreamKind::Audio)
            .map(|stream| stream.index)
            .collect();
        assert_eq!(tracks.len(), 3);
        for index in tracks {
            media.select_audio(index).unwrap();
            assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
            media.seek(1.0).unwrap();
            assert_eq!(media.audio_index, Some(index));
            assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
            assert!(media.audio.clock() >= 1.0);
            media
                .restore(&crate::controls::Position {
                    path: path.clone(),
                    seconds: 0.0,
                    audio_idx: index as i32,
                    sub_idx: -1,
                    up_next: false,
                })
                .unwrap();
            assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
            media.advance(3.0).unwrap();
            assert!(media.eof);
        }
    }
}

#[cfg(test)]
mod ogg_chain_tests {
    use super::*;
    pub(super) fn chain(names: &[&str]) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ogg-player-tests");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(format!(
            "{}-{}.ogv",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut bytes = Vec::new();
        for name in names {
            bytes.extend(
                std::fs::read(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fixtures/ogg")
                        .join(name),
                )
                .unwrap(),
            );
        }
        std::fs::write(&path, bytes).unwrap();
        path
    }
    fn record(frame: &Frame, tb: Rational) -> (f64, u32, String) {
        let Frame::Cpu(cpu) = frame else {
            panic!("CPU-only Ogg fixture");
        };
        let pixels: Vec<u8> = cpu
            .planes
            .iter()
            .flat_map(|plane| plane.data.iter().copied())
            .collect();
        (
            seconds(frame.pts(), tb),
            frame.width(),
            rpv_core::md5::md5_hex(&pixels),
        )
    }
    #[test]
    fn ogg_links_follow_codec_rate_channels_and_video_time_base_changes() {
        let path = chain(&["a.ogv", "b.ogv", "c.ogv"]);
        let mut media = Decoder::open(&path).unwrap();
        let index = media
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .index;
        media.select_audio(index).unwrap();
        let mut frames = Vec::new();
        if let Some(frame) = media.current.take() {
            frames.push(record(&frame, media.time_base));
        }
        for _ in 0..1000 {
            media.pump(10.0, false, 1).unwrap();
            while let Some(frame) = media.pending.pop_front() {
                frames.push(record(&frame, media.time_base));
            }
            if media.eof {
                break;
            }
        }
        assert!(media.eof);
        assert_eq!(
            frames.len(),
            14,
            "video from a later link was lost (FFmpeg:4+6+4 frames)"
        );
        assert!(
            frames.windows(2).all(|w| w[1].0 > w[0].0),
            "video timeline did not advance across links"
        );
        assert!(frames.iter().any(|(_, width, _)| *width == 80));
        let expected = [
            0.0,
            0.1,
            0.2,
            0.3,
            0.5,
            7.0 / 12.0,
            8.0 / 12.0,
            9.0 / 12.0,
            10.0 / 12.0,
            11.0 / 12.0,
            1.0,
            1.1,
            1.2,
            1.3,
        ];
        for ((pts, _, _), expected) in frames.iter().zip(expected) {
            assert!((pts - expected).abs() < 1e-8, "PTS {pts} vs {expected}");
        }
        let mut expected_hashes = Vec::new();
        for name in ["a.framemd5", "b.framemd5", "c.framemd5"] {
            let text = std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/ogg")
                    .join(name),
            )
            .unwrap();
            expected_hashes.extend(
                text.lines()
                    .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
                    .map(|line| line.rsplit(',').next().unwrap().trim().to_owned()),
            );
        }
        assert_eq!(
            frames.iter().map(|(_, _, hash)| hash).collect::<Vec<_>>(),
            expected_hashes.iter().collect::<Vec<_>>(),
            "pixels changed across chained headers"
        );
        let audio = media
            .demux
            .streams()
            .iter()
            .find(|s| Some(s.index) == media.audio_index)
            .unwrap();
        assert_eq!(
            audio.codec,
            Codec::Opus,
            "audio selection did not follow the new link"
        );
        assert_eq!(audio.channels, 2);
        assert!(
            media.decoded_audio_end > 1.49,
            "audio stopped at an earlier link"
        );
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn ogg_seek_from_a_changed_link_back_to_the_first_rebuilds_both_decoders() {
        let path = chain(&["a.ogv", "b.ogv", "c.ogv"]);
        let mut media = Decoder::open(&path).unwrap();
        media.seek(1.2).unwrap();
        let audio = media
            .demux
            .streams()
            .iter()
            .find(|s| Some(s.index) == media.audio_index)
            .unwrap();
        assert_eq!(audio.codec, Codec::Opus);
        media.seek(0.2).unwrap();
        let audio = media
            .demux
            .streams()
            .iter()
            .find(|s| Some(s.index) == media.audio_index)
            .unwrap();
        assert_eq!(audio.codec, Codec::Vorbis);
        assert_eq!(audio.sample_rate, 48000);
        assert_eq!(media.current.as_ref().unwrap().width(), 64);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod ogg_tail_tests {
    use super::*;
    #[test]
    fn an_audio_only_chained_tail_obeys_read_ahead_and_keeps_commands_responsive() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut bytes = std::fs::read(root.join("tests/fixtures/ogg/a.ogv")).unwrap();
        let opus = std::fs::read(root.join("../rpv-opus/tests/data/trim.opus")).unwrap();
        for _ in 0..3 {
            bytes.extend_from_slice(&opus);
        }
        let path = ogg_chain_tests::chain(&[]);
        std::fs::write(&path, bytes).unwrap();
        let mut media = Decoder::open(&path).unwrap();
        media.audio.pause(true);
        for _ in 0..16 {
            media.fill_one(false).unwrap();
            if media.pending.pop_front().is_none() {
                break;
            }
        }
        assert!(!media.eof, "one fill consumed the entire audio-only tail");
        assert!(media.decoded_audio_end > 0.5);
        assert!(
            media.decoded_audio_end <= 2.1,
            "audio read-ahead grew to {}s",
            media.decoded_audio_end
        );
        media.seek(0.1).unwrap();
        assert!(media.audio.clock() >= 0.1);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod audio_ahead_tests {
    use super::*;

    #[test]
    fn unselected_tail_cannot_drain_under_backpressure() {
        struct LongTail(usize);
        impl Demuxer for LongTail {
            fn streams(&self) -> &[StreamInfo] {
                &[]
            }
            fn attachments(&self) -> &[Attachment] {
                &[]
            }
            fn duration(&self) -> Option<Duration> {
                None
            }
            fn seek(&mut self, _: Duration, _: SeekMode) -> Result<()> {
                unreachable!()
            }
            fn read_packet(&mut self) -> Result<Option<Packet>> {
                self.0 += 1;
                assert!(self.0 <= 4096);
                Ok(Some(Packet {
                    stream: 999,
                    pts: None,
                    dts: None,
                    duration: None,
                    keyframe: false,
                    data: vec![0; 2],
                }))
            }
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/late-audio.vob");
        let mut media = Decoder::open(&path).unwrap();
        media.pump(0.0, false, 1).unwrap();
        assert!(!media.pending.is_empty());
        media.decoded_audio_end = 0.0;
        media.demux = Box::new(LongTail(0));
        for _ in 0..3 {
            media.pump_for(0.0, false, 1, None, true, false).unwrap();
        }
        assert_eq!(media.read_ahead.0, 4096);
    }

    struct NoPacketReads;
    impl Demuxer for NoPacketReads {
        fn attachments(&self) -> &[Attachment] {
            &[]
        }
        fn streams(&self) -> &[StreamInfo] {
            &[]
        }
        fn duration(&self) -> Option<Duration> {
            None
        }
        fn seek(&mut self, _: Duration, _: SeekMode) -> Result<()> {
            unreachable!()
        }
        fn read_packet(&mut self) -> Result<Option<Packet>> {
            panic!("audio backpressure allowed another demux read");
        }
    }

    #[test]
    fn audio_ahead_does_not_starve_an_empty_video_reserve() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ogg/a.ogv");
        let mut media = Decoder::open(&path).unwrap();
        media.audio.pause(true);
        // A laced audio block can already cover more than the soft audio horizon
        // while reordered video still needs the next packet from the same cluster.
        media.decoded_audio_end = 1.3;
        media.pump(0.0, false, 1).unwrap();
        assert!(
            !media.pending.is_empty(),
            "audio backpressure starved video read-ahead"
        );
    }

    #[test]
    fn an_empty_video_reserve_still_has_a_hard_audio_limit() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ogg/a.ogv");
        let mut media = Decoder::open(&path).unwrap();
        media.audio.pause(true);
        media.decoded_audio_end = 2.3;
        media.demux = Box::new(NoPacketReads);
        media.pump(0.0, false, 1).unwrap();
        assert!(
            media.pending.is_empty(),
            "audio-only tails must remain bounded"
        );
        assert!(
            !media.eof,
            "the hard horizon should stop before reading packets"
        );
    }

    #[test]
    fn a_healthy_video_reserve_preserves_the_soft_audio_limit() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ogg/a.ogv");
        let mut media = Decoder::open(&path).unwrap();
        media.audio.pause(true);
        media.decoded_audio_end = 1.3;
        media.decoded_end = 0.6;
        media.demux = Box::new(NoPacketReads);
        media.pump(0.0, false, 1).unwrap();
        assert!(
            media.pending.is_empty(),
            "healthy video needs no audio extension"
        );
        assert!(!media.eof);
    }

    #[test]
    fn deferred_video_decodes_identical_first_frame_and_reports_no_device() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let prefs = Default::default();
        let mut eager = Decoder::open_with_options(&path, &prefs, false, None).unwrap();
        let mut lazy = Decoder::open_with_options(&path, &prefs, true, None).unwrap();
        assert!(!lazy.has_device());
        assert!(lazy.video.as_ref().is_some_and(Video::is_deferred));
        eager.audio.pause(true);
        lazy.audio.pause(true);
        eager.advance(0.0).unwrap();
        lazy.advance(0.0).unwrap();
        assert!(lazy.video.as_ref().is_some_and(|v| !v.is_deferred()));
        let Frame::Cpu(f1) = eager.current.take().unwrap() else {
            panic!("expected cpu frame");
        };
        let Frame::Cpu(f2) = lazy.current.take().unwrap() else {
            panic!("expected cpu frame");
        };
        assert_eq!(f1.width, f2.width);
        assert_eq!(f1.height, f2.height);
        assert_eq!(f1.planes.len(), f2.planes.len());
        for (a, b) in f1.planes.iter().zip(f2.planes.iter()) {
            assert_eq!(a.stride, b.stride);
            assert_eq!(a.data, b.data);
        }
    }

    #[test]
    fn deferred_video_rejects_unsupported_codec_at_open() {
        let info = StreamInfo {
            index: 0,
            kind: StreamKind::Video,
            codec: Codec::Other("not-a-real-codec".into()),
            time_base: Rational { num: 1, den: 1000 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: Vec::new(),
            width: 64,
            height: 64,
            sample_rate: 0,
            channels: 0,
        };
        assert!(Video::new_deferred(&info).is_err());
    }

    #[test]
    #[ignore = "external Guin14 reproduction; set RPV_GUIN14 to the real episode"]
    fn real_guin14_audio_ahead_reproduction() {
        let path = std::env::var_os("RPV_GUIN14").expect("RPV_GUIN14 required");
        let mut media = Decoder::open(Path::new(&path)).unwrap();
        media.audio.pause(true);
        media.select_audio(1).unwrap();
        assert_eq!(media.audio_index, Some(1));
        media.seek(75.5).unwrap();
        media.pending.clear();
        let mut last = 0.0;
        for _ in 0..200 {
            media.pump(76.15, false, 1).unwrap();
            if let Some(frame) = media.pending.pop_front() {
                last = seconds(frame.pts(), media.time_base);
                if last >= 76.326 {
                    eprintln!(
                        "video reserve ready: pts={last:.6}, audio_end={:.6}",
                        media.decoded_audio_end
                    );
                    return;
                }
            } else {
                panic!(
                    "video reserve stalled: last={last:.6}, audio_end={:.6}, video_end={:.6}",
                    media.decoded_audio_end, media.decoded_end
                );
            }
        }
        panic!("did not reach target video frame: {last}");
    }
}
