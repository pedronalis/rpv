//! Comparison with FFmpeg's `wmav1`/`wmav2` decoders, frame by frame, on the FFmpeg-encoded
//! fixtures (`tests/data/generate.sh`) and the repository's WMV test files. The synthetic
//! LSP/variable block/reservoir streams are checked in `synth.rs`.
//!
//! WMA is an MDCT codec decoded in floating point, so the output is not bit exact: the FFT
//! factorisation and FFmpeg's fused multiply-adds round differently. The measured peak error is
//! 3.6e-7 over these fixtures, the synthetic streams and 19 real-world files from
//! samples.ffmpeg.org (WMA v1 and v2, LSP and VLC exponents, bit reservoir and variable
//! blocks, 16 to 48 kHz, mono and stereo, 38 minutes; run them with
//! `external_files_match_ffmpeg`), i.e. a few ULPs at full scale. The synthetic gain-escape
//! stream peaks at 3.8 and reaches 8.9e-7, the same relative error. [`TOLERANCE`] stays 50x
//! tighter than the 1e-4 MP2 bound.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet};
use rpv_wma::Decoder;
use std::path::{Path, PathBuf};

/// Peak absolute difference allowed against FFmpeg in every frame.
const TOLERANCE: f32 = 2e-6;

const FIXTURES: &[&str] = &[
    "v2-44k-stereo-32k",
    "v2-44k-stereo-48k",
    "v2-44k-stereo-128k",
    "v2-48k-mono-64k",
    "v2-32k-stereo-40k",
    "v2-22k-mono-24k",
    "v2-16k-mono-24k",
    "v2-11k-stereo-32k",
    "v2-8k-mono-24k",
    "v1-44k-stereo-64k",
    "v1-22k-mono-32k",
    "v1-32k-stereo-48k",
    "v2-music-60s",
];

/// Decodes `stream` natively, compares it with FFmpeg's decode of `path` and checks every
/// frame against [`TOLERANCE`].
fn check(path: &Path, stream: &Stream) -> Comparison {
    let started = std::time::Instant::now();
    let (native, rejected) = decode(stream);
    let elapsed = started.elapsed().as_secs_f64();
    let reference = ffmpeg(path);
    let layout = rpv_wma::layout(&stream.info, stream.coding).unwrap();
    let frame = (1 << layout.frame_len_bits) * layout.channels;
    let context = path.display().to_string();
    let c = compare(&native, &reference, frame, &context);
    for (index, peak) in c.frame_peaks.iter().enumerate() {
        assert!(*peak <= TOLERANCE, "{context} frame {index}: peak {peak}");
    }
    eprintln!(
        "{}: codec={:?} rate={} channels={} flags={:02x?} packets={} rejected={rejected:?} \
         samples={} peak={:.3e} rms={:.3e} speed={:.0}x",
        path.file_name().unwrap().to_string_lossy(),
        stream.info.codec,
        stream.info.sample_rate,
        stream.info.channels,
        stream.info.extradata,
        stream.packets.len(),
        c.samples,
        c.peak,
        c.rms,
        c.samples as f64
            / f64::from(stream.info.channels)
            / f64::from(stream.info.sample_rate)
            / elapsed.max(1e-9)
    );
    c
}

#[test]
fn ffmpeg_encoded_fixtures_match_live_ffmpeg_in_every_frame() {
    for name in FIXTURES {
        let path = data(&format!("{name}.wma"));
        let stream = read_asf(&path);
        let c = check(&path, &stream);
        assert!(c.samples > 10_000, "{name}");
    }
    // The minute of music-like material.
    let path = data("v2-music-60s.wma");
    let stream = read_asf(&path);
    assert_eq!(stream.info.sample_rate, 44100);
    assert!(check(&path, &stream).samples >= 59 * 44100 * 2);
}

#[test]
fn repository_wmv_files_match_live_ffmpeg() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/flv-asf");
    for name in [
        "asf-wmv2-wma2.wmv",
        "asf-wmv1-wma2.wmv",
        "asf-wmv2-wma2-small.wmv",
        "asf-truncated.wmv",
    ] {
        let path = root.join(name);
        // FFmpeg's own packet split, so a demuxer difference cannot mask the decoder.
        let c = check(&path, &read_with_ffmpeg_packets(&path));
        assert!(c.samples > 10_000, "{name}");
    }
}

#[test]
#[ignore = "external files: set RPV_WMA_FILES to a colon separated list of ASF files"]
fn external_files_match_ffmpeg() {
    let files = std::env::var("RPV_WMA_FILES").expect("RPV_WMA_FILES");
    let mut peak = 0f32;
    for path in files.split(':').map(PathBuf::from) {
        peak = peak.max(check(&path, &read_with_ffmpeg_packets(&path)).peak);
    }
    eprintln!("overall peak={peak:.3e}");
}

#[test]
fn audio_decoder_skips_the_delay_continues_timestamps_and_drains() {
    let stream = read_asf(&data("v2-22k-mono-24k.wma"));
    let (expected, _) = decode(&stream);
    // Timestamps in samples.
    let mut info = stream.info.clone();
    info.time_base = rpv_core::Rational { num: 1, den: 22050 };
    let mut decoder = Decoder::new(&info, stream.coding).unwrap();
    let frame_len = decoder.frame_len();
    assert_eq!(frame_len, 1024);
    let mut samples = Vec::new();
    let mut next = None;
    for (index, data) in stream.packets.iter().enumerate() {
        let pts = (index as i64) * frame_len as i64;
        decoder
            .send(&Packet {
                stream: 0,
                pts: (index < 3).then_some(pts),
                dts: None,
                duration: None,
                keyframe: true,
                data: data.clone(),
            })
            .unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            assert_eq!(frame.channels, 1);
            assert_eq!(frame.sample_rate, 22050);
            // The first two frames are the decoder delay: packet 2 is the first output.
            if let Some(next) = next {
                assert_eq!(frame.pts, next);
            } else {
                assert_eq!(frame.pts, 2 * frame_len as i64);
            }
            next = Some(frame.pts + frame.samples.len() as i64);
            samples.extend(frame.samples);
        }
    }
    decoder.finish();
    let tail = decoder.receive().unwrap().unwrap();
    assert_eq!(tail.samples.len(), frame_len);
    assert_eq!(Some(tail.pts), next);
    samples.extend(tail.samples);
    decoder.finish();
    assert!(decoder.receive().unwrap().is_none(), "one tail only");
    assert_eq!(samples, expected);
}
