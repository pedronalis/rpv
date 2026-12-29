//! Opt-in whole-episode proof of the audio output path the isolated timing runs cannot reach:
//! they use the silent test clock, which skips rate conversion and the output callback. Here
//! the native decoder's PCM goes through `Audio::enqueue` (rate conversion, placement) and the
//! output callback, pulled in 1024-frame quanta as a 48 kHz PipeWire device would, and every
//! 10 s window is compared with FFmpeg's SoXR conversion of the same track. Never opens an
//! audio device, a window or Vulkan.
//!
//! ```text
//! RPV_AUDIO_FILE=episode.mkv python3 scripts/cpu-proof-guard.py --heavy -- cargo test -j 4 \
//!     --release -p rpv whole_episode_output_keeps_time -- --ignored --nocapture
//! ```
use super::*;
use rpv_core::{Error, StreamKind};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

const RATE: u32 = 48_000;
const QUANTUM: usize = 1_024;
const WINDOW: usize = 10 * RATE as usize;
const MARGIN: usize = 8;

struct Oracle(Child);
impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Default)]
struct Windows {
    compared: usize,
    silent: usize,
    shifted: usize,
    worst_db: f64,
    worst_at: f64,
}
impl Windows {
    /// Compares the first window of both interleaved stereo buffers, then drops it.
    fn take(&mut self, ours: &mut Vec<f32>, reference: &mut Vec<f32>, index: usize) {
        let at = |lag: i64| {
            let (mut difference, mut power) = (0f64, 0f64);
            for n in MARGIN..MARGIN + WINDOW {
                for c in 0..2 {
                    let r = f64::from(reference[((n as i64 + lag) as usize) * 2 + c]);
                    difference += (f64::from(ours[n * 2 + c]) - r).powi(2);
                    power += r * r;
                }
            }
            (difference, power)
        };
        let (difference, power) = at(0);
        if power < 1e-6 * WINDOW as f64 {
            self.silent += 1;
        } else {
            let db = |(d, p): (f64, f64)| 10.0 * (d.max(1e-30) / p).log10();
            let lag = (-4..=4i64).min_by(|&a, &b| db(at(a)).total_cmp(&db(at(b))));
            if lag != Some(0) {
                self.shifted += 1;
                eprintln!("window {index}: best lag {lag:?} frames");
            }
            let value = db((difference, power));
            if self.compared == 0 || value > self.worst_db {
                self.worst_db = value;
                self.worst_at = (index * WINDOW) as f64 / f64::from(RATE);
            }
            self.compared += 1;
        }
        ours.drain(..WINDOW * 2);
        reference.drain(..WINDOW * 2);
    }
}

#[test]
#[ignore = "CPU whole-episode output proof: set RPV_AUDIO_FILE and optional RPV_AUDIO_ORDINAL; release, system FFmpeg"]
fn whole_episode_output_keeps_time_with_ffmpeg_soxr() {
    let path = PathBuf::from(std::env::var_os("RPV_AUDIO_FILE").expect("RPV_AUDIO_FILE"));
    let ordinal: usize = std::env::var("RPV_AUDIO_ORDINAL")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    let mut source = crate::playback_source::open(&path).unwrap();
    assert_eq!(
        source.backend, "native",
        "container escaped the native proof"
    );
    let stream = source
        .demux
        .streams()
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .nth(ordinal)
        .expect("audio ordinal")
        .clone();
    assert_ne!(
        stream.sample_rate, RATE,
        "pick a track the converter must resample"
    );
    let mut decoder =
        crate::playback_audio::Decoder::from_demux(&stream, source.demux.as_ref(), true).unwrap();
    assert_eq!(decoder.backend(), "native");

    let mut cmd = Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| {
        if cfg!(windows) {
            "ffmpeg".into()
        } else {
            "/usr/bin/ffmpeg".into()
        }
    }));
    cmd.args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
        .arg(&path)
        .args(["-map", &format!("0:a:{ordinal}"), "-ac", "2", "-af"])
        .arg(format!("aresample={RATE}:resampler=soxr"))
        .args(["-f", "f32le", "-"]);
    let mut oracle = Oracle(cmd.stdout(Stdio::piped()).spawn().unwrap());
    let mut pipe = oracle.0.stdout.take().unwrap();

    let mut audio = Audio::new(true);
    audio.simulated = false;
    audio.rate = RATE;
    audio.channels = 2;
    let tolerance = f64::from(join_tolerance(RATE));
    let (mut drift, mut beyond, mut gaps, mut device_frames) = (0f64, 0usize, 0usize, 0u64);
    let (mut ours, mut reference) = (Vec::<f32>::new(), Vec::<f32>::new());
    let mut windows = Windows::default();
    let mut window_index = 0;
    let mut reference_done = false;
    let mut raw = vec![0u8; QUANTUM * 2 * 4];

    // Places one decoded frame exactly as the media worker does, measuring how far its pts lies
    // from where the running converter segment would put it.
    let mut place = |audio: &mut Audio, frame: AudioFrame, tb: rpv_core::Rational| {
        let pts = crate::playback::seconds(frame.pts, tb);
        {
            let s = audio.state.lock().unwrap();
            if let (Some(segment), Some(end), true) =
                (&audio.converter.segment, s.queued_end, s.initialized)
            {
                let desired = ((pts - s.start) * f64::from(RATE)).round();
                let offset = desired - (end as f64 + segment.lag(RATE));
                drift = drift.max(offset.abs());
                if offset.abs() > tolerance {
                    beyond += 1;
                }
            }
        }
        audio.enqueue(&frame, pts);
    };
    // One device period: the callback fills QUANTUM frames; the oracle supplies the same span.
    let mut pull = |audio: &Audio,
                    ours: &mut Vec<f32>,
                    reference: &mut Vec<f32>,
                    windows: &mut Windows,
                    window_index: &mut usize,
                    reference_done: &mut bool| {
        let mut out = [0f32; QUANTUM * 2];
        {
            let mut s = audio.state.lock().unwrap();
            if let Some(&(start, _)) = s.blocks.front()
                && start > s.played as i64
            {
                gaps += ((start - s.played as i64) as usize).min(QUANTUM);
            }
            fill(&mut out, &mut s, RATE, 2, 0.0);
        }
        device_frames += QUANTUM as u64;
        ours.extend_from_slice(&out);
        if !*reference_done {
            let mut filled = 0;
            while filled < raw.len() {
                match pipe.read(&mut raw[filled..]).unwrap() {
                    0 => {
                        *reference_done = true;
                        break;
                    }
                    n => filled += n,
                }
            }
            reference.extend(
                raw[..filled]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b)),
            );
        }
        while ours.len() >= (WINDOW + 2 * MARGIN) * 2
            && reference.len() >= (WINDOW + 2 * MARGIN) * 2
        {
            windows.take(ours, reference, *window_index);
            *window_index += 1;
        }
    };

    let mut rejected = 0usize;
    let mut reference_frames = 0u64;
    while let Some(packet) = source.demux.read_packet().unwrap() {
        match decoder.send_demuxed(&packet, source.demux.as_ref(), |frame, tb| {
            place(&mut audio, frame, tb)
        }) {
            Err(Error::Invalid(_)) => rejected += 1,
            result => {
                result.unwrap();
            }
        }
        assert_eq!(decoder.backend(), "native", "unsupported native variant");
        // Keep about one second queued, as the worker's read-ahead does, before the device pulls.
        while audio.state.lock().unwrap().samples.len() / 2 > RATE as usize {
            pull(
                &audio,
                &mut ours,
                &mut reference,
                &mut windows,
                &mut window_index,
                &mut reference_done,
            );
        }
    }
    decoder.finish().unwrap();
    let time_base = decoder.time_base();
    while let Some(frame) = decoder.receive().unwrap() {
        place(&mut audio, frame, time_base);
    }
    audio.finish();
    let queued_total = {
        let s = audio.state.lock().unwrap();
        s.played + (s.samples.len() / 2) as u64
    };
    while !audio.state.lock().unwrap().samples.is_empty() {
        pull(
            &audio,
            &mut ours,
            &mut reference,
            &mut windows,
            &mut window_index,
            &mut reference_done,
        );
    }
    // Count the oracle's whole length, including what the comparison windows never reached.
    reference_frames += (window_index * WINDOW) as u64 + (reference.len() / 2) as u64;
    let mut rest = Vec::new();
    pipe.read_to_end(&mut rest).unwrap();
    reference_frames += (rest.len() / 8) as u64;
    assert!(oracle.0.wait().unwrap().success());

    let (segments, start) = (audio.converter.segments, audio.state.lock().unwrap().start);
    let ms = |frames: f64| frames * 1e3 / f64::from(RATE);
    eprintln!(
        "source {} Hz -> {RATE} Hz, start {start:.6} s, {segments} converter segment(s), \
         {rejected} rejected packet(s)",
        stream.sample_rate
    );
    eprintln!(
        "player output {queued_total} frames ({:.3} s), FFmpeg SoXR {reference_frames} frames, \
         difference {} frames",
        queued_total as f64 / f64::from(RATE),
        queued_total as i64 - reference_frames as i64
    );
    eprintln!(
        "pts vs output timeline: worst {:.3} ms, {beyond} block(s) beyond {:.1} ms; \
         underrun gaps {gaps} frames over {device_frames} device frames",
        ms(drift),
        ms(tolerance)
    );
    eprintln!(
        "windows: {} compared, {} silent, {} shifted; worst {:.1} dB at {:.0} s",
        windows.compared, windows.silent, windows.shifted, windows.worst_db, windows.worst_at
    );
    assert!(windows.compared > 0);
    assert_eq!(windows.shifted, 0, "output drifted against FFmpeg");
    assert_eq!(beyond, 0, "a block left its timeline");
    assert_eq!(
        segments, 1,
        "the converter restarted inside a continuous track"
    );
    assert_eq!(gaps, 0, "the output callback ran dry mid-track");
    assert!(
        (queued_total as i64 - reference_frames as i64).abs() <= 64,
        "length differs from FFmpeg"
    );
    // The short-signal oracle measured -85 dB against SoXR; keep its -80 dB limit.
    assert!(windows.worst_db < -80.0, "{:.1} dB", windows.worst_db);
}
