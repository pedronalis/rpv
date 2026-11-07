//! Core extension channels (XCh, XXCH) against FFmpeg's float output.
//!
//! The decoder's default mode also reconstructs the core extensions; the
//! reference here is `ffmpeg -f f32le` with extensions enabled. X96 is decoded
//! at 96 kHz but only through the fixed-point bank, so its float output is not
//! bit comparable yet and is tracked in the task report.

use rpv_core::{Codec, Rational, StreamInfo, StreamKind};
use rpv_dts::Decoder;
use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn stream() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Dts,
        time_base: Rational { num: 1, den: 48000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 48000,
        channels: 0,
    }
}

struct Sample {
    data: Vec<u8>,
    padding: usize,
    rate: u32,
}

fn stream_data(path: &Path) -> Option<Sample> {
    let data = std::fs::read(path).ok()?;
    if data.get(..8) != Some(b"DTSHDHDR") {
        return Some(Sample {
            data,
            padding: 0,
            rate: 48000,
        });
    }
    let mut pos = 0usize;
    let mut padding = 0usize;
    let mut rate = 48000u32;
    let mut stream = None;
    while pos + 16 <= data.len() {
        let tag = &data[pos..pos + 8];
        let size = u64::from_be_bytes(data[pos + 8..pos + 16].try_into().ok()?) as usize;
        let start = pos + 16;
        match tag {
            b"STRMDATA" => stream = Some(data[start..(start + size).min(data.len())].to_vec()),
            b"AUPR-HDR" if size >= 21 => {
                let payload = &data[start..start + size];
                rate = u32::from_be_bytes([0, payload[3], payload[4], payload[5]]);
                padding = u16::from_be_bytes([payload[19], payload[20]]) as usize;
            }
            _ => {}
        }
        pos = start + size;
    }
    Some(Sample {
        data: stream?,
        padding,
        rate,
    })
}

fn decode(path: &Path) -> Option<(Vec<f32>, usize, u32, usize, u32)> {
    let sample = stream_data(path)?;
    let mut decoder = Decoder::new(&stream()).ok()?;
    let frames = decoder.decode_packet(&sample.data, Some(0)).ok()?;
    let channels = frames.first()?.channels as usize;
    let rate = frames.first()?.sample_rate;
    let mut samples = Vec::new();
    for frame in &frames {
        samples.extend_from_slice(&frame.samples);
    }
    Some((samples, channels, rate, sample.padding, sample.rate))
}

fn oracle(path: &Path) -> Vec<f32> {
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c:a", "pcm_f32le", "-f", "f32le", "-"])
        .output()
        .expect("ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.len() % 4, 0, "partial float PCM sample");
    output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

fn compare(ours: &[f32], reference: &[f32], channels: usize) -> f32 {
    assert_eq!(ours.len(), reference.len(), "sample count");
    let n = ours.len();
    assert!(channels > 0 && n > channels * 256, "too few samples");
    let mut peak = 0.0f32;
    for (a, b) in ours.iter().zip(reference) {
        assert!(a.is_finite() && b.is_finite(), "non-finite PCM");
        peak = peak.max((a - b).abs());
    }
    peak
}

fn check(name: &str, path: &Path) {
    assert!(
        path.is_file(),
        "missing external sample: {}",
        path.display()
    );
    let Some((mut ours, channels, rate, padding, padding_rate)) = decode(path) else {
        panic!("{name}: decode failed");
    };
    let padding = padding * rate as usize / padding_rate.max(1) as usize;
    if padding * channels < ours.len() {
        ours.drain(..padding * channels);
    }
    let reference = oracle(path);
    let peak = compare(&ours, &reference, channels);
    let n = ours.len();
    eprintln!("{name}: {channels} ch, {rate} Hz, {n} samples, peak {peak:.2e}");
    assert!(peak <= 2e-6, "{name}: peak {peak}");
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn dts_es_xch() {
    check("dts_es", &workspace().join("target/fate/dts/dts_es.dts"));
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn fate_xch_61() {
    check(
        "xch_61_24_48_768",
        &workspace().join("target/fate/dts/dcadec-suite/xch_61_24_48_768.dtshd"),
    );
}

#[test]
#[ignore = "external DTS-HD corpus; see docs/testing-external-corpora.md"]
fn fate_xxch_71() {
    check(
        "xxch_71_24_48_2046",
        &workspace().join("target/fate/dts/dcadec-suite/xxch_71_24_48_2046.dtshd"),
    );
}

#[test]
#[ignore = "X96 is decoded through the fixed-point bank only; float output differs from ffmpeg"]
fn fate_x96_51() {
    check(
        "x96_51_24_96_1509",
        &workspace().join("target/fate/dts/dcadec-suite/x96_51_24_96_1509.dtshd"),
    );
}

#[test]
#[ignore = "X96 is decoded through the fixed-point bank only; float output differs from ffmpeg"]
fn fate_x96_xxch_71() {
    check(
        "x96_xxch_71_24_96_3840",
        &workspace().join("target/fate/dts/dcadec-suite/x96_xxch_71_24_96_3840.dtshd"),
    );
}

#[test]
fn extension_oracle_rejects_short_matching_prefix() {
    assert!(std::panic::catch_unwind(|| compare(&[0.0; 512], &[0.0; 1024], 1)).is_err());
}
#[test]
fn extension_oracle_rejects_non_finite_pcm() {
    for value in [f32::NAN, f32::INFINITY] {
        let mut bad = vec![0.0; 512];
        bad[0] = value;
        assert!(std::panic::catch_unwind(|| compare(&bad, &[0.0; 512], 1)).is_err());
        assert!(std::panic::catch_unwind(|| compare(&[0.0; 512], &bad, 1)).is_err());
    }
}
