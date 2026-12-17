//! Real files listed one per line in `RPV_SAMPLE_LIST`, read-only: each must open and play
//! its first seconds through the media worker's decoder (`Decoder::advance`, what the
//! `rpv-media` thread runs), on the CPU decoders since no Vulkan device is bound. Each line
//! of the report names the demux, video and audio backends, so a build without the `ffmpeg`
//! feature shows which files would need it.
//!
//! ```text
//! RPV_SAMPLE_LIST=files.txt python3 scripts/cpu-proof-guard.py --heavy -- cargo test \
//!     -j 4 --release -p rpv real_sample_plays_its_first_seconds -- --ignored --nocapture
//! ```
use super::*;
use std::time::Instant;

/// Seconds played from the start of each file (`RPV_SAMPLE_SECONDS`, default 3).
fn played() -> f64 {
    std::env::var("RPV_SAMPLE_SECONDS")
        .ok()
        .map(|s| s.parse::<f64>().expect("numeric RPV_SAMPLE_SECONDS"))
        .inspect(|s| assert!(s.is_finite() && *s > 0.0))
        .unwrap_or(3.0)
}

struct Played {
    demux: &'static str,
    video: &'static str,
    audio: &'static str,
    frames: usize,
    last_pts: f64,
    audio_end: f64,
    target: f64,
    video_end: f64,
    missing_audio: bool,
}

fn play(path: &Path) -> Result<Played> {
    let source = crate::playback_source::open(path)?;
    let demux = source.backend;
    let mut media = Decoder::from_source(path, source, &Default::default())?;
    media.audio.pause(true);
    let played = played();
    let target = media
        .duration()
        .filter(|d| !d.is_zero())
        .map_or(played, |d| played.min(d.as_secs_f64()));
    let (mut frames, mut shown, mut last_pts) = (0, None, 0.0);
    let mut time = 0.0;
    while time <= target {
        media.advance(time)?;
        if let Some(frame) = &media.current
            && shown != Some(frame.identity())
        {
            shown = Some(frame.identity());
            frames += 1;
            last_pts = seconds(frame.pts(), media.time_base);
        }
        if media.eof && media.pending.is_empty() {
            break;
        }
        time += 1.0 / 48.0;
    }
    if std::env::var_os("RPV_SAMPLE_DEBUG").is_some() {
        eprintln!(
            "debug eof={} pending={} decoded_end={:.3} time={time:.3} target={target:.3}",
            media.eof,
            media.pending.len(),
            media.decoded_end
        );
    }
    Ok(Played {
        demux,
        video: media.video.as_ref().map_or("still", |v| v.backend()),
        audio: media.audio_decoder.as_ref().map_or("none", |a| a.backend()),
        frames,
        last_pts,
        audio_end: media.decoded_audio_end,
        target,
        video_end: media.decoded_end,
        missing_audio: !media.refused_audio.is_empty() && media.audio_decoder.is_none(),
    })
}

#[test]
#[ignore = "real files listed in RPV_SAMPLE_LIST, read-only; release build"]
fn real_sample_plays_its_first_seconds() {
    let list = std::env::var("RPV_SAMPLE_LIST").expect("RPV_SAMPLE_LIST");
    let list = std::fs::read_to_string(list).unwrap();
    let (mut played, mut failed) = (0, Vec::new());
    for line in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let path = Path::new(line);
        let start = Instant::now();
        let result = std::panic::catch_unwind(|| play(path));
        let took = start.elapsed().as_secs_f64();
        match result {
            Ok(Ok(p)) => {
                // Video: pictures up to the end of the window; audio: decoded that far.
                let video_ok =
                    p.frames > 0 && (p.video == "still" || p.video_end + 0.05 >= p.target);
                let audio_ok = !p.missing_audio
                    && (p.audio == "none" || (p.audio_end > 0.0 && p.audio_end + 0.05 >= p.target));
                let verdict = if video_ok && audio_ok {
                    "PLAYS"
                } else {
                    "SHORT"
                };
                eprintln!(
                    "{verdict} demux={} video={} audio={} frames={} last={:.3} audio_end={:.3} \
                     {took:.1}s {line}",
                    p.demux, p.video, p.audio, p.frames, p.last_pts, p.audio_end
                );
                if video_ok && audio_ok {
                    played += 1;
                } else {
                    failed.push(line.to_owned());
                }
            }
            Ok(Err(error)) => {
                eprintln!("ERROR {error} {took:.1}s {line}");
                failed.push(line.to_owned());
            }
            Err(_) => {
                eprintln!("PANIC {took:.1}s {line}");
                failed.push(line.to_owned());
            }
        }
    }
    eprintln!("sample: {played} play, {} fail", failed.len());
    assert!(played > 0 || !failed.is_empty(), "empty sample list");
    assert!(failed.is_empty(), "{failed:#?}");
}

/// Each listed file's presentation through the media worker, one line per 1/48 s step:
/// the clock, the picture shown (its PTS in microseconds, as the timing CSV logs it), the
/// end of stream and the subtitle intervals, for the first 5 s and then after each seek in
/// `RPV_TRACE_SEEKS` (`target:seconds,...`, default `3:1`). A change that must not move
/// timing leaves this output byte-identical. How far audio and video are decoded ahead is
/// left out: frame-threaded decoders make it differ from run to run.
///
/// ```text
/// RPV_SAMPLE_LIST=files.txt RPV_TRACE_OUT=trace.txt python3 scripts/cpu-proof-guard.py \
///     --heavy -- cargo test -j 4 --release -p rpv presentation_trace -- --ignored
/// ```
#[test]
#[ignore = "real files listed in RPV_SAMPLE_LIST, read-only; release build"]
fn presentation_trace() {
    use std::fmt::Write;
    let list = std::fs::read_to_string(std::env::var("RPV_SAMPLE_LIST").unwrap()).unwrap();
    let mut out = String::new();
    for line in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        writeln!(out, "file {line}").unwrap();
        let mut media = match Decoder::open(Path::new(line)) {
            Ok(media) => media,
            Err(error) => {
                writeln!(out, "error {error}").unwrap();
                continue;
            }
        };
        media.audio.pause(true);
        let seeks = std::env::var("RPV_TRACE_SEEKS").unwrap_or_else(|_| "3:1".into());
        let windows = seeks.split(',').map(|seek| {
            let (target, span) = seek.split_once(':').unwrap();
            let target: f64 = target.parse().unwrap();
            (target, target + span.parse::<f64>().unwrap())
        });
        for (from, until) in std::iter::once((0.0, 5.0)).chain(windows) {
            if from > 0.0 {
                media.seek(from).unwrap();
                writeln!(out, "seek {from}").unwrap();
            }
            let mut time: f64 = from;
            while time <= until {
                media.advance(time).unwrap();
                let pts = media
                    .current
                    .as_ref()
                    .map(|f| (seconds(f.pts(), media.time_base) * 1e6).round() as i64);
                let cues: Vec<_> = media
                    .subtitle_cues
                    .iter()
                    .map(|c| format!("{:.6}-{:.6}", c.start, c.end))
                    .collect();
                writeln!(out, "{time:.6} {pts:?} eof={} cues={cues:?}", media.eof).unwrap();
                time += 1.0 / 48.0;
            }
        }
        writeln!(out, "duration {:?}", media.duration()).unwrap();
    }
    std::fs::write(std::env::var("RPV_TRACE_OUT").unwrap(), out).unwrap();
}

// A 440 Hz tone through the same output callback that drops late samples.
// The stalled worker branch models a full channel with one decoded frame retained.
fn check_tone(path: &Path, worker: bool, from: f64, ticks: usize) {
    let mut media = Decoder::open(path).unwrap();
    media.audio.enable_test_buffer();
    if from > 0.0
        && let Some(alternate) = media
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio && Some(s.index) != media.audio_index)
            .map(|s| s.index)
    {
        media.advance(0.0).unwrap();
        media.choose_audio(alternate).unwrap();
    }
    if from > 0.0 {
        media.seek(from).unwrap();
    }
    let mut silent = 0;
    let mut data = [0.0; 960];
    for tick in 0..ticks {
        let now = from + tick as f64 * 0.01;
        if worker {
            while media
                .pending
                .front()
                .is_some_and(|frame| seconds(frame.pts(), media.time_base) <= now)
            {
                media.pending.pop_front();
            }
            media.pump_for(now, false, 1, None, true, false).unwrap();
        } else {
            media.advance(now).unwrap();
        }
        media.audio.test_fill(&mut data);
        if tick >= 20 && data.iter().all(|x| x.abs() < 0.001) {
            if silent < 12 {
                eprintln!(
                    "silent t={now:.3} decoded={:.3} queued={:.3} deferred={}",
                    media.decoded_audio_end,
                    media.audio.queued_duration(),
                    media.deferred_video.len()
                );
            }
            silent += 1;
        }
    }
    assert_eq!(
        silent,
        0,
        "silent 10 ms blocks in {} (worker={worker}, start={from})",
        path.display()
    );
}

#[test]
fn missing_mpeg_timestamps_do_not_rewind_video_on_seek() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/late-audio.vob");
    let mut media = Decoder::open(&path).unwrap();
    media.audio.pause(true);
    for target in [2.04, 1.96, 0.25, 2.75] {
        media.seek(target).unwrap();
        for tick in 0..12 {
            let at = target + tick as f64 / 30.0;
            media.advance(at).unwrap();
            let pts = seconds(media.current.as_ref().unwrap().pts(), media.time_base);
            assert!((at - pts).abs() < 0.034, "at {at} showed {pts}");
        }
    }
}

#[test]
fn late_audio_survives_a_full_video_queue() {
    // Generated 4 s testsrc2 64x48 at 30 Hz, MPEG-2 + 48 kHz AC-3 sine, 700 ms mux delay.
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/late-audio.vob");
    for worker in [false, true] {
        check_tone(&path, worker, 0.0, 340);
        check_tone(&path, worker, 1.2, 200);
    }
}

#[test]
#[ignore = "continuous 440 Hz test material with at least 61 seconds of video and sound"]
fn continuous_audio_output() {
    let list = std::fs::read_to_string(std::env::var("RPV_SAMPLE_LIST").unwrap()).unwrap();
    assert!(!list.trim().is_empty());
    for path in list.lines().filter(|line| !line.is_empty()) {
        for worker in [false, true] {
            check_tone(Path::new(path), worker, 0.0, 6000);
            check_tone(Path::new(path), worker, 20.0, 200);
        }
    }
}

#[test]
#[ignore = "nine seconds of identical tones on two audio tracks"]
fn continuous_after_track_switch() {
    let list = std::fs::read_to_string(std::env::var("RPV_SAMPLE_LIST").unwrap()).unwrap();
    assert!(!list.trim().is_empty());
    for path in list.lines().filter(|line| !line.is_empty()) {
        let media = Decoder::open(Path::new(path)).unwrap();
        assert!(
            media
                .demux
                .streams()
                .iter()
                .filter(|s| s.kind == StreamKind::Audio)
                .count()
                >= 2,
            "{path}"
        );
        for worker in [false, true] {
            check_tone(Path::new(path), worker, 2.0, 500);
        }
    }
}

#[test]
#[ignore = "preferred Japanese track refused, working Portuguese alternate"]
fn mixed_tracks_in_worker() {
    let list = std::fs::read_to_string(std::env::var("RPV_SAMPLE_LIST").unwrap()).unwrap();
    assert!(!list.trim().is_empty());
    for path in list.lines().filter(|line| !line.is_empty()) {
        for first in ["ja", "pt"] {
            let prefs = crate::tracks::Preferences {
                audio: vec![first.into(), "pt".into()],
                ..Default::default()
            };
            let mut p = Playback::open_with(Path::new(path), &prefs).unwrap();
            let active = p.audio_index.expect("compatible audio");
            let info = p
                .demux
                .streams()
                .iter()
                .find(|s| s.index == active)
                .unwrap();
            assert_eq!(
                crate::tracks::track_language(info).as_deref(),
                Some("por"),
                "{path}"
            );
            assert_eq!(p.audio_fallback, first == "ja", "{path}");
            p.audio.pause(true);
            p.start_buffering().unwrap();
            assert!(p.select_audio(1).is_err());
            assert_eq!(p.audio_index, Some(active));
            assert!(p.seeking().is_none());
            p.restore_async(
                &crate::controls::Position {
                    path: path.into(),
                    seconds: 1.0,
                    audio_idx: 1,
                    sub_idx: -1,
                },
                true,
            )
            .unwrap();
            let until = Instant::now() + Duration::from_secs(8);
            while p.seeking().is_some() {
                p.advance(1.0).unwrap();
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            assert!(p.current.is_some());
            assert_eq!(p.audio_index, Some(active));
        }
    }
}
