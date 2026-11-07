//! FATE DTS vectors, a real DTS-HD remux and the FFmpeg float oracle.
//!
//! The oracle is `ffmpeg -core_only 1 -f f32le`, which decodes exactly the
//! backward-compatible core this crate implements. The DTS-HD MA remux is
//! compared for 60 seconds: its core is 5.1 and the XLL extension is skipped,
//! as documented by the crate.

use rpv_core::{AudioDecoder, Codec, Demuxer, Packet, Rational, StreamInfo, StreamKind};
use rpv_dts::Decoder;
use rpv_mkv::MkvDemuxer;
use rpv_ts::TsDemuxer;
use std::path::{Path, PathBuf};
use std::process::Command;

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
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

fn packet(data: Vec<u8>) -> Packet {
    Packet {
        stream: 0,
        pts: Some(0),
        dts: None,
        duration: None,
        keyframe: true,
        data,
    }
}

fn f32s(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

fn oracle(
    path: &Path,
    input_args: &[&str],
    output_args: &[&str],
    cache_name: &str,
) -> Option<Vec<f32>> {
    let cache = workspace().join("target/dts-oracle").join(cache_name);
    if let Ok(data) = std::fs::read(&cache)
        && !data.is_empty()
    {
        return Some(f32s(&data));
    }
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-core_only", "1"])
        .args(input_args)
        .arg("-i")
        .arg(path)
        .args(output_args)
        .args(["-f", "f32le", "-"])
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    let _ = std::fs::create_dir_all(cache.parent().unwrap());
    let _ = std::fs::write(&cache, &output.stdout);
    Some(f32s(&output.stdout))
}

fn decode_raw(path: &Path) -> Option<(Vec<f32>, usize, usize)> {
    let bytes = std::fs::read(path).ok()?;
    let mut decoder = Decoder::new(&stream()).ok()?;
    decoder.set_core_only(true);
    decoder.send(&packet(bytes)).ok()?;
    let mut samples = Vec::new();
    let mut channels = 0;
    let mut frames = 0;
    while let Some(frame) = decoder.receive().ok()? {
        channels = frame.channels as usize;
        frames += 1;
        samples.extend_from_slice(&frame.samples);
    }
    Some((samples, channels, frames))
}

fn decode_demuxed(
    path: &Path,
    stream_index: u32,
    max_samples: Option<usize>,
) -> Option<(Vec<f32>, usize, usize)> {
    let mut demux: Box<dyn Demuxer> = if path.extension().and_then(|e| e.to_str()) == Some("ts") {
        Box::new(TsDemuxer::open(path).ok()?)
    } else {
        Box::new(MkvDemuxer::open(path).ok()?)
    };
    let info = demux
        .streams()
        .iter()
        .find(|s| s.index == stream_index)?
        .clone();
    let mut decoder = Decoder::new(&info).ok()?;
    decoder.set_core_only(true);
    let mut samples = Vec::new();
    let mut channels = 0;
    let mut frames = 0;
    while let Some(pkt) = demux.read_packet().ok()? {
        if pkt.stream != stream_index {
            continue;
        }
        decoder.send(&pkt).ok()?;
        while let Some(frame) = decoder.receive().ok()? {
            channels = frame.channels as usize;
            frames += 1;
            samples.extend_from_slice(&frame.samples);
        }
        if let Some(limit) = max_samples
            && samples.len() >= limit * channels.max(1)
        {
            break;
        }
    }
    if let Some(limit) = max_samples {
        samples.truncate(limit * channels);
    }
    Some((samples, channels, frames))
}

fn compare(ours: &[f32], reference: &[f32], channels: usize) -> (f32, f32, usize) {
    assert_eq!(ours.len(), reference.len(), "DTS oracle sample count");
    let n = ours.len();
    assert!(n > channels * 256, "too few samples compared");
    let mut peak = 0.0f32;
    let mut sum = 0.0f64;
    for (a, b) in ours[..n].iter().zip(&reference[..n]) {
        assert!(a.is_finite() && b.is_finite(), "non-finite DTS sample");
        let d = a - b;
        peak = peak.max(d.abs());
        sum += (d * d) as f64;
    }
    (peak, (sum / n as f64).sqrt() as f32, n)
}

fn check_raw(name: &str, expected_channels: usize, tolerance: f32) {
    let path = workspace().join("target/fate/dts").join(name);
    let (ours, channels, frames) = decode_raw(&path).expect("prepare target/fate/dts corpus first");
    assert!(frames > 0);
    assert_eq!(channels, expected_channels, "{name}: channels");
    let reference = oracle(&path, &[], &[], &format!("{name}.f32")).expect("DTS FFmpeg oracle");
    let (peak, rms, n) = compare(&ours, &reference, channels);
    eprintln!("{name}: {frames} frames, {n} samples, peak {peak:.2e}, rms {rms:.2e}");
    assert!(peak <= tolerance, "{name}: peak error {peak} > {tolerance}");
}

#[test]
#[ignore = "external DTS corpus; see docs/testing-external-corpora.md"]
fn fate_dts_es_core() {
    // DTS-ES 6.1: the core is 5.1; XCh lives behind the core and is skipped.
    check_raw("dts_es.dts", 6, 1e-6);
}

#[test]
#[ignore = "external DTS corpus; see docs/testing-external-corpora.md"]
fn fate_dts_x_core() {
    // DTS:X 7.1: the 5.1 core is decoded; the DTS-HD/DTS:X extensions are
    // skipped.
    check_raw("dtsx_7.1.4_24bit.dts", 6, 1e-6);
}

#[test]
#[ignore = "external DTS corpus; see docs/testing-external-corpora.md"]
fn fate_dts_hd_core() {
    // DTS-HD MA 7.1: decode the 5.1 core and ignore XLL.
    check_raw("master_audio_7.1_24bit.dts", 6, 1e-6);
}

#[test]
#[ignore = "external DTS corpus; see docs/testing-external-corpora.md"]
fn fate_dts_in_transport_stream() {
    let path = workspace().join("target/fate/dts/dts.ts");
    assert!(path.exists(), "prepare target/fate/dts/dts.ts first");
    let Some((ours, channels, frames)) = decode_demuxed(&path, 0, None) else {
        panic!("decode dts.ts");
    };
    assert_eq!(channels, 6);
    assert!(frames > 0);
    let reference = oracle(&path, &[], &[], "dts.ts.f32").expect("oracle dts.ts");
    let (peak, rms, n) = compare(&ours, &reference, channels);
    eprintln!("dts.ts: {frames} frames, {n} samples, peak {peak:.2e}, rms {rms:.2e}");
    assert!(peak <= 1e-6);
}

#[test]
#[ignore = "external DTS corpus; see docs/testing-external-corpora.md"]
fn real_remux_60s() {
    let path = PathBuf::from(
        "/media/SSD/Filmes/Shaun.of.the.Dead.2004.1080p.BluRay.DTS.x264-Dual-ByJames.mkv",
    );
    assert!(path.exists(), "real DTS-HD remux required");
    // Track 3 is the DTS-HD MA 5.1 stream.
    let limit = 60 * 48000;
    let (ours, channels, frames) = decode_demuxed(&path, 3, Some(limit)).expect("decode remux");
    assert_eq!(channels, 6);
    assert!(frames > 0);
    // Timestamp quantization makes -t 60 clip 32 samples/channel from the last frame.
    // Compare the same complete access units; compare() requires an exact sample count.
    let reference = oracle(
        &path,
        &[],
        &["-map", "0:a:2", "-frames:a", "5625"],
        "shaun-dts-hd-5625frames.f32",
    )
    .expect("oracle remux");
    let (peak, rms, n) = compare(&ours, &reference, channels);
    eprintln!("remux 60s: {frames} frames, {n} samples, peak {peak:.2e}, rms {rms:.2e}");
    assert!(peak <= 1e-6);
}

#[test]
fn oracle_rejects_a_short_matching_prefix() {
    assert!(std::panic::catch_unwind(|| compare(&[0.0; 512], &[0.0; 8192], 1)).is_err());
}

#[test]
fn oracle_rejects_non_finite_samples_on_either_side() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut invalid = vec![0.0; 1024];
        invalid[0] = value;
        assert!(std::panic::catch_unwind(|| compare(&invalid, &[0.0; 1024], 1)).is_err());
        assert!(std::panic::catch_unwind(|| compare(&[0.0; 1024], &invalid, 1)).is_err());
    }
}
