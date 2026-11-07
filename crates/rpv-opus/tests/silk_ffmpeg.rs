//! SILK and hybrid output against FFmpeg's native Opus decoder.
//!
//! The two fixtures are short synthetic signals encoded with FFmpeg's libopus wrapper,
//! one at 12 kbit/s with `-application voip` (SILK) and one at 32 kbit/s (hybrid). The
//! test first checks that each file really exercises the intended mode, then compares
//! every decoded sample with `ffmpeg -c:a opus` (its native decoder, not libopus).
//!
//! Two oracles are used. FFmpeg's native decoder (`-c:a opus`) is the oracle the task
//! names; it implements SILK in float and has its own resampler, so the tolerance against
//! it is fixed at peak < 0.04, RMS < 0.01 and relative RMS < 0.3 in the -1..1 domain. The
//! libopus decoder (`-c:a libopus`, the fixed-point reference) is also checked with
//! peak < 1e-4, RMS < 2e-5 and relative RMS < 1e-3. SILK-only packets are sample exact
//! there; hybrid packets keep a residual from the CELT float synthesis. The conformance
//! `.dec` vectors are the third, normative check.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-opus --release --test silk_ffmpeg -- --ignored --nocapture
//! ```

use rpv_core::{AudioDecoder, Demuxer, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_opus::Decoder;
use rpv_opus::packet::Mode;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn ffprobe_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFPROBE").unwrap_or_else(|| "ffprobe".into())
}

type Decoded = (Vec<f32>, [usize; 3], u16, Vec<(i64, usize)>);

fn decode_ours(path: &Path) -> Decoded {
    let bytes = std::fs::read(path).expect("read");
    let mut demux = OggDemuxer::from_bytes(bytes).expect("ogg");
    let stream = demux
        .streams()
        .iter()
        .find(|info| info.kind == StreamKind::Audio)
        .cloned()
        .expect("audio");
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let channels = decoder.head().channels;
    let mut output = Vec::new();
    let mut modes = [0usize; 3];
    let mut timeline = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        let parsed = rpv_opus::packet::parse(&packet.data, false).expect("parse");
        match parsed.toc.mode {
            Mode::Silk => modes[0] += 1,
            Mode::Hybrid => modes[1] += 1,
            Mode::Celt => modes[2] += 1,
        }
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            timeline.push((frame.pts, frame.samples.len() / channels as usize));
            output.extend(frame.samples);
        }
    }
    (output, modes, channels, timeline)
}

fn ffmpeg_timeline(path: &Path) -> Vec<(i64, usize)> {
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffprobe_bin())
        .args(["-v", "error", "-select_streams", "a:0"])
        .args([
            "-show_frames",
            "-show_entries",
            "frame=pts,nb_samples",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .expect("ffprobe");
    assert!(
        output.status.success(),
        "ffprobe failed on {}",
        path.display()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (pts, samples) = line.split_once(',').expect("pts,samples");
            (pts.parse().unwrap(), samples.parse().unwrap())
        })
        .collect()
}

fn decode_ffmpeg(path: &Path, channels: u16, decoder: &str) -> Vec<f32> {
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2"])
        .args(["-c:a", decoder, "-i"])
        .arg(path)
        .args([
            "-f",
            "f32le",
            "-ac",
            &channels.to_string(),
            "-ar",
            "48000",
            "-",
        ])
        .output()
        .expect("ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect()
}

#[test]
#[ignore = "runs ffmpeg on the SILK and hybrid fixtures; use --release"]
fn silk_and_hybrid_fixtures_match_ffmpeg_float() {
    for (name, mode_index) in [("silk.opus", 0usize), ("hybrid.opus", 1usize)] {
        let path = fixture(name);
        if !path.exists() {
            eprintln!("{} is missing; skipping", path.display());
            continue;
        }
        let (ours, modes, channels, timeline) = decode_ours(&path);
        assert!(
            modes[mode_index] > 0,
            "{name}: the fixture does not exercise the intended mode ({modes:?})"
        );
        assert_eq!(
            timeline,
            ffmpeg_timeline(&path),
            "{name}: timeline differs from FFmpeg"
        );
        for (decoder, peak_limit, rms_limit, relative_limit) in [
            ("opus", 0.04f32, 0.01f64, 0.3f64),
            ("libopus", 1e-4f32, 2e-5f64, 1e-3f64),
        ] {
            let reference = decode_ffmpeg(&path, channels, decoder);
            assert_eq!(
                ours.len(),
                reference.len(),
                "{name} ({decoder}): sample count {} != {}",
                ours.len(),
                reference.len()
            );
            let mut peak = 0.0f32;
            let mut noise = 0.0f64;
            let mut energy = 0.0f64;
            for (&sample, &expected) in ours.iter().zip(&reference) {
                let difference = (sample - expected).abs();
                peak = peak.max(difference);
                noise += f64::from(difference) * f64::from(difference);
                energy += f64::from(expected) * f64::from(expected);
            }
            let rms = (noise / ours.len() as f64).sqrt();
            let relative = (noise / energy.max(1e-30)).sqrt();
            eprintln!(
                "{name} ({decoder}): modes SILK {} hybrid {} CELT {}, {} samples, peak {peak:.7}, rms {rms:.7}, relative {relative:.7}",
                modes[0],
                modes[1],
                modes[2],
                ours.len()
            );
            assert!(peak < peak_limit, "{name} ({decoder}): peak {peak}");
            assert!(rms < rms_limit, "{name} ({decoder}): rms {rms}");
            assert!(
                relative < relative_limit,
                "{name} ({decoder}): relative {relative}"
            );
        }
    }
}
