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
        .and_then(|s| s.parse().ok())
        .unwrap_or(3.0)
}

struct Played {
    demux: &'static str,
    video: &'static str,
    audio: &'static str,
    frames: usize,
    last_pts: f64,
    audio_end: f64,
}

fn play(path: &Path) -> Result<Played> {
    let source = crate::playback_source::open(path)?;
    let demux = source.backend;
    let mut media = Decoder::from_source(path, source, &Default::default())?;
    media.audio.pause(true);
    let played = played();
    let target = media
        .duration()
        .map_or(played, |d| played.min(d.as_secs_f64() - 0.2))
        .max(0.2);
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
                let video_ok = p.video == "still" && p.frames == 1 || p.last_pts >= 1.0;
                let audio_ok = p.audio == "none" || p.audio_end >= 1.0;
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
