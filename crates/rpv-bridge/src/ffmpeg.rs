//! Temporary FFmpeg demux/codec bridge. All exported media types belong to rpv-core.
use ffmpeg_sys_next as av;
use rpv_core::*;
use std::{
    ffi::{CStr, CString},
    path::Path,
    ptr, slice,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

fn check(code: i32) -> Result<()> {
    if code >= 0 {
        return Ok(());
    }
    let mut text = [0i8; 256];
    unsafe {
        av::av_strerror(code, text.as_mut_ptr(), text.len());
    }
    Err(Error::Invalid(
        unsafe { CStr::from_ptr(text.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    ))
}
unsafe fn bytes(data: *const u8, len: usize) -> Vec<u8> {
    if len == 0 || data.is_null() {
        vec![]
    } else {
        unsafe { slice::from_raw_parts(data, len) }.to_vec()
    }
}
unsafe fn tag(dict: *mut av::AVDictionary, key: &CStr) -> Option<String> {
    let e = unsafe { av::av_dict_get(dict, key.as_ptr(), ptr::null(), 0) };
    if e.is_null() {
        None
    } else {
        Some(
            unsafe { CStr::from_ptr((*e).value) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}
pub fn codec(name: &str) -> Codec {
    match name {
        "h264" => Codec::H264,
        "hevc" => Codec::Hevc,
        "av1" => Codec::Av1,
        "vp9" => Codec::Vp9,
        "vp8" => Codec::Vp8,
        "mpeg2video" => Codec::Mpeg2,
        "mpeg1video" => Codec::Mpeg1,
        "mpeg4" => Codec::Mpeg4Asp,
        "vc1" => Codec::Vc1,
        "theora" => Codec::Theora,
        "prores" => Codec::ProRes,
        "aac" => Codec::Aac,
        "ac3" => Codec::Ac3,
        "eac3" => Codec::Eac3,
        "dts" => Codec::Dts,
        "truehd" => Codec::TrueHd,
        "flac" => Codec::Flac,
        "opus" => Codec::Opus,
        "vorbis" => Codec::Vorbis,
        "mp2" => Codec::Mp2,
        "mp3" => Codec::Mp3,
        "alac" => Codec::Alac,
        "ass" | "ssa" => Codec::Ass,
        "subrip" | "srt" => Codec::Srt,
        "mov_text" => Codec::MovText,
        "hdmv_pgs_subtitle" => Codec::Pgs,
        "dvd_subtitle" => Codec::VobSub,
        "webvtt" => Codec::WebVtt,
        "dvb_subtitle" => Codec::DvbSub,
        "pcm_s16le" => Codec::Pcm,
        other => Codec::Other(other.into()),
    }
}
fn codec_name(codec: &Codec) -> &str {
    match codec {
        Codec::H264 => "h264",
        Codec::Hevc => "hevc",
        Codec::Av1 => "av1",
        Codec::Vp9 => "vp9",
        Codec::Vp8 => "vp8",
        Codec::Mpeg2 => "mpeg2video",
        Codec::Mpeg1 => "mpeg1video",
        Codec::Mpeg4Asp => "mpeg4",
        Codec::Vc1 => "vc1",
        Codec::Theora => "theora",
        Codec::ProRes => "prores",
        Codec::Aac => "aac",
        Codec::Ac3 => "ac3",
        Codec::Eac3 => "eac3",
        Codec::Dts => "dts",
        Codec::TrueHd => "truehd",
        Codec::Flac => "flac",
        Codec::Opus => "opus",
        Codec::Vorbis => "vorbis",
        Codec::Mp2 => "mp2",
        Codec::Mp3 => "mp3",
        Codec::Alac => "alac",
        Codec::Pcm => "pcm_s16le",
        Codec::Other(n) => n,
        _ => "unknown",
    }
}

pub struct BridgeDemuxer {
    ctx: *mut av::AVFormatContext,
    streams: Vec<StreamInfo>,
    video_metadata: std::collections::BTreeMap<u32, rpv_core::video_metadata::FrameMetadata>,
    attachments: Vec<Attachment>,
    /// Encoded cover pictures of attached-picture streams (ID3 `APIC`, FLAC `PICTURE`, `covr`).
    pictures: std::collections::BTreeMap<u32, Vec<u8>>,
}
// The context is uniquely owned and only used through &mut self after construction.
unsafe impl Send for BridgeDemuxer {}
impl BridgeDemuxer {
    /// Opens one Ogg link held in memory. FFmpeg still needs a path, so the bytes go to a unique
    /// temporary file that is unlinked as soon as the format context is open.
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        for _ in 0..128 {
            let path = std::env::temp_dir().join(format!(
                "rpv-bridge-{}-{}.tmp",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut file = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            };
            let opened = file
                .write_all(data)
                .map_err(Error::from)
                .and_then(|()| Self::open(&path));
            let _ = std::fs::remove_file(&path);
            return opened;
        }
        Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "temporary Ogg link path collision limit",
        )))
    }
    pub fn open(path: &Path) -> Result<Self> {
        let path = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| Error::Invalid("NUL in path".into()))?;
        let mut ctx = ptr::null_mut();
        unsafe {
            check(av::avformat_open_input(
                &mut ctx,
                path.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
            ))?;
        }
        let mut this = Self {
            ctx,
            streams: vec![],
            video_metadata: Default::default(),
            attachments: vec![],
            pictures: Default::default(),
        };
        unsafe {
            check(av::avformat_find_stream_info(ctx, ptr::null_mut()))?;
            for i in 0..(*ctx).nb_streams as usize {
                let s = &**(*ctx).streams.add(i);
                let p = &*s.codecpar;
                if p.codec_type == av::AVMediaType::AVMEDIA_TYPE_ATTACHMENT {
                    this.attachments.push(Attachment {
                        name: tag(s.metadata, c"filename").unwrap_or_default(),
                        mime: tag(s.metadata, c"mimetype").unwrap_or_default(),
                        data: std::sync::Arc::from(bytes(
                            p.extradata,
                            p.extradata_size.max(0) as usize,
                        )),
                    });
                    continue;
                }
                let kind = match p.codec_type {
                    av::AVMediaType::AVMEDIA_TYPE_VIDEO => StreamKind::Video,
                    av::AVMediaType::AVMEDIA_TYPE_AUDIO => StreamKind::Audio,
                    av::AVMediaType::AVMEDIA_TYPE_SUBTITLE => StreamKind::Subtitle,
                    _ => continue,
                };
                if kind == StreamKind::Video && s.disposition & av::AV_DISPOSITION_ATTACHED_PIC != 0
                {
                    this.pictures.insert(
                        i as u32,
                        bytes(s.attached_pic.data, s.attached_pic.size.max(0) as usize),
                    );
                } else if kind == StreamKind::Video {
                    this.video_metadata
                        .insert(i as u32, crate::frame_metadata::codecpar(p)?);
                }
                this.streams.push(StreamInfo {
                    index: i as u32,
                    kind,
                    codec: codec(
                        CStr::from_ptr(av::avcodec_get_name(p.codec_id))
                            .to_str()
                            .unwrap_or("unknown"),
                    ),
                    time_base: Rational {
                        num: s.time_base.num as i64,
                        den: s.time_base.den as i64,
                    },
                    language: tag(s.metadata, c"language"),
                    title: tag(s.metadata, c"title"),
                    default: s.disposition & av::AV_DISPOSITION_DEFAULT != 0,
                    forced: s.disposition & av::AV_DISPOSITION_FORCED != 0,
                    extradata: bytes(p.extradata, p.extradata_size.max(0) as usize),
                    width: p.width.max(0) as u32,
                    height: p.height.max(0) as u32,
                    sample_rate: p.sample_rate.max(0) as u32,
                    channels: p.ch_layout.nb_channels.max(0) as u16,
                });
            }
        }
        Ok(this)
    }
}
impl Demuxer for BridgeDemuxer {
    fn attached_picture(&self, stream: u32) -> Option<&[u8]> {
        self.pictures.get(&stream).map(Vec::as_slice)
    }
    fn video_metadata(&self, stream: u32) -> Option<rpv_core::video_metadata::FrameMetadata> {
        self.video_metadata.get(&stream).copied()
    }
    fn audio_coding(&self, stream: u32) -> AudioCoding {
        if !self
            .streams
            .iter()
            .any(|s| s.index == stream && s.kind == StreamKind::Audio)
        {
            return AudioCoding::default();
        }
        // Stream indices are the raw indices of this uniquely owned format context.
        unsafe {
            let p = &*(*(*(*self.ctx).streams.add(stream as usize))).codecpar;
            AudioCoding {
                block_align: p.block_align.max(0) as u32,
                bit_rate: p.bit_rate.max(0) as u64,
                bits_per_sample: p.bits_per_coded_sample.max(0) as u32,
            }
        }
    }
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }
    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }
    fn duration(&self) -> Option<Duration> {
        let d = unsafe { (*self.ctx).duration };
        (d >= 0).then(|| Duration::from_micros(d as u64))
    }
    fn start_time(&self) -> Option<Duration> {
        let start = unsafe { (*self.ctx).start_time };
        (start != av::AV_NOPTS_VALUE && start > 0).then(|| Duration::from_micros(start as u64))
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        unsafe {
            let mut p = av::av_packet_alloc();
            if p.is_null() {
                return Err(Error::Invalid("packet allocation failed".into()));
            }
            let code = av::av_read_frame(self.ctx, p);
            let result = if code == av::AVERROR_EOF {
                Ok(None)
            } else {
                check(code).map(|()| {
                    Some(Packet {
                        stream: (*p).stream_index as u32,
                        pts: ((*p).pts != av::AV_NOPTS_VALUE).then_some((*p).pts),
                        dts: ((*p).dts != av::AV_NOPTS_VALUE).then_some((*p).dts),
                        duration: ((*p).duration > 0).then_some((*p).duration),
                        keyframe: (*p).flags & av::AV_PKT_FLAG_KEY != 0,
                        data: bytes((*p).data, (*p).size.max(0) as usize),
                    })
                })
            };
            av::av_packet_free(&mut p);
            result
        }
    }
    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        unsafe {
            check(av::av_seek_frame(
                self.ctx,
                -1,
                to.as_micros().min(i64::MAX as u128) as i64,
                av::AVSEEK_FLAG_BACKWARD,
            ))
        }
    }
}
impl Drop for BridgeDemuxer {
    fn drop(&mut self) {
        unsafe { av::avformat_close_input(&mut self.ctx) }
    }
}

struct Decoder {
    ctx: *mut av::AVCodecContext,
    frame: *mut av::AVFrame,
}
unsafe impl Send for Decoder {}
impl Decoder {
    fn new(info: &StreamInfo) -> Result<Self> {
        Self::with_coding(info, AudioCoding::default())
    }
    fn with_coding(info: &StreamInfo, coding: AudioCoding) -> Result<Self> {
        let block_align = i32::try_from(coding.block_align)
            .map_err(|_| Error::Invalid("audio block alignment overflow".into()))?;
        let bit_rate = i64::try_from(coding.bit_rate)
            .map_err(|_| Error::Invalid("audio bitrate overflow".into()))?;
        unsafe {
            let name = CString::new(codec_name(&info.codec))
                .map_err(|_| Error::Invalid("codec name".into()))?;
            let desc = av::avcodec_descriptor_get_by_name(name.as_ptr());
            if desc.is_null() {
                return Err(Error::Unsupported(format!("codec {:?}", info.codec)));
            }
            let codec = av::avcodec_find_decoder((*desc).id);
            if codec.is_null() {
                return Err(Error::Unsupported("decoder not available".into()));
            }
            let ctx = av::avcodec_alloc_context3(codec);
            let frame = av::av_frame_alloc();
            let this = Self { ctx, frame };
            if ctx.is_null() || frame.is_null() {
                return Err(Error::Invalid("decoder allocation".into()));
            }
            (*ctx).thread_count = 4;
            (*ctx).width = info.width as i32;
            (*ctx).height = info.height as i32;
            (*ctx).sample_rate = info.sample_rate as i32;
            (*ctx).block_align = block_align;
            (*ctx).bit_rate = bit_rate;
            // FFmpeg refuses IMA WAV without its bit depth; the WAVE tag only exists at four.
            if info.codec == Codec::Other("adpcm_ima_wav".into()) {
                (*ctx).bits_per_coded_sample = 4;
            }
            // Monkey's Audio keeps its sample depth in the container header only.
            if info.codec == Codec::Other("ape".into()) {
                (*ctx).bits_per_coded_sample = i32::try_from(coding.bits_per_sample)
                    .map_err(|_| Error::Invalid("audio bit depth overflow".into()))?;
            }
            av::av_channel_layout_default(&mut (*ctx).ch_layout, info.channels as i32);
            (*ctx).pkt_timebase = av::AVRational {
                num: info.time_base.num as i32,
                den: info.time_base.den as i32,
            };
            if !info.extradata.is_empty() {
                (*ctx).extradata = av::av_mallocz(
                    info.extradata.len() + av::AV_INPUT_BUFFER_PADDING_SIZE as usize,
                ) as *mut u8;
                if (*ctx).extradata.is_null() {
                    return Err(Error::Invalid("extradata allocation".into()));
                }
                ptr::copy_nonoverlapping(
                    info.extradata.as_ptr(),
                    (*ctx).extradata,
                    info.extradata.len(),
                );
                (*ctx).extradata_size = info.extradata.len() as i32;
            }
            check(av::avcodec_open2(ctx, codec, ptr::null_mut()))?;
            Ok(this)
        }
    }
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        unsafe {
            let mut p = av::av_packet_alloc();
            if p.is_null() {
                return Err(Error::Invalid("packet allocation".into()));
            }
            let result = (|| {
                check(av::av_new_packet(
                    p,
                    pkt.data
                        .len()
                        .try_into()
                        .map_err(|_| Error::Invalid("oversize packet".into()))?,
                ))?;
                ptr::copy_nonoverlapping(pkt.data.as_ptr(), (*p).data, pkt.data.len());
                (*p).pts = pkt.pts.unwrap_or(av::AV_NOPTS_VALUE);
                (*p).dts = pkt.dts.unwrap_or(av::AV_NOPTS_VALUE);
                (*p).duration = pkt.duration.unwrap_or(0);
                check(av::avcodec_send_packet(self.ctx, p))
            })();
            av::av_packet_free(&mut p);
            result
        }
    }
    fn receive(&mut self) -> Result<bool> {
        unsafe {
            av::av_frame_unref(self.frame);
            let code = av::avcodec_receive_frame(self.ctx, self.frame);
            if code == av::AVERROR_EOF || code == -11 {
                Ok(false)
            } else {
                check(code).map(|()| true)
            }
        }
    }
    fn finish(&mut self) -> Result<()> {
        unsafe { check(av::avcodec_send_packet(self.ctx, ptr::null())) }
    }
    fn flush(&mut self) {
        unsafe { av::avcodec_flush_buffers(self.ctx) }
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            av::av_frame_free(&mut self.frame);
            av::avcodec_free_context(&mut self.ctx);
        }
    }
}

pub struct BridgeVideoDecoder(Decoder);
impl BridgeVideoDecoder {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        Decoder::new(info).map(Self)
    }
    pub fn finish(&mut self) -> Result<()> {
        self.0.finish()
    }
}
impl VideoDecoder for BridgeVideoDecoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        self.0.send(pkt)
    }
    fn flush(&mut self) {
        self.0.flush();
    }
    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        if !self.0.receive()? {
            return Ok(None);
        }
        unsafe {
            let f = &*self.0.frame;
            let (format, sx, sy, bytes_per) = match f.format {
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV420P as i32 => {
                    (PixelFormat::Yuv420p, 2, 2, 1)
                }
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV420P10LE as i32 => {
                    (PixelFormat::Yuv420p10, 2, 2, 2)
                }
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV422P as i32 => {
                    (PixelFormat::Yuv422p, 2, 1, 1)
                }
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV422P10LE as i32 => {
                    (PixelFormat::Yuv422p10, 2, 1, 2)
                }
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV444P as i32 => {
                    (PixelFormat::Yuv444p, 1, 1, 1)
                }
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV444P10LE as i32 => {
                    (PixelFormat::Yuv444p10, 1, 1, 2)
                }
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV420P12LE as i32 => {
                    (PixelFormat::Yuv420p12, 2, 2, 2)
                }
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV422P12LE as i32 => {
                    (PixelFormat::Yuv422p12, 2, 1, 2)
                }
                x if x == av::AVPixelFormat::AV_PIX_FMT_YUV444P12LE as i32 => {
                    (PixelFormat::Yuv444p12, 1, 1, 2)
                }
                _ => return Err(Error::Unsupported(format!("pixel format {}", f.format))),
            };
            let mut planes = Vec::new();
            for i in 0..3 {
                let width = if i == 0 {
                    f.width as usize
                } else {
                    (f.width as usize).div_ceil(sx)
                };
                let height = if i == 0 {
                    f.height as usize
                } else {
                    (f.height as usize).div_ceil(sy)
                };
                let stride = width * bytes_per;
                let mut data = Vec::with_capacity(stride * height);
                for row in 0..height {
                    data.extend_from_slice(slice::from_raw_parts(
                        f.data[i].offset(row as isize * f.linesize[i] as isize),
                        stride,
                    ));
                }
                planes.push(Plane { stride, data });
            }
            Ok(Some(
                VideoFrame::new(rpv_core::VideoFrameParts {
                    pts: if f.best_effort_timestamp == av::AV_NOPTS_VALUE {
                        0
                    } else {
                        f.best_effort_timestamp
                    },
                    width: f.width as u32,
                    height: f.height as u32,
                    format,
                    color: ColorInfo {
                        matrix: f.colorspace as u8,
                        primaries: f.color_primaries as u8,
                        transfer: f.color_trc as u8,
                        full_range: f.color_range == av::AVColorRange::AVCOL_RANGE_JPEG,
                    },
                    planes,
                })
                .with_metadata(crate::frame_metadata::snapshot(f, format.bit_depth())),
            ))
        }
    }
}

/// Decodes one encoded still picture (cover art: JPEG, PNG, BMP, GIF, WebP or TIFF) to
/// full-range BT.601 YUV 4:4:4, the form JPEG itself stores, scaled down to fit `max` pixels
/// on its longer side.
pub fn decode_picture(data: &[u8], max: u32) -> Result<VideoFrame> {
    let codec = match rpv_core::cover::image_mime(data) {
        Some("image/jpeg") => "mjpeg",
        Some("image/png") => "png",
        Some("image/bmp") => "bmp",
        Some("image/gif") => "gif",
        Some("image/webp") => "webp",
        Some("image/tiff") => "tiff",
        _ => return Err(Error::Unsupported("picture format".into())),
    };
    let info = StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec: Codec::Other(codec.into()),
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
    let mut decoder = Decoder::new(&info)?;
    decoder.send(&Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data: data.to_vec(),
    })?;
    decoder.finish()?;
    if !decoder.receive()? {
        return Err(Error::Invalid("picture without an image".into()));
    }
    let color = ColorInfo {
        matrix: 6,
        primaries: 1,
        transfer: 13,
        full_range: true,
    };
    unsafe {
        let f = &*decoder.frame;
        if f.width <= 0 || f.height <= 0 {
            return Err(Error::Invalid("empty picture".into()));
        }
        let scale = (f64::from(max.max(1)) / f64::from(f.width.max(f.height))).min(1.0);
        let width = ((f64::from(f.width) * scale).round() as i32).max(1);
        let height = ((f64::from(f.height) * scale).round() as i32).max(1);
        let sws = av::sws_getContext(
            f.width,
            f.height,
            std::mem::transmute::<i32, av::AVPixelFormat>(f.format),
            width,
            height,
            av::AVPixelFormat::AV_PIX_FMT_YUV444P,
            av::SwsFlags::SWS_BICUBIC as i32,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        );
        if sws.is_null() {
            return Err(Error::Unsupported(format!(
                "picture pixel format {}",
                f.format
            )));
        }
        let (mut inv_table, mut table) = (ptr::null_mut(), ptr::null_mut());
        let (mut src_range, mut dst_range) = (0, 0);
        let (mut brightness, mut contrast, mut saturation) = (0, 0, 0);
        av::sws_getColorspaceDetails(
            sws,
            &mut inv_table,
            &mut src_range,
            &mut table,
            &mut dst_range,
            &mut brightness,
            &mut contrast,
            &mut saturation,
        );
        av::sws_setColorspaceDetails(
            sws,
            inv_table,
            src_range,
            av::sws_getCoefficients(av::SWS_CS_ITU601),
            1,
            brightness,
            contrast,
            saturation,
        );
        let stride = width as usize;
        let mut planes: Vec<Vec<u8>> = (0..3).map(|_| vec![0; stride * height as usize]).collect();
        let destination = [
            planes[0].as_mut_ptr(),
            planes[1].as_mut_ptr(),
            planes[2].as_mut_ptr(),
            ptr::null_mut(),
        ];
        let strides = [width, width, width, 0];
        let rows = av::sws_scale(
            sws,
            f.data.as_ptr() as *const *const u8,
            f.linesize.as_ptr(),
            0,
            f.height,
            destination.as_ptr(),
            strides.as_ptr(),
        );
        av::sws_freeContext(sws);
        if rows != height {
            return Err(Error::Invalid("picture conversion".into()));
        }
        Ok(VideoFrame::new(rpv_core::VideoFrameParts {
            pts: 0,
            width: width as u32,
            height: height as u32,
            format: PixelFormat::Yuv444p,
            color,
            planes: planes
                .drain(..)
                .map(|data| Plane { stride, data })
                .collect(),
        })
        .with_metadata(VideoMetadata::decoded(color, 8)))
    }
}

/// Decoder, stream time base, and the expected timestamp of the next frame.
pub struct BridgeAudioDecoder(Decoder, Rational, Option<i64>);
impl BridgeAudioDecoder {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        Decoder::new(info).map(|d| Self(d, info.time_base, None))
    }
    pub fn with_coding(info: &StreamInfo, coding: AudioCoding) -> Result<Self> {
        Decoder::with_coding(info, coding).map(|d| Self(d, info.time_base, None))
    }
    pub fn finish(&mut self) -> Result<()> {
        self.0.finish()
    }
}
impl AudioDecoder for BridgeAudioDecoder {
    fn send(&mut self, pkt: &Packet) -> Result<()> {
        self.0.send(pkt)
    }
    fn flush(&mut self) {
        self.0.flush();
        self.2 = None;
    }
    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        if !self.0.receive()? {
            return Ok(None);
        }
        unsafe {
            let f = &*self.0.frame;
            // A frame without a timestamp continues from the previous one instead of jumping to zero.
            let pts = if f.best_effort_timestamp == av::AV_NOPTS_VALUE {
                self.2.unwrap_or(0)
            } else {
                f.best_effort_timestamp
            };
            let tb = self.1;
            self.2 = (tb.num > 0 && f.sample_rate > 0)
                .then(|| pts + f.nb_samples as i64 * tb.den / (f.sample_rate as i64 * tb.num));
            let mut swr = ptr::null_mut();
            let format = std::mem::transmute::<i32, av::AVSampleFormat>(f.format);
            let mut stereo: av::AVChannelLayout = std::mem::zeroed();
            av::av_channel_layout_default(&mut stereo, 2);
            let configured = av::swr_alloc_set_opts2(
                &mut swr,
                &stereo,
                av::AVSampleFormat::AV_SAMPLE_FMT_FLT,
                f.sample_rate,
                &f.ch_layout,
                format,
                f.sample_rate,
                0,
                ptr::null_mut(),
            );
            av::av_channel_layout_uninit(&mut stereo);
            if let Err(error) = check(configured) {
                av::swr_free(&mut swr);
                return Err(error);
            }
            let result = (|| {
                check(av::swr_init(swr))?;
                let mut samples = vec![0.0f32; f.nb_samples as usize * 2];
                let output = samples.as_mut_ptr() as *mut u8;
                let count = av::swr_convert(
                    swr,
                    &output,
                    f.nb_samples,
                    f.extended_data as *mut *const u8,
                    f.nb_samples,
                );
                check(count)?;
                samples.truncate(count as usize * 2);
                Ok(Some(AudioFrame {
                    pts,
                    sample_rate: f.sample_rate as u32,
                    channels: 2,
                    samples,
                }))
            })();
            av::swr_free(&mut swr);
            result
        }
    }
}
pub fn md5(data: &[u8]) -> String {
    let mut digest = [0; 16];
    unsafe {
        av::av_md5_sum(digest.as_mut_ptr(), data.as_ptr(), data.len());
    }
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// FFmpeg's monotonic clock, in the same domain requested by Vulkan present_timing.
pub fn monotonic_ns() -> u64 {
    unsafe { av::av_gettime_relative().max(0) as u64 * 1000 }
}
