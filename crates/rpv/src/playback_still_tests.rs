//! Audio-only files: the audio clock leads and one still picture (the cover or black) shows.
use super::*;
use std::path::PathBuf;

fn path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn cover_png() -> Vec<u8> {
    std::fs::read(path("tests/fixtures/audio-only/cover.png")).unwrap()
}

fn temporary(name: &str, bytes: Vec<u8>) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let directory = path("../../target/audio-only-tests");
    std::fs::create_dir_all(&directory).unwrap();
    let file = directory.join(format!(
        "{}-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&file, bytes).unwrap();
    file
}

/// `source` with an APEv2 tag holding `cover.png` as its front cover appended.
fn with_ape_cover(source: &str) -> PathBuf {
    with_ape_picture(source, "cover.png", &cover_png())
}

/// `source` with an APEv2 tag holding `picture` (named `name`) as its front cover appended.
fn with_ape_picture(source: &str, name: &str, picture: &[u8]) -> PathBuf {
    let mut item = Vec::new();
    let value = [name.as_bytes(), b"\0", picture].concat();
    item.extend_from_slice(&(value.len() as u32).to_le_bytes());
    item.extend_from_slice(&2u32.to_le_bytes());
    item.extend_from_slice(b"Cover Art (Front)\0");
    item.extend_from_slice(&value);
    let mut footer = b"APETAGEX".to_vec();
    for n in [2000, item.len() as u32 + 32, 1, 0, 0, 0] {
        footer.extend_from_slice(&n.to_le_bytes());
    }
    let bytes = [std::fs::read(path(source)).unwrap(), item, footer].concat();
    let name = Path::new(source).file_name().unwrap().to_string_lossy();
    temporary(&name, bytes)
}

/// `source` with an Extended Content Description object holding a `WM/Picture` front cover
/// inserted as the first header object.
fn with_wm_picture(source: &str) -> PathBuf {
    let utf16 = |text: &str| -> Vec<u8> {
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    };
    let png = cover_png();
    let mut value = vec![3];
    value.extend_from_slice(&(png.len() as u32).to_le_bytes());
    value.extend(utf16("image/png"));
    value.extend(utf16(""));
    value.extend_from_slice(&png);
    let name = utf16("WM/Picture");
    let mut body = 1u16.to_le_bytes().to_vec();
    body.extend_from_slice(&(name.len() as u16).to_le_bytes());
    body.extend(name);
    body.extend_from_slice(&1u16.to_le_bytes());
    body.extend_from_slice(&(value.len() as u16).to_le_bytes());
    body.extend(value);
    let mut object = vec![
        0x40, 0xa4, 0xd0, 0xd2, 0x07, 0xe3, 0xd2, 0x11, 0x97, 0xf0, 0x00, 0xa0, 0xc9, 0x5e, 0xa8,
        0x50,
    ];
    object.extend_from_slice(&(body.len() as u64 + 24).to_le_bytes());
    object.extend(body);
    let mut bytes = std::fs::read(path(source)).unwrap();
    let size = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) + object.len() as u64;
    bytes[16..24].copy_from_slice(&size.to_le_bytes());
    let count = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) + 1;
    bytes[24..28].copy_from_slice(&count.to_le_bytes());
    bytes.splice(30..30, object);
    let name = Path::new(source).file_name().unwrap().to_string_lossy();
    temporary(&name, bytes)
}

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "media worker did not make progress"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn planes(frame: &Frame) -> (u32, u32, Vec<Vec<u8>>) {
    let Frame::Cpu(frame) = frame else {
        panic!("a still picture is a CPU frame")
    };
    assert!(matches!(frame.format, PixelFormat::Yuv444p));
    let planes = frame
        .planes
        .iter()
        .map(|p| {
            assert_eq!(p.stride, frame.width as usize);
            p.data.clone()
        })
        .collect();
    (frame.width, frame.height, planes)
}

/// Decodes the whole file in the decoder and returns every video frame it produced.
fn all_frames(media: &mut Decoder) -> Vec<Frame> {
    media.audio.pause(true);
    let mut frames = Vec::new();
    while !media.eof {
        media.pump(f64::MAX / 4.0, false, 1).unwrap();
        frames.extend(media.pending.drain(..));
    }
    frames
}

/// Audio-only files of every container the player opens, with the end of their decoded
/// audio (FFmpeg's too). A container may state a slightly shorter duration (WMA padding).
/// `MUSIC` entries this build can open.
fn music() -> impl Iterator<Item = &'static (&'static str, f64)> {
    MUSIC.iter()
}

const MUSIC: &[(&str, f64)] = &[
    ("../rpv-flac/tests/data/tiny.flac", 0.05),
    ("../rpv-mp3/tests/data/sine.mp3", 1.045),
    ("../rpv-opus/tests/data/trim.opus", 1.0115),
    ("../rpv-vorbis/tests/data/six.ogg", 5.837),
    ("../rpv-aac/tests/data/stereo.m4a", 0.128),
    ("../rpv-aac/tests/data/mono.aac", 0.139),
    ("tests/fixtures/audio/alac.m4a", 0.12),
    ("tests/fixtures/audio/fallback.wav", 0.06),
    ("tests/fixtures/audio/adpcm-ms.wav", 0.15),
    ("tests/fixtures/audio/ape-stereo16.ape", 0.4),
    ("tests/fixtures/audio/wavpack-stereo16.wv", 0.4),
    ("tests/fixtures/audio/tta-stereo16.tta", 1.2),
    ("../rpv-dsd/tests/data/stereo-lsbf.dsf", 0.0697),
    ("../rpv-dsd/tests/data/stereo.dff", 0.05),
    ("tests/fixtures/audio/amr-nb.amr", 6.0),
    ("../rpv-wma/tests/data/v2-44k-stereo-48k.wma", 1.578),
    ("tests/fixtures/audio/aac.mka", 0.141),
    ("tests/fixtures/audio-only/cover.mka", 0.308),
    ("../rpv-speex/tests/data/wb-vbr.spx", 3.0),
    ("../rpv-speex/tests/data/wb.flv", 2.0),
    ("../rpv-speex/tests/data/nb-stereo.mkv", 2.0),
];

#[test]
fn every_audio_only_container_decodes_its_whole_audio_under_one_still() {
    for &(file, duration) in music() {
        let mut media = Decoder::open(&path(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
        assert!(media.video.is_none(), "{file}");
        assert!(media.audio_index.is_some(), "{file}");
        let frames = all_frames(&mut media);
        assert_eq!(
            frames.len(),
            1,
            "{file}: one still picture for the whole file"
        );
        assert_eq!(frames[0].pts(), 0, "{file}");
        assert!(
            (media.decoded_audio_end - duration).abs() < 0.03,
            "{file}: audio ends at {} instead of {duration}",
            media.decoded_audio_end
        );
        let total = media.duration().unwrap().as_secs_f64();
        assert!((total - duration).abs() < 0.1, "{file}: duration {total}");
    }
}

#[test]
fn every_audio_only_container_plays_to_its_end_in_the_media_worker() {
    let workers: Vec<_> = music()
        .map(|&(file, duration)| {
            thread::spawn(move || {
                let mut media = Playback::open(&path(file)).unwrap();
                media.audio.pause(true);
                media.audio.reset(0.0);
                media.advance(0.0).unwrap();
                let still = media.current.as_ref().expect(file).identity();
                media.start_buffering().unwrap();
                // Long files start their last second, which also proves seeking.
                let start = (duration - 1.0).max(0.0);
                if start > 0.0 {
                    media.seek(start).unwrap();
                    assert!((media.audio.clock() - start).abs() < 1e-6, "{file}");
                }
                let shown = media.current.as_ref().unwrap().identity();
                assert!(start > 0.0 || shown == still, "{file}");
                media.audio.pause(false);
                // The player's own end condition: demux done and the audio clock past the end.
                until(|| {
                    let clock = media.audio.clock();
                    media.advance(clock).unwrap();
                    assert_eq!(media.current.as_ref().unwrap().identity(), shown, "{file}");
                    media.eof
                        && media
                            .duration()
                            .is_some_and(|d| media.audio.clock() >= d.as_secs_f64())
                });
                let total = media.duration().unwrap().as_secs_f64();
                assert!((total - duration).abs() < 0.1, "{file}: duration {total}");
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
}

/// Full-range BT.601 Y, Cb, Cr of the red, green, blue and white quadrants of `cover.png`.
const QUADRANTS: [[u8; 3]; 4] = [
    [76, 85, 255],
    [150, 44, 21],
    [29, 255, 107],
    [255, 128, 128],
];

fn assert_cover(frame: &Frame, file: &str) {
    let (width, height, planes) = planes(frame);
    assert_eq!((width, height), (32, 32), "{file}");
    let reference = rpv_still::picture(&cover_png(), Still::MAX_SIDE).unwrap();
    for (plane, expected) in planes.iter().zip(&reference.planes) {
        assert_eq!(
            plane, &expected.data,
            "{file}: still differs from the decoded picture"
        );
    }
    // The FFmpeg bridge, which decoded covers before, gives the same picture within rounding.
    #[cfg(not(windows))]
    {
        let bridge = rpv_bridge::decode_picture(&cover_png(), Still::MAX_SIDE).unwrap();
        for (plane, expected) in planes.iter().zip(&bridge.planes) {
            let worst = plane
                .iter()
                .zip(&expected.data)
                .map(|(a, b)| a.abs_diff(*b))
                .max();
            assert!(
                worst <= Some(1),
                "{file}: {worst:?} from the bridge picture"
            );
        }
    }
    for (corner, (x, y)) in [(8, 8), (24, 8), (8, 24), (24, 24)].into_iter().enumerate() {
        for (component, plane) in planes.iter().enumerate() {
            let value = plane[y * 32 + x];
            let expected = QUADRANTS[corner][component];
            assert!(
                value.abs_diff(expected) <= 2,
                "{file}: quadrant {corner} component {component} is {value}, not {expected}"
            );
        }
    }
    let metadata = frame.metadata().resolve(8).metadata.color.value;
    assert_eq!(metadata.range, rpv_image::Range::Full, "{file}");
    assert_eq!(metadata.matrix, 6, "{file}");
}

#[test]
fn a_cover_is_one_still_frame_equal_to_the_decoded_picture() {
    let files = [
        path("tests/fixtures/audio-only/cover.mp3"),
        path("tests/fixtures/audio-only/cover.flac"),
        path("tests/fixtures/audio-only/cover.m4a"),
        path("tests/fixtures/audio-only/cover.mka"),
        path("tests/fixtures/audio-only/cover.opus"),
        path("tests/fixtures/loose-audio/flac-id3-apic.flac"),
        path("tests/fixtures/loose-audio/flac-comment-picture.flac"),
        with_ape_cover("tests/fixtures/audio/ape-stereo16.ape"),
        with_ape_cover("tests/fixtures/audio/wavpack-stereo16.wv"),
        with_wm_picture("../rpv-wma/tests/data/v2-44k-stereo-48k.wma"),
    ];
    for file in &files {
        let name = file.display().to_string();
        let mut media = Decoder::open(file).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(
            media.video.is_none(),
            "{name}: the cover became the main video"
        );
        assert!(media.audio_index.is_some(), "{name}");
        let frames = all_frames(&mut media);
        assert_eq!(frames.len(), 1, "{name}");
        assert_cover(&frames[0], &name);
        assert!(media.decoded_audio_end > 0.1, "{name}: no audio");
        // A seek shows the same picture again, decoded only once. (FFmpeg cannot seek inside
        // a FLAC this short, so the seek returns to the start.)
        media
            .seek(0.0)
            .unwrap_or_else(|e| panic!("{name}: seek: {e}"));
        assert_cover(media.current.as_ref().unwrap(), &name);
        if file.starts_with(path("../../target")) {
            std::fs::remove_file(file).unwrap();
        }
    }
}

#[test]
fn a_dsf_id3_cover_is_shown_as_its_jpeg() {
    let mut media = Decoder::open(&path("../rpv-dsd/tests/data/cover.dsf")).unwrap();
    let frames = all_frames(&mut media);
    assert_eq!(frames.len(), 1);
    let (width, height, planes) = planes(&frames[0]);
    assert_eq!((width, height), (16, 16));
    // The JPEG is a solid 0x3060c0: full-range BT.601 Y 93, Cb 184, Cr 96, within JPEG loss.
    for (plane, expected) in planes.iter().zip([93u8, 184, 96]) {
        assert!(
            plane.iter().all(|v| v.abs_diff(expected) <= 4),
            "{expected}: {:?}",
            &plane[..4]
        );
    }
}

#[cfg(feature = "ffmpeg")]
#[test]
fn a_format_without_a_native_decoder_falls_back_to_the_bridge() {
    // A 4x2 GIF of solid 0x3060c0: full-range BT.601 Y 93, Cb 184, Cr 96.
    let gif = [
        0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x04, 0x00, 0x02, 0x00, 0xf0, 0x00, 0x00, 0x30, 0x60,
        0xc0, 0x00, 0x00, 0x00, 0x21, 0xf9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00,
        0x00, 0x00, 0x04, 0x00, 0x02, 0x00, 0x00, 0x02, 0x03, 0x84, 0x6f, 0x05, 0x00, 0x3b,
    ];
    assert!(rpv_still::picture(&gif, Still::MAX_SIDE).is_err());
    let file = with_ape_picture("tests/fixtures/audio/ape-stereo16.ape", "cover.gif", &gif);
    let mut media = Decoder::open(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let frames = all_frames(&mut media);
    let (width, height, planes) = planes(&frames[0]);
    assert_eq!((width, height), (4, 2));
    for (plane, expected) in planes.iter().zip([93u8, 184, 96]) {
        assert!(plane.iter().all(|v| v.abs_diff(expected) <= 2), "{plane:?}");
    }
}

#[test]
fn without_a_cover_the_still_is_black() {
    for file in [
        "../rpv-flac/tests/data/tiny.flac",
        "tests/fixtures/audio/ape-stereo16.ape",
    ] {
        let mut media = Decoder::open(&path(file)).unwrap();
        let frames = all_frames(&mut media);
        assert_eq!(frames.len(), 1, "{file}");
        assert_eq!(frames[0].metadata().cleanup_codec, None, "{file}");
        let (width, height, planes) = planes(&frames[0]);
        assert_eq!((width, height), (320, 180), "{file}");
        assert!(planes[0].iter().all(|&y| y == 16), "{file}");
        assert!(planes[1..].iter().flatten().all(|&c| c == 128), "{file}");
    }
}

#[test]
fn an_undecodable_cover_falls_back_to_black() {
    let mut bytes = std::fs::read(path("tests/fixtures/audio-only/cover.mka")).unwrap();
    let png = cover_png();
    let at = bytes.windows(png.len()).position(|w| w == png).unwrap();
    // Keep the PNG signature so the picture is still offered, and break everything after it.
    bytes[at + 8..at + png.len()].fill(0);
    let file = temporary("broken-cover.mka", bytes);
    let mut media = Decoder::open(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let frames = all_frames(&mut media);
    assert_eq!(planes(&frames[0]).0, 320);
}

#[test]
fn a_video_with_a_cover_still_plays_its_real_video() {
    #[cfg(not(windows))]
    let cases = [
        ("tests/fixtures/audio-only/video-cover.mkv", false),
        ("tests/fixtures/audio-only/video-cover.mp4", false),
        ("tests/fixtures/audio-only/video-cover.mkv", true),
        ("tests/fixtures/audio-only/video-cover.mp4", true),
    ];
    #[cfg(windows)]
    let cases = [
        ("tests/fixtures/audio-only/video-cover.mkv", false),
        ("tests/fixtures/audio-only/video-cover.mp4", false),
    ];
    for (file, bridge) in cases {
        let file = path(file);
        let source = if bridge {
            #[cfg(not(windows))]
            {
                let demux = rpv_bridge::BridgeDemuxer::open(&file).unwrap();
                let cover = demux
                    .streams()
                    .iter()
                    .find(|s| demux.attached_picture(s.index).is_some())
                    .expect("FFmpeg exposes the cover as an attached picture");
                assert_eq!(cover.kind, StreamKind::Video);
                assert_eq!(demux.attached_picture(cover.index).unwrap(), cover_png());
                crate::playback_source::Source {
                    demux: Box::new(demux),
                    matroska: false,
                    backend: "ffmpeg",
                }
            }
            #[cfg(windows)]
            unreachable!("bridge cases are excluded on Windows")
        } else {
            crate::playback_source::open(&file).unwrap()
        };
        let mut media = Decoder::from_source(&file, source, &Default::default()).unwrap();
        let name = format!("{} bridge={bridge}", file.display());
        assert!(media.still.is_none(), "{name}");
        assert_eq!(media.video_index, 0, "{name}");
        let frames = all_frames(&mut media);
        assert_eq!(frames.len(), 5, "{name}");
        assert!(
            frames.iter().all(|f| (f.width(), f.height()) == (64, 48)),
            "{name}"
        );
        assert!(
            frames.iter().all(|f| {
                f.metadata().cleanup_codec == Some(rpv_core::video_metadata::CleanupCodec::H264)
            }),
            "{name}"
        );
    }
}

#[test]
fn bridge_marks_attached_pictures_and_native_demuxers_keep_covers_out_of_the_catalog() {
    #[cfg(not(windows))]
    for file in ["cover.mp3", "cover.flac"] {
        let demux =
            rpv_bridge::BridgeDemuxer::open(&path("tests/fixtures/audio-only").join(file)).unwrap();
        let video: Vec<_> = demux
            .streams()
            .iter()
            .filter(|s| s.kind == StreamKind::Video)
            .collect();
        assert_eq!(video.len(), 1, "{file}");
        assert_eq!(
            demux.attached_picture(video[0].index),
            Some(cover_png().as_slice())
        );
    }
    for file in ["cover.m4a", "cover.mka", "cover.flac", "cover.mp3"] {
        let source =
            crate::playback_source::open(&path("tests/fixtures/audio-only").join(file)).unwrap();
        assert_eq!(source.backend, "native", "{file}");
        assert_eq!(source.demux.streams().len(), 1, "{file}");
        let cover = rpv_core::cover::choose(source.demux.attachments()).expect(file);
        assert_eq!(&*cover.data, cover_png().as_slice(), "{file}");
    }
}

#[test]
fn audio_only_seek_pause_tracks_subtitles_restore_and_end_in_the_media_worker() {
    let file = path("../rpv-vorbis/tests/data/six.ogg");
    let mut media = Playback::open(&file).unwrap();
    media.audio.pause(true);
    media.audio.reset(0.0);
    media.advance(0.0).unwrap();
    let black = planes(media.current.as_ref().unwrap());
    media.start_buffering().unwrap();

    media.seek(3.0).unwrap();
    assert!((media.audio.clock() - 3.0).abs() < 1e-6);
    assert_eq!(planes(media.current.as_ref().unwrap()), black);
    // Paused: the clock holds and the still stays while the worker reads ahead.
    for _ in 0..20 {
        media.advance(3.0).unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    assert!((media.audio.clock() - 3.0).abs() < 1e-6);
    assert!(media.current.is_some());

    let audio = media.audio_index;
    media.cycle_audio().unwrap();
    assert_eq!(media.audio_index, audio);
    assert!(media.current.is_some());
    media.cycle_subtitle().unwrap();
    assert_eq!(media.subtitle_index, None);
    assert!(media.subtitle_cues().is_empty());
    assert!(media.current.is_some());
    assert!((media.audio.clock() - 3.0).abs() < 1e-6);

    media
        .restore(&crate::controls::Position {
            path: file.clone(),
            seconds: 5.5,
            audio_idx: audio.unwrap() as i32,
            sub_idx: -1,
            up_next: false,
        })
        .unwrap();
    assert!((media.audio.clock() - 5.5).abs() < 1e-6);
    assert_eq!(planes(media.current.as_ref().unwrap()), black);
    media.audio.pause(false);
    until(|| {
        let clock = media.audio.clock();
        media.advance(clock).unwrap();
        media.eof
            && media
                .duration()
                .is_some_and(|d| media.audio.clock() >= d.as_secs_f64())
    });
    assert!(media.current.is_some());
    // Seeking past the end clamps to it; the file ends again at once.
    media.seek(100.0).unwrap();
    until(|| {
        media.advance(media.audio.clock()).unwrap();
        media.eof
    });
    assert!((media.duration().unwrap().as_secs_f64() - 5.837).abs() < 0.03);
}

/// A demuxer that hides the container duration, so the media worker's end notice reports
/// the end of the audio it decoded.
struct Undated(Box<dyn Demuxer>);

impl Demuxer for Undated {
    fn streams(&self) -> &[StreamInfo] {
        self.0.streams()
    }
    fn attachments(&self) -> &[Attachment] {
        self.0.attachments()
    }
    fn duration(&self) -> Option<Duration> {
        None
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        self.0.read_packet()
    }
    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        self.0.seek(to, mode)
    }
    fn has_stream_segments(&self) -> bool {
        self.0.has_stream_segments()
    }
    fn packet_stream_info(&self, selected: u32) -> Option<PacketStreamInfo<'_>> {
        self.0.packet_stream_info(selected)
    }
    fn audio_coding(&self, stream: u32) -> AudioCoding {
        self.0.audio_coding(stream)
    }
    fn audio_trim(&self, stream: u32) -> Option<AudioTrim> {
        self.0.audio_trim(stream)
    }
    fn audio_presentation_end(&self, stream: u32) -> Option<i64> {
        self.0.audio_presentation_end(stream)
    }
    fn packet_discard_padding(&self) -> Option<u64> {
        self.0.packet_discard_padding()
    }
    fn attached_picture(&self, stream: u32) -> Option<&[u8]> {
        self.0.attached_picture(stream)
    }
}

/// FFmpeg's decode of the first audio stream of `file`: where its audio ends in seconds (the
/// first frame's timestamp, as a decoder with a packet of delay starts at the second packet,
/// plus every sample and every forward jump between frames: WMA Voice stamps a superframe
/// that spills into the next packet with that packet's time), the samples per channel it
/// produced, the sample rate and the time base tick.
#[cfg(not(windows))]
fn ffmpeg_audio_extent(file: &Path) -> (f64, usize, u32, f64) {
    let mut demux = rpv_bridge::BridgeDemuxer::open(file).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Audio)
        .unwrap()
        .clone();
    let mut decoder =
        rpv_bridge::BridgeAudioDecoder::with_coding(&info, demux.audio_coding(info.index)).unwrap();
    let tick = seconds(1, info.time_base);
    let (mut first, mut samples, mut jumps, mut last_end) = (None, 0usize, 0.0, None);
    let mut count = |decoder: &mut rpv_bridge::BridgeAudioDecoder| {
        while let Some(frame) = rpv_core::AudioDecoder::receive(decoder).unwrap() {
            let start = seconds(frame.pts, info.time_base);
            let length = frame.samples.len() / usize::from(frame.channels);
            first.get_or_insert(start);
            // Millisecond time bases round packet times by a few ticks; a restamped
            // superframe jumps by 30 to 60 ms.
            if let Some(last_end) = last_end
                && start - last_end > 0.01
            {
                jumps += start - last_end;
            }
            last_end = Some(start + length as f64 / f64::from(frame.sample_rate));
            samples += length;
        }
    };
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.stream == info.index {
            // A truncated last packet is an error for FFmpeg as well.
            let _ = rpv_core::AudioDecoder::send(&mut decoder, &packet);
            count(&mut decoder);
        }
    }
    decoder.finish().unwrap();
    count(&mut decoder);
    let end = first.unwrap() + jumps + samples as f64 / f64::from(info.sample_rate);
    (end, samples, info.sample_rate, tick)
}

/// Pinned `(end_secs, samples, sample_rate, tick)` values from `ffmpeg_audio_extent`
/// on Linux, used on Windows where `rpv-bridge` is not linked.
#[cfg_attr(not(windows), allow(dead_code))]
type AudioExtent = (f64, usize, u32, f64);

const GOLDEN_AUDIO_EXTENTS: &[(&str, AudioExtent)] = &[
    ("wb-vbr.spx", (2.9910625, 48_000, 16_000, 6.25e-5)),
    (
        "pro-48k-7.1.wma",
        (0.9813333333333333, 47_104, 48_000, 0.001),
    ),
    (
        "lossless-44k-16bit.wma",
        (0.7422789115646258, 24_576, 44_100, 0.001),
    ),
    (
        "voice-8k-cbr-7k.wma",
        (4.079999999999999, 32_160, 8_000, 0.001),
    ),
    (
        "main-5.1.m4a",
        (0.5108390022675737, 22_528, 44_100, 2.2675736961451248e-5),
    ),
    (
        "er-ld-5.1.m4a",
        (0.5108390022675737, 22_528, 44_100, 2.2675736961451248e-5),
    ),
    (
        "v1-44k-stereo-64k.wma",
        (1.578077097505669, 65_536, 44_100, 0.001),
    ),
    (
        "adpcm-ima.wav",
        (0.16031746031746033, 3_535, 22_050, 4.5351473922902495e-5),
    ),
    (
        "mp1.mp1",
        (0.06965986394557823, 3_072, 44_100, 7.086167800453515e-8),
    ),
    ("amr-wb.awb", (6.0, 96_000, 16_000, 6.25e-5)),
    (
        "wavpack-dsd.wv",
        (0.02, 7_056, 352_800, 2.834467120181406e-6),
    ),
    (
        "aac-ssr",
        (0.13931972789115646, 6_144, 44_100, 3.543083900226757e-8),
    ),
];

#[cfg(windows)]
fn golden_audio_extent(file: &Path) -> (f64, usize, u32, f64) {
    let raw = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_else(|| panic!("non-UTF-8 fixture name: {}", file.display()));
    let key = if raw.starts_with("rpv-ssr-") && raw.ends_with(".aac") {
        "aac-ssr"
    } else {
        raw
    };
    GOLDEN_AUDIO_EXTENTS
        .iter()
        .find(|&&(name, _)| name == key)
        .map(|&(_, extent)| extent)
        .unwrap_or_else(|| panic!("missing golden audio extent for {key}"))
}

fn write_aac_ssr_fixture(tag: &str) -> std::path::PathBuf {
    let mut data = std::fs::read(path("../rpv-aac/tests/data/mono.aac")).unwrap();
    let mut pos = 0;
    while pos + 7 <= data.len() {
        assert_eq!(data[pos], 0xff, "ADTS sync");
        data[pos + 2] = (data[pos + 2] & 0x3f) | (2 << 6);
        pos += (usize::from(data[pos + 3] & 3) << 11)
            | (usize::from(data[pos + 4]) << 3)
            | usize::from(data[pos + 5] >> 5);
    }
    let file = std::env::temp_dir().join(format!("rpv-ssr-{tag}-{}.aac", std::process::id()));
    std::fs::write(&file, &data).unwrap();
    file
}

/// Plays `file` through the media worker with the container duration hidden (`placeholder`
/// stands in for the demuxer while it is wrapped) on the native decoder, and checks that
/// the audio it decoded ends where FFmpeg's decode of the same file does, to half a sample
/// or one time base tick.
/// Returns FFmpeg's samples per channel.
fn plays_to_ffmpegs_end_natively(file: &Path, placeholder: Box<dyn Demuxer>) -> usize {
    #[cfg(not(windows))]
    let (expected, samples, rate, tick) = ffmpeg_audio_extent(file);
    #[cfg(windows)]
    let (expected, samples, rate, tick) = golden_audio_extent(file);
    let mut media = Decoder::open(file).unwrap();
    assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
    // Wrap the demuxer the decoder already reads from; the placeholder is never read.
    let demux = std::mem::replace(&mut media.demux, placeholder);
    media.demux = Box::new(Undated(demux));
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(media.audio.clock()).unwrap();
        media.eof && media.duration().is_some()
    });
    let end = media.duration().unwrap().as_secs_f64();
    assert!(
        (end - expected).abs() < tick.max(0.5 / f64::from(rate)),
        "{}: decoded audio ends at {end}, FFmpeg's at {expected}",
        file.display()
    );
    samples
}

/// Speex in Ogg plays to its end through the media worker on the native decoder.
#[test]
fn speex_in_ogg_plays_to_its_end_natively_in_the_media_worker() {
    let file = path("../rpv-speex/tests/data/wb-vbr.spx");
    let placeholder = Box::new(rpv_ogg::OggDemuxer::open(&file).unwrap());
    let samples = plays_to_ffmpegs_end_natively(&file, placeholder);
    assert_eq!(samples, 48_000, "FFmpeg decodes 3 s of wideband Speex");
}

/// WMA Pro 7.1 in ASF plays to its end through the media worker on the native decoder.
#[test]
fn wma_pro_plays_to_its_end_natively_in_the_media_worker() {
    let file = path("../rpv-wma/tests/data/pro-48k-7.1.wma");
    let placeholder = Box::new(rpv_asf::AsfDemuxer::open(&file).unwrap());
    let samples = plays_to_ffmpegs_end_natively(&file, placeholder);
    assert!(samples > 30_000, "FFmpeg decodes {samples} samples");
}

/// WMA Lossless in ASF plays to its end through the media worker on the native decoder;
/// the last frames come out of the bit reservoir when the stream ends.
#[test]
fn wma_lossless_plays_to_its_end_natively_in_the_media_worker() {
    let file = path("../rpv-wma/tests/data/lossless-44k-16bit.wma");
    let placeholder = Box::new(rpv_asf::AsfDemuxer::open(&file).unwrap());
    let samples = plays_to_ffmpegs_end_natively(&file, placeholder);
    assert!(samples > 20_000, "FFmpeg decodes {samples} samples");
}

/// WMA Voice in ASF plays to its end through the media worker on the native decoder; the
/// last superframe comes out of the spillover cache when the stream ends.
#[test]
fn wma_voice_plays_to_its_end_natively_in_the_media_worker() {
    let file = path("../rpv-wma/tests/data/voice-8k-cbr-7k.wma");
    let placeholder = Box::new(rpv_asf::AsfDemuxer::open(&file).unwrap());
    let samples = plays_to_ffmpegs_end_natively(&file, placeholder);
    assert_eq!(samples, 32_160, "FFmpeg decodes 4 s of WMA Voice");
}

/// Decoders added after the 08/11 audio integration that no other test plays through the
/// media worker: each ends where FFmpeg's decode of the same file does, on the native decoder.
#[test]
fn later_decoders_play_to_their_end_natively_in_the_media_worker() {
    for file in [
        "../rpv-aac/tests/data/family/main-5.1.m4a",
        "../rpv-aac/tests/data/family/er-ld-5.1.m4a",
        "../rpv-wma/tests/data/v1-44k-stereo-64k.wma",
        "tests/fixtures/audio/adpcm-ima.wav",
        "tests/fixtures/audio/mp1.mp1",
        "tests/fixtures/audio/amr-wb.awb",
        "tests/fixtures/audio/wavpack-dsd.wv",
    ] {
        let file = path(file);
        let placeholder = crate::playback_source::open(&file).unwrap().demux;
        let samples = plays_to_ffmpegs_end_natively(&file, placeholder);
        assert!(samples > 0, "{}: FFmpeg decodes nothing", file.display());
    }
}

/// AAC SSR (ADTS profile 2), the AAC-LC fixture relabelled the way the crate's oracle does it:
/// FFmpeg skips the gain control data, and the media worker plays it natively to the same end.
#[test]
fn aac_ssr_plays_to_its_end_natively_in_the_media_worker() {
    let file = write_aac_ssr_fixture("worker");
    let placeholder = crate::playback_source::open(&file).unwrap().demux;
    let samples = plays_to_ffmpegs_end_natively(&file, placeholder);
    std::fs::remove_file(&file).unwrap();
    assert!(samples > 0, "FFmpeg decodes nothing");
}

#[cfg(not(windows))]
#[test]
fn golden_audio_extents_match_ffmpeg_bridge() {
    let ssr = write_aac_ssr_fixture("audit");
    let cases = [
        ("wb-vbr.spx", path("../rpv-speex/tests/data/wb-vbr.spx")),
        (
            "pro-48k-7.1.wma",
            path("../rpv-wma/tests/data/pro-48k-7.1.wma"),
        ),
        (
            "lossless-44k-16bit.wma",
            path("../rpv-wma/tests/data/lossless-44k-16bit.wma"),
        ),
        (
            "voice-8k-cbr-7k.wma",
            path("../rpv-wma/tests/data/voice-8k-cbr-7k.wma"),
        ),
        (
            "main-5.1.m4a",
            path("../rpv-aac/tests/data/family/main-5.1.m4a"),
        ),
        (
            "er-ld-5.1.m4a",
            path("../rpv-aac/tests/data/family/er-ld-5.1.m4a"),
        ),
        (
            "v1-44k-stereo-64k.wma",
            path("../rpv-wma/tests/data/v1-44k-stereo-64k.wma"),
        ),
        ("adpcm-ima.wav", path("tests/fixtures/audio/adpcm-ima.wav")),
        ("mp1.mp1", path("tests/fixtures/audio/mp1.mp1")),
        ("amr-wb.awb", path("tests/fixtures/audio/amr-wb.awb")),
        (
            "wavpack-dsd.wv",
            path("tests/fixtures/audio/wavpack-dsd.wv"),
        ),
        ("aac-ssr", ssr.clone()),
    ];
    assert_eq!(cases.len(), GOLDEN_AUDIO_EXTENTS.len());
    for (key, file) in cases {
        let &(_, (g_end, g_samples, g_rate, g_tick)) = GOLDEN_AUDIO_EXTENTS
            .iter()
            .find(|&&(name, _)| name == key)
            .unwrap_or_else(|| panic!("missing golden entry for {key}"));
        let (end, samples, rate, tick) = ffmpeg_audio_extent(&file);
        assert_eq!(samples, g_samples, "{key}: samples");
        assert_eq!(rate, g_rate, "{key}: rate");
        assert!((end - g_end).abs() < 1e-12, "{key}: end {end} vs {g_end}");
        assert!(
            (tick - g_tick).abs() < 1e-12,
            "{key}: tick {tick} vs {g_tick}"
        );
    }
    let _ = std::fs::remove_file(&ssr);
}
