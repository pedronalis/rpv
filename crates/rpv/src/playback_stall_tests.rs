use super::*;
use std::{sync::mpsc, thread};

struct GatedDemux {
    inner: Box<dyn Demuxer>,
    entered: Option<mpsc::Sender<()>>,
    release: mpsc::Receiver<()>,
}
impl Demuxer for GatedDemux {
    fn streams(&self) -> &[StreamInfo] {
        self.inner.streams()
    }
    fn attachments(&self) -> &[Attachment] {
        self.inner.attachments()
    }
    fn duration(&self) -> Option<Duration> {
        self.inner.duration()
    }
    fn seek(&mut self, time: Duration, mode: SeekMode) -> Result<()> {
        self.inner.seek(time, mode)
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if let Some(entered) = self.entered.take() {
            entered.send(()).unwrap();
            self.release.recv().unwrap();
        }
        self.inner.read_packet()
    }
}

#[test]
fn buffered_video_remains_presentable_while_read_ahead_is_blocked() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv");
    let mut media = Decoder::open(&path).unwrap();
    media.audio.pause(true);
    media.advance(0.0).unwrap();
    assert!(media.pending.len() >= 2);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    media.demux = Box::new(GatedDemux {
        inner: media.demux,
        entered: Some(entered_tx),
        release: release_rx,
    });
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    let (presented_tx, presented_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    let presentation = thread::spawn(move || {
        until(|| {
            media.advance(0.1).unwrap();
            media
                .current
                .as_ref()
                .is_some_and(|f| seconds(f.pts(), media.time_base) >= 0.075)
        });
        presented_tx
            .send(media.current.as_ref().unwrap().pts())
            .unwrap();
        while matches!(finish_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            media.advance(0.1).unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let displayed = presented_rx.recv_timeout(Duration::from_secs(1));
    release_tx.send(()).unwrap();
    finish_tx.send(()).unwrap();
    presentation.join().unwrap();
    assert!(
        displayed.is_ok(),
        "reading ahead blocked presentation of already decoded video"
    );
}

fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv")
}

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "media worker did not make progress"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

/// Keep the encoded audio and its timestamps, but remove the first five video GOPs.
struct LeadingAudio {
    inner: Box<dyn Demuxer>,
    video: u32,
    first_pts: i64,
}
impl Demuxer for LeadingAudio {
    fn streams(&self) -> &[StreamInfo] {
        self.inner.streams()
    }
    fn attachments(&self) -> &[Attachment] {
        self.inner.attachments()
    }
    fn duration(&self) -> Option<Duration> {
        self.inner.duration()
    }
    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        self.inner.seek(to, mode)
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        while let Some(packet) = self.inner.read_packet()? {
            if packet.stream != self.video || packet.pts.is_some_and(|pts| pts >= self.first_pts) {
                return Ok(Some(packet));
            }
        }
        Ok(None)
    }
}

fn leading_audio_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/start-offset/start-10.mkv")
}

fn playing_muted_calibration() -> Playback {
    let mut decoder = Decoder::open(&fixture()).unwrap();
    decoder.audio = crate::audio::Audio::new(true);
    decoder.audio.enable_test_buffer();
    decoder.audio.reset(1.0);
    decoder.audio.mute();
    decoder.advance(1.0).unwrap();
    let mut media = Playback::from_decoder(decoder);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(1.0).unwrap();
        media.next_pts().is_some()
    });
    media
}

#[test]
fn calibration_return_decodes_while_the_old_video_keeps_moving() {
    let mut media = playing_muted_calibration();
    let old = media.current.as_ref().unwrap().pts();
    let next = media.next_pts().unwrap();
    let generation = media.command_generation();

    media.audio.mute();
    assert!(!media.prepare_fit_return(0.0, Duration::ZERO).unwrap());
    assert_eq!(media.command_generation(), generation);
    media.audio.mute();
    assert!(
        !media
            .prepare_fit_return(0.0, Duration::from_secs(60))
            .unwrap()
    );
    assert_eq!(media.command_generation(), generation);
    assert!(media.prepare_fit_return(0.0, Duration::ZERO).unwrap());
    // Wait for the real worker reply without publishing it to the window, then exercise
    // a track shortcut that has nothing to change while that reply awaits the reveal.
    let worker = media.worker.as_mut().unwrap();
    let live = worker.output.take().unwrap();
    let (forward, ready) = mpsc::channel();
    loop {
        let notice = live.recv_timeout(Duration::from_secs(5)).unwrap();
        let landed = matches!(notice, Output::Reply(g, Ok(_)) if g == generation.wrapping_add(1));
        forward.send(notice).unwrap();
        if landed {
            break;
        }
    }
    worker.output = Some(ready);
    assert_eq!(media.stream_indices(StreamKind::Audio).count(), 1);
    media.cycle_audio().unwrap();
    assert_eq!(media.current.as_ref().unwrap().pts(), old);
    assert_eq!(media.take_jump(), None);
    until(|| media.audio.clock() < 0.1 && media.audio.queued_duration() >= 0.01);
    media.advance(next + 0.0005).unwrap();
    assert!(media.current.as_ref().unwrap().pts() > old);
    assert_eq!(media.take_jump(), None);
    assert!(media.presentation_clock() >= 1.0);
    assert!(media.audio.level().1);
    let mut pcm = [1.0_f32; 960];
    media.audio.test_fill(&mut pcm);
    assert!(pcm.iter().all(|&sample| sample == 0.0));

    media.rewind_after_fit(0.0, false).unwrap();
    assert_eq!(media.command_generation(), generation.wrapping_add(1));
    assert!(media.audio.paused());
    assert!(!media.audio.level().1);
    until(|| {
        media.advance(0.0).unwrap();
        media.take_jump() == Some(Jump::Landed)
    });
    assert!(media.current.as_ref().unwrap().pts() < old);
    assert!(media.audio.paused());
}

#[test]
fn manual_seek_replaces_a_prepared_calibration_return() {
    let mut media = playing_muted_calibration();
    let manual_target = 0.5;
    let generation = media.command_generation();
    assert!(media.prepare_fit_return(0.0, Duration::ZERO).unwrap());
    media.seek_async_after_fit(manual_target, false).unwrap();
    assert!(!media.preparing_fit_return());
    assert_eq!(media.seeking(), Some(manual_target));
    assert_eq!(media.command_generation(), generation.wrapping_add(2));
    assert!(!media.audio.level().1);
    until(|| {
        media.advance(manual_target).unwrap();
        media.take_jump() == Some(Jump::Landed)
    });
    assert!((media.audio.clock() - manual_target).abs() < 0.01);
    assert!(media.audio.paused());
}

#[test]
fn leaving_calibration_never_plays_audio_from_before_the_seek() {
    for was_muted in [false, true] {
        let mut decoder = Decoder::open(&leading_audio_path()).unwrap();
        decoder.audio = crate::audio::Audio::new(true);
        decoder.audio.enable_test_buffer();
        decoder.audio.reset(1.0);
        decoder.audio.mute();
        decoder.audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: 48000,
                channels: 2,
                samples: vec![0.75; 4800],
            },
            1.0,
        );
        // The muted callback has a full ramp and old audio still queued when the seek starts.
        let mut pcm = [0.0_f32; 960];
        decoder.audio.test_fill(&mut pcm);
        assert!(pcm.iter().all(|&sample| sample == 0.0));
        assert!(decoder.audio.queued_duration() > 0.03);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        decoder.demux = Box::new(GatedDemux {
            inner: decoder.demux,
            entered: Some(entered_tx),
            release: release_rx,
        });
        let mut media = Playback::from_decoder(decoder);
        media.start_buffering().unwrap();
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let seek = media.seek_async_after_fit(0.0, was_muted);
        media.audio.test_fill(&mut pcm);
        release_tx.send(()).unwrap();
        seek.unwrap();
        assert!(media.audio.paused());
        assert_eq!(media.audio.level().1, was_muted);
        assert!(
            pcm.iter().all(|&sample| sample == 0.0),
            "queued calibration audio escaped during the seek"
        );

        until(|| {
            media.advance(0.0).unwrap();
            media.seeking().is_none() && media.audio.queued_duration() >= 0.01
        });
        assert!(media.audio.paused());
        media.audio.resume_after(0.0);
        media.audio.test_fill(&mut pcm);
        assert_eq!(pcm.iter().all(|&sample| sample == 0.0), was_muted);
    }
}

fn leading_audio_fixture(first_picture: i64) -> Playback {
    let mut decoder = Decoder::open(&leading_audio_path()).unwrap();
    decoder.audio.enable_test_buffer();
    decoder.audio.pause(true);
    decoder.audio.reset(0.0);
    let time_base = decoder.video_time_base;
    decoder.demux = Box::new(LeadingAudio {
        inner: decoder.demux,
        video: decoder.video_index,
        first_pts: first_picture * time_base.den / time_base.num,
    });
    Playback::from_decoder(decoder)
}

#[test]
fn a_full_audio_buffer_before_the_first_picture_can_start_playing() {
    let mut media = leading_audio_fixture(5);
    media.advance(0.0).unwrap();
    assert!(media.audio.queued_duration() > 1.9);
    media
        .start_buffering_with_intro_probe(&leading_audio_path())
        .unwrap();
    until(|| {
        media.advance(0.0).unwrap();
        media.leading_audio()
    });
    assert!(media.audio.paused());
    assert!(media.current.is_none());
    assert!((1.9..2.1).contains(&media.audio.queued_duration()));
    assert_eq!(media.next_pts(), None);
    assert_eq!(
        media.start_leading_audio(|_, _| Err("device lost")),
        Err("device lost")
    );
    assert!(
        media.audio.paused(),
        "failed preparation released the audio clock"
    );
    let mut prepared = false;
    media
        .start_leading_audio(|media, frame| {
            assert!(media.audio.paused());
            assert!(media.current.is_none());
            assert_eq!(media.next_pts(), None);
            assert_eq!([frame.width(), frame.height()], [64, 48]);
            prepared = true;
            Ok::<_, Error>(())
        })
        .unwrap();
    assert!(
        prepared,
        "the original decode queue still had no picture to prepare"
    );
    let mut block = [0.0_f32; 960];
    media.audio.test_fill(&mut block);
    assert!(block.iter().any(|sample| sample.abs() > 0.001));
    let mut queued_high_water: f64 = 0.0;
    until(|| {
        media.audio.test_fill(&mut block);
        let time = media.audio.clock();
        media.advance(time).unwrap();
        queued_high_water = queued_high_water.max(media.audio.queued_duration());
        if let Some(frame) = &media.current {
            let pts = seconds(frame.pts(), media.time_base);
            assert_eq!(pts, 5.0);
            assert!((pts..pts + 0.1).contains(&time));
            return true;
        }
        false
    });
    assert!(
        queued_high_water < 2.2,
        "queued {queued_high_water} s of PCM"
    );
}

#[test]
fn a_short_audio_intro_and_a_seek_into_it_wait_for_the_first_picture_pts() {
    let mut media = leading_audio_fixture(1);
    media
        .start_buffering_with_intro_probe(&leading_audio_path())
        .unwrap();
    until(|| {
        media.advance(0.0).unwrap();
        media.leading_audio() && media.next_pts().is_some()
    });
    assert!(media.audio.paused());
    assert!(media.current.is_none());
    assert_eq!(media.next_pts(), Some(1.0));
    let mut prepared = false;
    media
        .start_leading_audio(|media, frame| {
            assert!(media.audio.paused());
            assert!(media.current.is_none());
            assert_eq!(media.audio.clock(), 0.0);
            assert_eq!(seconds(frame.pts(), media.time_base), 1.0);
            prepared = true;
            Ok::<_, Error>(())
        })
        .unwrap();
    assert!(prepared);
    assert!(!media.audio.paused());
    media.advance(1.0).unwrap();
    assert!(media.current.is_some());

    media.seek_async(0.5).unwrap();
    until(|| {
        media.advance(media.audio.clock()).unwrap();
        media.take_jump() == Some(Jump::Landed)
    });
    assert!(media.audio.paused());
    assert!(media.leading_audio());
    assert!(media.current.is_none());
    media.advance(media.audio.clock()).unwrap();
    assert!(media.current.is_none());
    media
        .start_leading_audio::<Error>(|_, _| panic!("a seek must not prepare the startup picture"))
        .unwrap();
    assert!(!media.audio.paused());
    assert!((0.5..0.55).contains(&media.audio.clock()));
    media.audio.pause(true);
    let paused = media.audio.clock();
    media.advance(paused).unwrap();
    assert!(media.current.is_none());
    assert_eq!(media.audio.clock(), paused);
}

#[test]
fn a_previous_long_vfr_frame_does_not_allow_showing_a_future_picture() {
    let mut media = leading_audio_fixture(1);
    let decoder = media.direct.as_mut().unwrap();
    decoder.frame_step = 0.8;
    let time = decoder.seek_begin(0.5).unwrap();
    until(|| decoder.seek_step(time, Duration::from_millis(4)).unwrap());
    assert!(decoder.leading_audio);
    assert!(decoder.current.is_none());
    assert_eq!(
        seconds(decoder.pending.front().unwrap().pts(), decoder.time_base),
        1.0
    );
}

#[test]
#[ignore = "set RPV_PREROLL_INPUT to a real file with more than two seconds of leading audio"]
fn a_real_file_with_leading_audio_reaches_its_first_picture() {
    let path = std::env::var_os("RPV_PREROLL_INPUT").expect("RPV_PREROLL_INPUT must be set");
    let mut prefs = crate::tracks::Preferences::default();
    if let Ok(language) = std::env::var("RPV_PREROLL_LANGUAGE") {
        prefs.audio.insert(0, language);
    }
    let baseline = std::env::var_os("RPV_PREROLL_BASELINE").is_some();
    let require_sound = std::env::var_os("RPV_PREROLL_REQUIRE_SOUND").is_some();
    let expect_prepare = std::env::var_os("RPV_PREROLL_EXPECT_PREPARE").is_some();
    let mut decoder = Decoder::open_with(Path::new(&path), &prefs).unwrap();
    if require_sound || expect_prepare {
        decoder.audio.enable_test_buffer();
    }
    let mut media = Playback::from_decoder(decoder);
    media.audio.pause(true);
    media.audio.reset(0.0);
    if expect_prepare {
        media
            .start_buffering_with_intro_probe(Path::new(&path))
            .unwrap();
    } else {
        media.start_buffering().unwrap();
    }
    if let Ok(target) = std::env::var("RPV_PREROLL_SEEK") {
        let target = target.parse::<f64>().unwrap();
        media.seek_async(target).unwrap();
        until(|| {
            media.advance(media.audio.clock()).unwrap();
            media.take_jump() == Some(Jump::Landed)
        });
        assert!(media.current.is_none(), "seek displayed a future picture");
        assert!((media.audio.clock() - target).abs() < 0.002);
    }
    let mut block = [0.0_f32; 960];
    if require_sound || expect_prepare {
        until(|| {
            media.advance(media.audio.clock()).unwrap();
            media.leading_audio() && media.audio.queued_duration() > 0.05
        });
        let mut prepared = false;
        media
            .start_leading_audio(|media, frame| {
                assert!(media.audio.paused());
                assert!(media.current.is_none());
                assert_eq!(media.audio.clock(), 0.0);
                assert!(seconds(frame.pts(), media.time_base) > 2.0);
                prepared = true;
                Ok::<_, Error>(())
            })
            .unwrap();
        assert!(
            !expect_prepare || prepared,
            "no video preparation before intro audio"
        );
        media.audio.test_fill(&mut block);
        let audible = block.iter().any(|sample| sample.abs() > 0.001);
        // Some codecs begin with a short priming ramp. Keep REQUIRE_SOUND's immediate check.
        let audible = audible
            || !require_sound
                && (1..10).any(|_| {
                    media.audio.test_fill(&mut block);
                    block.iter().any(|sample| sample.abs() > 0.001)
                });
        assert!(
            audible,
            "leading audio samples were missing at {:.3}",
            media.audio.clock(),
        );
    }
    let started = std::time::Instant::now();
    loop {
        if require_sound || expect_prepare {
            media.audio.test_fill(&mut block);
        }
        let time = media.audio.clock();
        media.advance(time).unwrap();
        if let Some(frame) = &media.current {
            let pts = seconds(frame.pts(), media.time_base);
            if baseline {
                assert!(
                    (0.0..0.25).contains(&pts) && time < 0.25,
                    "first PTS {pts} at audio {time}"
                );
            } else {
                assert!(
                    pts >= 2.0 && (pts..pts + 0.25).contains(&time),
                    "first PTS {pts} at audio {time}"
                );
            }
            eprintln!(
                "first video PTS {pts:.3} at audio {time:.3} in {:.3} s",
                started.elapsed().as_secs_f64()
            );
            break;
        }
        media
            .start_leading_audio(|_, _| Ok::<_, Error>(()))
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "first video picture missing after 8 s (clock {time:.3}, next picture {:?})",
            media.next_pts(),
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn buffered_output_preserves_every_frame_plane_pts_and_eof_duration() {
    use rpv_bridge::BridgeVideoDecoder;
    let mut demux = rpv_mkv::MkvDemuxer::open(&fixture()).unwrap();
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut oracle = BridgeVideoDecoder::new(&info).unwrap();
    let mut expected = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        if packet.stream == info.index {
            oracle.send(&packet).unwrap();
            while let Some(frame) = oracle.receive().unwrap() {
                expected.push(frame);
            }
        }
    }
    oracle.finish().unwrap();
    while let Some(frame) = oracle.receive().unwrap() {
        expected.push(frame);
    }
    assert_eq!(expected.len(), 48);
    let mut media = Playback::open(&fixture()).unwrap();
    // The running simulated clock consumes bounded audio read-ahead.
    media.audio.pause(false);
    media.start_buffering().unwrap();
    for frame in expected {
        let at = seconds(frame.pts, info.time_base) + 0.000_001;
        until(|| {
            media.advance(at).unwrap();
            media.current.as_ref().is_some_and(|f| f.pts() >= frame.pts)
        });
        let Frame::Cpu(actual) = media.current.as_ref().unwrap() else {
            panic!("CPU fixture")
        };
        assert_eq!(actual.pts, frame.pts);
        assert_eq!((actual.width, actual.height), (frame.width, frame.height));
        assert_eq!(actual.planes.len(), frame.planes.len());
        for (actual, expected) in actual.planes.iter().zip(&frame.planes) {
            assert_eq!(actual.stride, expected.stride);
            assert_eq!(actual.data, expected.data);
        }
    }
    until(|| {
        media.advance(10.0).unwrap();
        media.eof
    });
    assert!((1.9..2.1).contains(&media.duration().unwrap().as_secs_f64()));
}

#[test]
fn buffered_seek_and_track_changes_discard_old_generation_without_deadlock() {
    let mut media = Playback::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.advance(0.0).unwrap();
    media.start_buffering().unwrap();
    until(|| {
        media.advance(0.0).unwrap();
        media.pending.len() >= 2
    });
    media.seek(1.0).unwrap();
    assert!((media.audio.clock() - 1.0).abs() < 0.1);
    until(|| {
        media.advance(1.0).unwrap();
        media.current.is_some()
    });
    assert!((seconds(media.current.as_ref().unwrap().pts(), media.time_base) - 1.0).abs() < 0.05);
    let audio = media.audio_index;
    media.cycle_audio().unwrap();
    assert_eq!(media.audio_index, audio);
    assert_eq!(media.audio_index, Some(1));
    assert!((media.audio.clock() - 1.0).abs() < 0.1);
    let subtitle = media.subtitle_index;
    media.cycle_subtitle().unwrap();
    assert_ne!(media.subtitle_index, subtitle);
    media.seek(0.0).unwrap();
    assert_eq!(media.current.as_ref().unwrap().pts(), 0);
}

/// The first packet after a seek takes `SLOW_SEEK`, as decoding up to a far keyframe does.
struct SlowSeek {
    inner: Box<dyn Demuxer>,
    seeking: bool,
}
const SLOW_SEEK: Duration = Duration::from_millis(400);
impl Demuxer for SlowSeek {
    fn streams(&self) -> &[StreamInfo] {
        self.inner.streams()
    }
    fn attachments(&self) -> &[Attachment] {
        self.inner.attachments()
    }
    fn duration(&self) -> Option<Duration> {
        self.inner.duration()
    }
    fn seek(&mut self, time: Duration, mode: SeekMode) -> Result<()> {
        self.seeking = true;
        self.inner.seek(time, mode)
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if std::mem::take(&mut self.seeking) {
            thread::sleep(SLOW_SEEK);
        }
        self.inner.read_packet()
    }
}

#[test]
fn a_slow_seek_lands_on_its_target_and_keeps_the_pause_state() {
    for buffered in [false, true] {
        for paused in [false, true] {
            let mut media = Decoder::open(&fixture()).unwrap();
            media.audio.pause(paused);
            media.advance(0.0).unwrap();
            media.demux = Box::new(SlowSeek {
                inner: media.demux,
                seeking: false,
            });
            let mut media = Playback::from_decoder(media);
            if buffered {
                media.start_buffering().unwrap();
            }
            let started = std::time::Instant::now();
            media.seek(1.0).unwrap();
            let late = media.audio.clock() - 1.0;
            assert!(started.elapsed() >= SLOW_SEEK);
            assert!(
                (0.0..SLOW_SEEK.as_secs_f64() / 2.0).contains(&late),
                "buffered={buffered} paused={paused}: the clock passed the target by {late:.3} s"
            );
            assert_eq!(media.audio.paused(), paused);
        }
    }
}

#[test]
fn dropping_buffered_playback_unblocks_a_full_output_queue() {
    let mut media = Playback::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(0.0).unwrap();
        media.pending.len() >= 4
    });
    let (done, completed) = mpsc::channel();
    let worker = thread::spawn(move || {
        drop(media);
        done.send(()).unwrap();
    });
    completed
        .recv_timeout(Duration::from_secs(5))
        .expect("joining blocked on an undrained output queue");
    worker.join().unwrap();
}

#[test]
fn buffered_unknown_duration_includes_a_longer_audio_tail() {
    for (name, minimum, maximum) in [("no-duration.mkv", 1.9, 2.1), ("audio-tail.mkv", 3.0, 3.1)] {
        let path = fixture().with_file_name(name);
        let mut media = Playback::open(&path).unwrap();
        assert!(media.duration().is_none());
        // The running simulated clock consumes bounded audio read-ahead.
        media.audio.pause(false);
        media.start_buffering().unwrap();
        until(|| {
            media.advance(10.0).unwrap();
            media.eof
        });
        assert!((minimum..maximum).contains(&media.duration().unwrap().as_secs_f64()));
    }
}

#[test]
fn unchanged_five_thousand_cues_leave_four_frame_slots_available() {
    let mut media = Decoder::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.advance(0.0).unwrap();
    media.pending.truncate(4);
    assert_eq!(media.pending.len(), 4);
    media.subtitle_cues = (0..5000)
        .map(|i| crate::subtitle::Cue {
            start: 0.0,
            end: 10000.0,
            text: format!("Caption {i}"),
            styled_text: None,
            ass: None,
            webvtt: None,
            bitmap: None,
        })
        .collect();
    let rich = std::sync::Arc::new(
        rpv_ass::parse_packet(
            &Packet {
                stream: 3,
                pts: Some(0),
                dts: None,
                duration: Some(10000),
                keyframe: true,
                data: b"0,2,Signs,,0,0,0,,Caption 0".to_vec(),
            },
            Rational { num: 1, den: 1000 },
        )
        .unwrap(),
    );
    media.subtitle_cues[0].ass = Some(std::sync::Arc::clone(&rich));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    media.demux = Box::new(GatedDemux {
        inner: media.demux,
        entered: Some(entered_tx),
        release: release_rx,
    });
    let (commands, input) = mpsc::channel();
    let (frames_tx, frames_rx) = mpsc::sync_channel(READY);
    let (output, replies) = mpsc::channel();
    let worker = thread::spawn(move || {
        decode(
            media,
            0,
            input,
            frames_tx,
            output,
            Default::default(),
            Default::default(),
        )
    });
    // Reaching the next read proves that all four initial frames fit without consuming the channel.
    let entered = entered_rx.recv_timeout(Duration::from_secs(5));
    let messages: Vec<_> = replies.try_iter().collect();
    let frames = frames_rx.try_iter().count();
    let captions = messages
        .iter()
        .filter(|m| matches!(m, Output::Cues(_)))
        .count();
    drop(commands);
    drop(replies);
    drop(frames_rx);
    let _ = release_tx.send(());
    worker.join().unwrap();
    assert!(
        entered.is_ok(),
        "caption messages consumed the four frame slots"
    );
    assert_eq!(frames, 4);
    assert_eq!(captions, 1, "unchanged captions were cloned more than once");
    let Output::Cues(slot) = &messages[0] else {
        panic!("expected initial captions")
    };
    let guard = slot.lock().unwrap();
    let (_, _, _, cues) = guard.as_ref().unwrap();
    assert_eq!(cues.len(), 5000);
    assert!(std::sync::Arc::ptr_eq(cues[0].ass.as_ref().unwrap(), &rich));
    assert_eq!(cues[0].ass.as_ref().unwrap().event.style, "Signs");
    assert_eq!(cues.first().unwrap().text, "Caption 0");
    assert_eq!(cues.last().unwrap().text, "Caption 4999");
}

#[test]
fn embedded_ass_reaches_playback_with_styles_and_clears_on_seek() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/fase3-ass-player-test")
        .join(std::process::id().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let ass = dir.join("captions.ass");
    std::fs::write(&ass, "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, OutlineColour, BackColour, BorderStyle, Outline, Shadow, Alignment\nStyle: Signs,Arial,20,&H00FFFFFF,&H00000000,&H00000000,1,0,0,7\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 3,0:00:00.00,0:00:02.00,Signs,Alice,10,20,30,,{\\an8}Hello, world\\NNext\n").unwrap();
    let movie = dir.join("movie.mkv");
    let status = std::process::Command::new("nice")
        .args([
            "-n",
            "19",
            "ffmpeg",
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=64x64:r=24",
            "-i",
        ])
        .arg(&ass)
        .args([
            "-t",
            "0.25",
            "-map",
            "0:v:0",
            "-map",
            "1:s:0",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-threads",
            "1",
            "-c:s",
            "ass",
        ])
        .arg(&movie)
        .status()
        .unwrap();
    assert!(status.success());
    let mut decoder = Decoder::open(&movie).unwrap();
    decoder.subtitle_index = decoder
        .demux
        .streams()
        .iter()
        .find(|stream| stream.codec == Codec::Ass)
        .map(|stream| stream.index);
    decoder.advance(0.0).unwrap();
    assert_eq!(decoder.subtitle_cues.len(), 1);
    let rich = std::sync::Arc::clone(
        decoder.subtitle_cues[0]
            .ass
            .as_ref()
            .expect("decoder discarded ASS event metadata"),
    );
    assert_eq!(rich.event.style, "Signs");
    assert_eq!(rich.event.layer, 3);
    let mut playback = Playback::from_decoder(decoder);
    assert_eq!(playback.subtitle(0.1), "Hello, world\nNext");
    assert_eq!(playback.subtitle_cues().len(), 1);
    assert!(
        playback
            .demux
            .streams()
            .iter()
            .any(|stream| stream.codec == Codec::Ass
                && String::from_utf8_lossy(&stream.extradata).contains("Signs"))
    );
    playback.subtitles_visible = false;
    assert!(playback.subtitle_cues().is_empty());
    playback.subtitles_visible = true;
    playback.seek(0.0).unwrap();
    assert_eq!(
        playback.subtitle_cues().len(),
        1,
        "seek duplicated the dialogue"
    );
    let replay = playback.subtitle_cues()[0].ass.as_ref().unwrap();
    assert!(
        !std::sync::Arc::ptr_eq(&rich, replay),
        "seek retained the old dialogue instead of re-decoding it"
    );
    assert_eq!(playback.subtitle(0.1), "Hello, world\nNext");
}

fn captions_advance_with_a_stalled_frame_queue(eof: bool) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subtitles.mkv");
    let mut media = Decoder::open(&path).unwrap();
    media.audio.pause(true);
    media.subtitle_index = Some(2);
    media.advance(0.0).unwrap();
    if eof {
        media.pending.clear();
        media.eof = true;
    }
    let mut clock = media.audio.control();
    let rest = Arc::new(Rest::default());
    let worker_rest = rest.clone();
    let (commands_tx, commands_rx) = mpsc::channel();
    let (frames_tx, frames_rx) = mpsc::sync_channel(4);
    let (output_tx, output_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        decode(
            media,
            0,
            commands_rx,
            frames_tx,
            output_tx,
            worker_rest,
            Default::default(),
        )
    });
    let mut cue_slot: Option<CueSlot> = None;
    if eof {
        loop {
            match output_rx.recv_timeout(Duration::from_secs(3)).unwrap() {
                Output::Cues(slot) => cue_slot = Some(slot),
                Output::End(..) => break,
                _ => (),
            }
        }
    } else {
        thread::sleep(Duration::from_millis(100));
    }
    clock.reset(6.0);
    // Resetting the clock does not wake a paused decoder. Allow one complete
    // polling interval plus scheduling time before declaring a missed cue.
    let deadline = std::time::Instant::now() + PAUSED_REST + PROMPT;
    let mut cleared = false;
    while std::time::Instant::now() < deadline {
        if let Ok(Output::Cues(slot)) = output_rx.recv_timeout(Duration::from_millis(20)) {
            cue_slot = Some(slot);
        }
        if let Some(slot) = &cue_slot {
            let update = slot.lock().unwrap().take();
            let Some((_, _, _, cues)) = update else {
                continue;
            };
            cleared = cues
                .iter()
                .any(|c| c.start == 5.0 && c.bitmap.as_ref().is_some_and(|b| b.images.is_empty()));
            if cleared {
                break;
            }
        }
    }
    drop(commands_tx);
    drop(frames_rx);
    drop(output_rx);
    rest.wake();
    worker.join().unwrap();
    assert!(cleared, "subtitle reader stopped while video EOF={eof}");
}
#[test]
fn buffered_subtitles_keep_advancing_after_video_eof() {
    captions_advance_with_a_stalled_frame_queue(true);
}
#[test]
fn buffered_subtitles_keep_advancing_when_the_frame_channel_is_full() {
    captions_advance_with_a_stalled_frame_queue(false);
}

#[test]
fn unread_caption_notifications_do_not_keep_expired_bitmap_snapshots_alive() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/subtitles.mkv");
    let mut media = Decoder::open(&path).unwrap();
    media.audio.pause(true);
    media.subtitle_index = Some(2);
    media.advance(0.0).unwrap();
    let expired =
        std::sync::Arc::downgrade(&media.subtitle_cues[0].bitmap.as_ref().unwrap().images);
    let mut clock = media.audio.control();
    let (command_tx, command_rx) = mpsc::channel();
    let (frame_tx, frame_rx) = mpsc::sync_channel(4);
    let (output_tx, output_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        decode(
            media,
            0,
            command_rx,
            frame_tx,
            output_tx,
            Default::default(),
            Default::default(),
        )
    });
    for time in [0.0, 6.0, 8.0, 21.0] {
        clock.reset(time);
        // Nothing wakes the worker here: it must notice on its own.
        thread::sleep(PAUSED_REST + Duration::from_millis(30));
    }
    let retained = expired.upgrade().is_some();
    drop(command_tx);
    drop(frame_rx);
    drop(output_rx);
    worker.join().unwrap();
    assert!(
        !retained,
        "unread cue snapshots retained an expired RGBA bitmap"
    );
}

#[test]
fn buffered_chained_track_metadata_follows_the_worker_without_a_command() {
    let path = crate::playback::ogg_chain_tests::chain(&["a.ogv", "b.ogv", "c.ogv"]);
    let mut media = Playback::open(&path).unwrap();
    media.start_buffering().unwrap();
    until(|| {
        media.advance(2.0).unwrap();
        media.eof
    });
    let stream = media
        .demux
        .streams()
        .iter()
        .find(|s| Some(s.index) == media.audio_index)
        .unwrap();
    assert_eq!(
        stream.codec,
        Codec::Opus,
        "presentation kept the first link's track metadata"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn old_ape_plays_to_the_end_through_the_media_worker() {
    use crate::playback::native_audio_tests::{fixture, with_dsd};
    // Monkey's Audio 3.80: bit coded residuals, the 3.80 predictor.
    let ape = fixture("../rpv-ape/tests/data/old/v3800-c2000.ape");
    let media = with_dsd(&fixture("tests/fixtures/ogg/a.ogv"), &ape);
    assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(10.0).unwrap();
        media.eof
    });
    assert!(media.current.is_some());
}

#[test]
fn aac_ltp_plays_to_the_end_through_the_media_worker() {
    use crate::playback::native_audio_tests::{fixture, with_dsd};
    // AAC LTP stereo: long-term prediction on the native path, no bridge.
    let ltp = fixture("../rpv-aac/tests/data/family/ltp-short.m4a");
    let media = with_dsd(&fixture("tests/fixtures/ogg/a.ogv"), &ltp);
    assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(10.0).unwrap();
        media.eof
    });
    assert!(media.current.is_some());
}

#[test]
fn dsd64_plays_to_the_end_through_the_media_worker() {
    use crate::playback::native_audio_tests::{fixture, with_dsd};
    let dsd = fixture("../rpv-dsd/tests/data/stereo-lsbf.dsf");
    let media = with_dsd(&fixture("tests/fixtures/ogg/a.ogv"), &dsd);
    assert_eq!(media.audio_decoder.as_ref().unwrap().backend(), "native");
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(10.0).unwrap();
        media.eof
    });
    assert!(media.current.is_some());
}

#[test]
fn interlaced_vc1_plays_to_the_end_through_the_media_worker() {
    // WVC1 field pictures (480i, 8 frames at 30000/1001 fps, MKV millisecond
    // clock): the FFmpeg-free build decodes them natively to the last frame.
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv-vc1/tests/data/field-480i.mkv");
    let media = Decoder::open(&path).unwrap();
    assert_eq!(media.video.as_ref().unwrap().backend(), "native");
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    // Hang guard only: 16 unoptimized 720x480 fields take ~4 s alone in a
    // debug build, more beside the parallel suite, so `until`'s 5 s is too tight.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !media.eof {
        assert!(
            std::time::Instant::now() < deadline,
            "media worker did not make progress"
        );
        media.advance(10.0).unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    let last = media.current.as_ref().expect("a presented picture").pts();
    let at = seconds(last, media.time_base);
    assert!((at - 0.233).abs() < 1e-6, "last picture at {at}");
}

#[test]
fn divx3_avi_plays_to_the_end_through_the_media_worker() {
    // DivX ;-) 3.11 fourcc (MS-MPEG-4 v3) with MP3 audio: 30 pictures at 25 fps,
    // the muxer skipped timestamp 1, so the last one is at 30/25 s.
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rpv-mpeg4v/tests/data/msmpeg4/v3-div3-mp3.avi");
    let media = Decoder::open(&path).unwrap();
    assert_eq!(media.video.as_ref().unwrap().backend(), "native");
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(10.0).unwrap();
        media.eof
    });
    let last = media.current.as_ref().expect("a presented picture").pts();
    let at = seconds(last, media.time_base);
    assert!((at - 30.0 / 25.0).abs() < 1e-6, "last picture at {at}");
}

/// Maximum time to wait for the worker to enter `Rest::sleep`.
const WAIT_REST: Duration = Duration::from_secs(5);
/// In test builds `REST`/`PAUSED_REST` is 2 s; waking promptly under CPU guard load stays well
/// under 500 ms (a missed wake would wait the full 2 s).
const PROMPT: Duration = Duration::from_millis(500);

fn wait_rest(media: &Playback) {
    assert!(
        media
            .worker
            .as_ref()
            .unwrap()
            .rest
            .wait_until_sleeping(WAIT_REST),
        "worker never entered rest"
    );
}

fn paused_and_resting(name: &str) -> Playback {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data")
        .join(name);
    let mut media = Playback::open(&path).unwrap();
    media.audio.pause(true);
    media.start_buffering().unwrap();
    wait_rest(&media);
    media
}

#[test]
fn a_resting_decoder_answers_a_command_at_once() {
    let mut media = paused_and_resting("matrix-h264-aac.mkv");
    wait_rest(&media);
    let start = std::time::Instant::now();
    media.seek(0.0).unwrap();
    let seek = start.elapsed();
    assert!(seek < PROMPT, "a seek waited {seek:?}");
}

#[test]
fn a_decoder_that_ended_answers_a_command_at_once() {
    // Without sound, which a paused clock would not let end.
    let mut media = paused_and_resting("h264.mkv");
    // No frame left to take: only the command itself can wake the worker.
    until(|| {
        media.advance(1e9).unwrap();
        media.eof
    });
    media.advance(1e9).unwrap();
    media.advance(1e9).unwrap();
    wait_rest(&media);
    let start = std::time::Instant::now();
    media.seek(0.0).unwrap();
    let seek = start.elapsed();
    assert!(seek < PROMPT, "a seek waited {seek:?}");
}

#[test]
fn a_resting_decoder_fills_a_taken_place_at_once() {
    let mut media = paused_and_resting("matrix-h264-aac.mkv");
    // A full channel: taking every frame it holds never reports an empty one.
    media.advance(0.0).unwrap();
    let taken = media.pending.len() + usize::from(media.current.is_some());
    assert_eq!(taken, READY);
    let deadline = std::time::Instant::now() + PROMPT;
    let mut refilled = 0;
    while refilled == 0 && std::time::Instant::now() < deadline {
        let frames = media.worker.as_ref().unwrap().frames.as_ref().unwrap();
        refilled += frames.try_iter().count();
        if refilled == 0 {
            thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(refilled > 0, "the freed places stayed empty");
}

#[test]
fn a_resting_decoder_is_dropped_at_once() {
    let media = paused_and_resting("matrix-h264-aac.mkv");
    let start = std::time::Instant::now();
    drop(media);
    let close = start.elapsed();
    assert!(close < PROMPT, "closing waited {close:?}");
}

#[test]
fn a_wake_is_kept_through_the_parks_of_the_decoder_itself() {
    let rest = Rest::default();
    rest.wake();
    // What a software decoder does between the wake and the rest.
    thread::scope(|s| {
        s.spawn(|| thread::sleep(Duration::from_millis(5)));
    });
    let start = std::time::Instant::now();
    rest.sleep(Duration::from_secs(5));
    assert!(start.elapsed() < Duration::from_secs(1));
    // And it is used up: the next rest lasts.
    let start = std::time::Instant::now();
    rest.sleep(Duration::from_millis(20));
    assert!(start.elapsed() >= Duration::from_millis(20));
}

/// After a seek every packet takes `PACKET`, so the seek decodes over many slices; with `fail`,
/// the read that many packets in fails.
struct SlowPackets {
    inner: Box<dyn Demuxer>,
    after_seek: Option<usize>,
    fail: Option<usize>,
}
const PACKET: Duration = Duration::from_millis(8);
/// Far above a channel send or a queue drain, far below a seek of `PACKET`s.
const AT_ONCE: Duration = Duration::from_millis(100);
impl Demuxer for SlowPackets {
    fn streams(&self) -> &[StreamInfo] {
        self.inner.streams()
    }
    fn attachments(&self) -> &[Attachment] {
        self.inner.attachments()
    }
    fn duration(&self) -> Option<Duration> {
        self.inner.duration()
    }
    fn seek(&mut self, time: Duration, mode: SeekMode) -> Result<()> {
        self.after_seek = Some(0);
        self.inner.seek(time, mode)
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if let Some(read) = &mut self.after_seek {
            thread::sleep(PACKET);
            *read += 1;
            if Some(*read) == self.fail {
                return Err(Error::Invalid("broken packet".into()));
            }
        }
        self.inner.read_packet()
    }
}

fn slow_buffered(paused: bool, fail: Option<usize>) -> Playback {
    let mut media = Decoder::open(&fixture()).unwrap();
    media.audio.pause(paused);
    media.advance(0.0).unwrap();
    media.demux = Box::new(SlowPackets {
        inner: media.demux,
        after_seek: None,
        fail,
    });
    let mut media = Playback::from_decoder(media);
    media.start_buffering().unwrap();
    until(|| {
        media.advance(0.0).unwrap();
        media.current.is_some()
    });
    media
}

/// Presents as the window does until the seek in flight lands: every presentation returns at
/// once with a picture on screen. The jumps seen, in order, with the picture each put up.
fn land(media: &mut Playback) -> Vec<(Jump, f64)> {
    let mut jumps = Vec::new();
    until(|| {
        let started = std::time::Instant::now();
        media.advance(media.audio.clock()).unwrap();
        assert!(
            started.elapsed() < AT_ONCE,
            "presentation waited {:?} for the seek",
            started.elapsed()
        );
        let shown = media
            .current
            .as_ref()
            .expect("the seek blanked the screen")
            .pts();
        if let Some(jump) = media.take_jump() {
            jumps.push((jump, seconds(shown, media.time_base)));
        }
        media.seeking().is_none()
    });
    jumps
}

#[test]
#[ignore = "run in release mode with RPV_SEEK_PROOF_PATH and RPV_SEEK_PROOF_TARGET"]
fn seek_timing_on_long_media() {
    use std::time::Instant;

    let path = std::env::var_os("RPV_SEEK_PROOF_PATH").expect("proof media path");
    let path = Path::new(&path);
    let target = std::env::var("RPV_SEEK_PROOF_TARGET")
        .expect("proof seek target in seconds")
        .parse::<f64>()
        .unwrap();
    let rounds = std::env::var("RPV_SEEK_PROOF_ROUNDS")
        .ok()
        .map_or(1, |n| n.parse::<usize>().unwrap());
    let mut reference = Decoder::open(path).unwrap();
    reference.disable_seek_skip = true;
    reference.audio.enable_test_buffer();
    reference.audio.pause(true);
    assert!(reference.duration().unwrap().as_secs_f64() > target);
    reference.seek(target).unwrap();
    let Frame::Cpu(expected) = reference.current.take().unwrap() else {
        panic!("software decoding expected");
    };
    let track = reference.audio_index.expect("proof media audio track");
    reference.advance(target + 0.25).unwrap();
    let codec = &reference
        .demux
        .streams()
        .iter()
        .find(|stream| stream.index == reference.video_index)
        .unwrap()
        .codec;
    let expected_audio = reference.audio.control().test_queued_samples();
    assert!(
        expected_audio.len() >= 4096,
        "seek reference needs playable sound"
    );
    eprintln!(
        "seek_media codec={codec:?} duration_s={:.3} size={}x{} format={:?} track={track}",
        reference.duration().unwrap().as_secs_f64(),
        expected.width,
        expected.height,
        expected.format,
    );
    drop(reference);

    for round in 0..rounds {
        let mut decoder = Decoder::open(path).unwrap();
        decoder.audio.enable_test_buffer();
        decoder.audio.pause(true);
        decoder.advance(0.0).unwrap();
        let mut media = Playback::from_decoder(decoder);
        media.start_buffering().unwrap();
        let sent = Instant::now();
        media.seek_async(target).unwrap();
        let enqueue = sent.elapsed();
        let mut preview = None;
        let mut max_advance = Duration::ZERO;
        let mut advances = 0;
        let landed = loop {
            let start = Instant::now();
            media.advance(media.audio.clock()).unwrap();
            max_advance = max_advance.max(start.elapsed());
            advances += 1;
            assert!(media.audio.paused());
            let shown = media
                .current
                .as_ref()
                .expect("seek blanked the picture")
                .pts();
            match media.take_jump() {
                Some(Jump::Preview) => {
                    assert!(preview.replace((sent.elapsed(), shown)).is_none());
                }
                Some(Jump::Landed) => break sent.elapsed(),
                None => (),
            }
            assert!(
                sent.elapsed() < Duration::from_secs(60),
                "seek never landed"
            );
            thread::sleep(Duration::from_millis(1));
        };
        let Frame::Cpu(actual) = media.current.take().unwrap() else {
            panic!("software decoding expected");
        };
        let actual_time = seconds(actual.pts, media.time_base);
        let preview_ms = preview.map(|(t, _)| t.as_secs_f64() * 1000.0);
        let preview_pts = preview.map(|(_, pts)| seconds(pts, media.time_base));
        eprintln!(
            "seek_sample round={round} target_s={target:.3} enqueue_ms={:.3} preview_ms={preview_ms:?} preview_s={preview_pts:?} landed_ms={:.3} landed_s={actual_time:.3} max_advance_ms={:.3} advances={advances}",
            enqueue.as_secs_f64() * 1000.0,
            landed.as_secs_f64() * 1000.0,
            max_advance.as_secs_f64() * 1000.0,
        );
        assert_eq!(media.seeking(), None);
        assert_eq!(media.audio_index, Some(track));
        assert!((media.audio.clock() - target).abs() < 1e-3);
        assert_eq!(actual.pts, expected.pts);
        assert_eq!(actual.planes.len(), expected.planes.len());
        assert!(
            actual
                .planes
                .iter()
                .zip(&expected.planes)
                .all(|(a, b)| a.data == b.data)
        );
        let (preview_at, preview_pts) = preview.expect("long seek must show a preview");
        assert!(preview_at < landed && preview_pts < actual.pts);
        until(|| {
            media.advance(target).unwrap();
            media.audio.queued_duration() >= 0.1
        });
        let audio = media.audio.test_queued_samples();
        assert!(audio.len() >= 4096, "seek did not queue sound again");
        assert!(
            audio[..4096] == expected_audio[..4096],
            "stale or missing sound"
        );
    }
}

#[test]
fn an_async_seek_returns_at_once_shows_its_keyframe_then_lands_and_keeps_the_pause_state() {
    for paused in [false, true] {
        let mut media = slow_buffered(paused, None);
        let started = std::time::Instant::now();
        media.seek_async(1.0).unwrap();
        assert!(
            started.elapsed() < AT_ONCE,
            "seek_async waited {:?}",
            started.elapsed()
        );
        assert_eq!(media.seeking(), Some(1.0));
        // Async seek holds audio immediately on the caller thread before worker demux.seek().
        assert!(media.audio.paused(), "seek_async must hold audio at once");
        let jumps = land(&mut media);
        let kinds: Vec<_> = jumps.iter().map(|j| j.0).collect();
        assert_eq!(kinds, [Jump::Preview, Jump::Landed], "paused={paused}");
        let (preview, landed) = (jumps[0].1, jumps[1].1);
        assert!(
            preview < landed,
            "the preview {preview} is not before {landed}"
        );
        assert!((landed - 1.0).abs() < 0.05, "landed at {landed}");
        // Async seek ends held so the UI thread resumes via resume_after(until) with zero race.
        assert!(
            media.audio.paused(),
            "async seek must stay held until presentation resumes (paused={paused})"
        );
        assert!((media.audio.clock() - 1.0).abs() < 0.1);
    }
}

#[test]
fn space_during_async_seek_is_never_overwritten_by_worker() {
    let mut media = slow_buffered(false, None);
    media.seek_async(1.0).unwrap();
    assert!(media.audio.paused());
    // Even if audio started unpaused and the user pauses mid-seek, worker landing stays paused.
    let jumps = land(&mut media);
    assert_eq!(jumps.last().unwrap().0, Jump::Landed);
    assert!(media.audio.paused());
}

#[test]
fn a_newer_seek_cancels_the_one_in_flight_and_old_pictures_never_show() {
    let mut media = slow_buffered(true, None);
    media.seek_async(30.0).unwrap();
    let past_end = media.seeking().unwrap();
    assert!(
        past_end < 2.1,
        "the target past the end stayed at {past_end}"
    );
    media.seek_async(1.5).unwrap();
    thread::sleep(Duration::from_millis(20));
    media.seek_async(0.5).unwrap();
    assert_eq!(media.seeking(), Some(0.5));
    let jumps = land(&mut media);
    assert_eq!(jumps.last().unwrap().0, Jump::Landed);
    assert!((jumps.last().unwrap().1 - 0.5).abs() < 0.05);
    for _ in 0..50 {
        media.advance(0.5).unwrap();
        let shown = seconds(media.current.as_ref().unwrap().pts(), media.time_base);
        assert!(
            (shown - 0.5).abs() < 0.05,
            "a picture at {shown} replaced the target"
        );
        assert!(media.take_jump().is_none());
        thread::sleep(Duration::from_millis(1));
    }
    // A blocking command right behind an async seek replaces it and answers.
    media.seek_async(1.0).unwrap();
    media.seek(0.0).unwrap();
    assert_eq!(media.seeking(), None);
    assert_eq!(
        media.take_jump(),
        Some(Jump::Landed),
        "the replaced seek never settles"
    );
    assert_eq!(media.current.as_ref().unwrap().pts(), 0);
}

#[test]
fn an_error_in_the_middle_of_a_seek_reaches_the_window() {
    let mut media = slow_buffered(true, Some(5));
    media.seek_async(1.0).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while media.advance(media.audio.clock()).is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "the error never arrived"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_blocking_seek_through_the_worker_lands_on_the_same_picture_as_without_it() {
    let picture = |buffered: bool| {
        let mut media = Playback::open(&fixture()).unwrap();
        media.audio.pause(true);
        media.advance(0.0).unwrap();
        if buffered {
            media.start_buffering().unwrap();
        }
        media.seek(1.0).unwrap();
        let Some(Frame::Cpu(f)) = media.current.take() else {
            panic!("CPU fixture")
        };
        (
            f.pts,
            f.planes.into_iter().map(|p| p.data).collect::<Vec<_>>(),
        )
    };
    assert_eq!(picture(true), picture(false));
}

#[test]
fn a_track_change_returns_at_once_keeps_the_picture_and_lands_where_it_was() {
    for paused in [true, false] {
        let mut media = slow_buffered(paused, None);
        // The fixture's one audio track: the cycle has nothing to change and never seeks.
        let audio = media.audio_index;
        media.cycle_audio().unwrap();
        assert_eq!(media.audio_index, audio);
        assert_eq!(media.seeking(), None);

        let subtitle = media.subtitle_index;
        let at = media.audio.clock();
        let started = std::time::Instant::now();
        media.cycle_subtitle().unwrap();
        assert!(
            started.elapsed() < AT_ONCE,
            "the subtitle change waited {:?}",
            started.elapsed()
        );
        assert_ne!(
            media.subtitle_index, subtitle,
            "the new track is not named at once"
        );
        assert!(
            media.subtitle_cues().is_empty(),
            "the old track's lines stayed"
        );
        let chosen = media.subtitle_index;
        let jumps = land(&mut media);
        let kinds: Vec<_> = jumps.iter().map(|j| j.0).collect();
        assert_eq!(kinds, [Jump::Landed], "a track change flashed a keyframe");
        assert!(
            (jumps[0].1 - at).abs() < 0.1,
            "landed at {} from {at}",
            jumps[0].1
        );
        assert_eq!(media.subtitle_index, chosen);
        assert!(
            media.audio.paused(),
            "async track change ends held until presentation resumes (paused={paused})"
        );
    }
}

#[test]
fn a_track_change_during_a_seek_lands_on_the_seek_target_with_the_new_track() {
    let mut media = slow_buffered(true, None);
    media.seek_async(1.0).unwrap();
    thread::sleep(Duration::from_millis(20));
    let subtitle = media.subtitle_index;
    media.cycle_subtitle().unwrap();
    assert_eq!(media.seeking(), Some(1.0));
    let jumps = land(&mut media);
    let (last, shown) = *jumps.last().unwrap();
    assert_eq!(last, Jump::Landed);
    assert!((shown - 1.0).abs() < 0.05, "landed at {shown}");
    assert_ne!(media.subtitle_index, subtitle);
    assert!(media.audio.paused());
    assert!((media.audio.clock() - 1.0).abs() < 0.1);
}

#[test]
fn a_track_that_is_not_in_the_file_is_refused_before_anything_changes() {
    let mut media = slow_buffered(true, None);
    media.sidecar_shown = true;
    let tracks = (media.audio_index, media.subtitle_index);
    assert!(media.select_audio(u32::MAX).is_err());
    assert!(media.select_subtitle(Some(u32::MAX)).is_err());
    assert_eq!((media.audio_index, media.subtitle_index), tracks);
    assert!(
        media.sidecar_shown,
        "a refused track hid the file beside the video"
    );
    assert_eq!(media.seeking(), None);
}

#[test]
fn the_handle_cycles_tracks_in_the_decoder_order() {
    let mut decoder = Decoder::open(&fixture()).unwrap();
    decoder.audio.pause(true);
    decoder.advance(0.0).unwrap();
    let mut media = Playback::open(&fixture()).unwrap();
    media.audio.pause(true);
    media.advance(0.0).unwrap();
    media.start_buffering().unwrap();
    for _ in 0..4 {
        decoder.cycle_audio().unwrap();
        media.cycle_audio().unwrap();
        land(&mut media);
        assert_eq!(media.audio_index, decoder.audio_index);
        decoder.cycle_subtitle().unwrap();
        media.cycle_subtitle().unwrap();
        land(&mut media);
        assert_eq!(media.subtitle_index, decoder.subtitle_index);
    }
}
