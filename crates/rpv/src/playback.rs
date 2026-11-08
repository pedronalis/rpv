use crate::playback_audio::Decoder as AudioDecoder;
use rpv_core::*;
use rpv_vkvideo::{DeviceContext, GpuFrame, VkDecoder};
use std::{collections::VecDeque, path::Path, sync::Arc, time::Duration};

#[path = "playback_video.rs"]
mod video;
use video::Video;
#[path = "playback_buffered.rs"]
mod buffered;
pub use buffered::Playback;

pub enum Frame {
    Cpu(VideoFrame),
    Gpu(GpuFrame),
}
impl Frame {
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

pub fn seconds(pts: i64, tb: Rational) -> f64 {
    pts as f64 * tb.num as f64 / tb.den as f64
}
pub(super) struct Decoder {
    pub demux: Box<dyn Demuxer>,
    video: Video,
    pub video_index: u32,
    pub time_base: Rational,
    pub current: Option<Frame>,
    pending: VecDeque<Frame>,
    pub eof: bool,
    decoded_end: f64,
    decoded_audio_end: f64,
    last_video_pts: Option<f64>,
    frame_step: f64,
    pub subtitle_index: Option<u32>,
    pub subtitles_visible: bool,
    discard_audio_before: Option<f64>,
    pub subtitle_cues: Vec<crate::subtitle::Cue>,
    cues_version: u64,
    subtitle_decoder: Option<(u32, crate::subtitle_decode::SubtitleDecoder)>,
    subtitle_source: Option<std::path::PathBuf>,
    subtitle_reader: Option<crate::subtitle_decode::SubtitleReader>,
    sidecar: Vec<crate::subtitle::Cue>,
    pub audio: crate::audio::Audio,
    pub audio_decoder: Option<AudioDecoder>,
    pub audio_index: Option<u32>,
    pub audio_time_base: Rational,
}
impl Decoder {
    pub fn open(path: &Path) -> Result<Self> {
        let source = crate::playback_source::open(path)?;
        eprintln!("rpv: demux={}", source.backend);
        let subtitle_source = source.matroska.then(|| path.to_owned());
        let demux = source.demux;
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .ok_or_else(|| Error::Invalid("no video stream".into()))?;
        let video = Video::new(info, None)?;
        let prefs = crate::tracks::Preferences::load()?;
        let audio_index = crate::tracks::choose(demux.streams(), StreamKind::Audio, &prefs.audio);
        let subtitle_index =
            crate::tracks::choose(demux.streams(), StreamKind::Subtitle, &prefs.subtitle);
        let audio_info = demux
            .streams()
            .iter()
            .find(|s| Some(s.index) == audio_index);
        let audio_decoder = audio_info
            .map(|info| AudioDecoder::from_demux(info, demux.as_ref(), true))
            .transpose()?;
        if let Some(decoder) = &audio_decoder {
            eprintln!("rpv: audio={}", decoder.backend());
        }
        let audio_index = audio_info.map(|s| s.index);
        let audio_time_base = audio_info.map_or(Rational { num: 1, den: 1 }, |s| s.time_base);
        let audio = crate::audio::Audio::new(
            cfg!(test)
                || audio_index.is_none()
                || std::env::var_os("RPV_TEST_AUDIO_CLOCK").is_some(),
        );
        let sidecar = match std::fs::read_to_string(path.with_extension("srt")) {
            Ok(text) => crate::subtitle::parse_srt(&text).cues,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            discard_audio_before: None,
            subtitle_cues: vec![],
            cues_version: 0,
            subtitle_decoder: None,
            subtitle_source,
            subtitle_reader: None,
            sidecar,
            subtitle_index,
            subtitles_visible: true,
            audio,
            audio_decoder,
            audio_index,
            audio_time_base,
            video_index: info.index,
            time_base: info.time_base,
            demux,
            video,
            current: None,
            pending: VecDeque::new(),
            eof: false,
            decoded_end: 0.0,
            decoded_audio_end: 0.0,
            last_video_pts: None,
            frame_step: 1.0 / 24.0,
        })
    }
    /// Bind before decoding starts; the renderer and decoder must share this device.
    pub fn use_device(&mut self, ctx: &Arc<DeviceContext>) -> Result<()> {
        if self.current.is_some() || !self.pending.is_empty() {
            return Err(Error::Invalid(
                "cannot replace a running video decoder".into(),
            ));
        }
        let info = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index == self.video_index)
            .unwrap();
        self.video = Video::new(info, Some(ctx))?;
        Ok(())
    }
    pub fn advance(&mut self, time: f64) -> Result<()> {
        self.pump(time, true, 16)
    }
    fn fill_one(&mut self) -> Result<()> {
        self.pump(self.audio.clock(), false, 1)
    }
    fn pump(&mut self, time: f64, present: bool, limit: usize) -> Result<()> {
        if let (Some(path), Some(index)) = (&self.subtitle_source, self.subtitle_index) {
            if self
                .subtitle_reader
                .as_ref()
                .is_none_or(|r| r.index() != index)
            {
                self.subtitle_reader =
                    Some(crate::subtitle_decode::SubtitleReader::open(path, index)?);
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
        loop {
            let count = self.subtitle_cues.len();
            crate::subtitle::prune(&mut self.subtitle_cues, time);
            if self.subtitle_cues.len() != count {
                self.cues_version = self.cues_version.wrapping_add(1);
            }
            while present
                && self.pending.front().is_some_and(|f| {
                    self.current.is_none() || seconds(f.pts(), self.time_base) <= time
                })
            {
                self.current = self.pending.pop_front();
            }
            if self.eof
                || self.pending.len() >= limit
                || present
                    && self
                        .pending
                        .back()
                        .is_some_and(|f| seconds(f.pts(), self.time_base) > time + 0.25)
            {
                return Ok(());
            }
            match self.demux.read_packet()? {
                Some(packet) if packet.stream == self.video_index => {
                    if recover_decode(self.video.send(&packet))?.is_none() {
                        continue;
                    }
                    while let Some(frame) = recover_decode(self.video.receive())?.flatten() {
                        self.queue_video(frame);
                    }
                }
                Some(packet) if Some(packet.stream) == self.audio_index => {
                    if let Some(decoder) = &mut self.audio_decoder {
                        if recover_decode(
                            decoder.send(&packet, self.demux.packet_discard_padding()),
                        )?
                        .is_none()
                        {
                            continue;
                        }
                        while let Some(mut frame) = recover_decode(decoder.receive())?.flatten() {
                            let mut pts = seconds(frame.pts, self.audio_time_base);
                            if let Some(target) = self.discard_audio_before {
                                if !trim_audio(&mut frame, &mut pts, target) {
                                    continue;
                                }
                                self.discard_audio_before = None;
                            }
                            self.decoded_audio_end = self.decoded_audio_end.max(
                                pts + frame.samples.len() as f64
                                    / frame.channels.max(1) as f64
                                    / frame.sample_rate.max(1) as f64,
                            );
                            self.audio.enqueue(&frame, pts);
                        }
                    }
                }
                Some(packet) if Some(packet.stream) == self.subtitle_index => {
                    let stream = self
                        .demux
                        .streams()
                        .iter()
                        .find(|s| s.index == packet.stream)
                        .unwrap();
                    if self.subtitle_source.is_some() {
                        continue;
                    }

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
                    let cue = self
                        .subtitle_decoder
                        .as_mut()
                        .unwrap()
                        .1
                        .decode(stream, &packet);
                    if let Some(cue) = cue {
                        crate::subtitle::push_cue(&mut self.subtitle_cues, cue, time);
                        self.cues_version = self.cues_version.wrapping_add(1);
                    }
                }
                Some(_) => (),
                None => {
                    if let Some(decoder) = &mut self.audio_decoder {
                        let _ = recover_decode(decoder.finish())?;
                        while let Some(mut frame) = recover_decode(decoder.receive())?.flatten() {
                            let mut pts = seconds(frame.pts, self.audio_time_base);
                            if let Some(target) = self.discard_audio_before {
                                if !trim_audio(&mut frame, &mut pts, target) {
                                    continue;
                                }
                                self.discard_audio_before = None;
                            }
                            self.decoded_audio_end = self.decoded_audio_end.max(
                                pts + frame.samples.len() as f64
                                    / frame.channels.max(1) as f64
                                    / frame.sample_rate.max(1) as f64,
                            );
                            self.audio.enqueue(&frame, pts);
                        }
                    }
                    self.audio.finish();
                    let _ = recover_decode(self.video.finish())?;
                    while let Some(frame) = recover_decode(self.video.receive())?.flatten() {
                        self.queue_video(frame);
                    }
                    self.eof = true;
                }
            }
        }
    }
    pub fn duration(&self) -> Option<Duration> {
        self.demux.duration().or_else(|| {
            (self.eof && self.decoded_end.max(self.decoded_audio_end) > 0.0)
                .then(|| Duration::from_secs_f64(self.decoded_end.max(self.decoded_audio_end)))
        })
    }
    fn queue_video(&mut self, frame: Frame) {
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
        if let Some(info) = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index as i32 == saved.audio_idx && s.kind == StreamKind::Audio)
        {
            self.audio_index = Some(info.index);
            self.audio_time_base = info.time_base;
        }
        self.subtitle_index = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index as i32 == saved.sub_idx && s.kind == StreamKind::Subtitle)
            .map(|s| s.index);
        self.seek(saved.seconds)
    }
}

impl Decoder {
    pub fn seek(&mut self, time: f64) -> Result<()> {
        let time = time
            .max(0.0)
            .min(self.duration().map_or(f64::MAX, |d| d.as_secs_f64()));
        self.demux
            .seek(Duration::from_secs_f64(time), SeekMode::Keyframe)?;
        self.video.flush();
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
        self.pending.clear();
        self.current = None;
        self.eof = false;
        self.decoded_end = 0.0;
        self.decoded_audio_end = 0.0;
        self.last_video_pts = None;
        self.discard_audio_before = Some(time);
        self.audio.reset(time);
        self.advance(time)?;
        Ok(())
    }
}

impl Decoder {
    pub fn select_audio(&mut self, index: u32) -> Result<()> {
        let info = self
            .demux
            .streams()
            .iter()
            .find(|s| s.index == index && s.kind == StreamKind::Audio)
            .ok_or_else(|| Error::Invalid("audio stream index".into()))?;
        self.audio_index = Some(index);
        self.audio_time_base = info.time_base;
        self.seek(self.audio.clock())
    }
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
        self.subtitle_index = indices[next];
        self.seek(self.audio.clock())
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
        })
        .unwrap();
        assert_eq!(p.audio_index, Some(1));
        assert_eq!(p.subtitle_index, Some(3));
        assert!((p.audio.clock() - 0.5).abs() < 0.1);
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
                })
                .unwrap();
            assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
            media.advance(3.0).unwrap();
            assert!(media.eof);
        }
    }
}
