//! FATE vectors and FFmpeg float oracle for AC-3 and E-AC-3.
//!
//! Two independent references are used:
//!
//! * the FATE 16-bit PCM files (`*_v2.pcm`). Those are 16-bit output, so a
//!   sample can differ by half a 16-bit step (1/65536) just from rounding.
//!   Measured worst case here is 1.7e-5 peak and 8.4e-6 RMS, so the test
//!   allows 3e-5 peak and 1.2e-5 RMS.
//! * `ffmpeg -f f32le`, which exposes the decoder's float output directly.
//!   The AC-3 IMDCT is evaluated as one complex FFT here and by `av_tx` in
//!   FFmpeg, so the two differ only by float rounding; measured worst case is
//!   7.5e-8 peak, and the test allows 1e-6 peak and 1e-7 RMS.
//!
//! Samples are decoded through the public `AudioDecoder` interface, one access
//! unit per packet, which is also how the raw demuxers hand a
//! superframe (independent + dependent substream) to the decoder.

use rpv_ac3::{Decoder, parse_header};
use rpv_core::{AudioDecoder, Codec, Error, Packet, Rational, StreamInfo, StreamKind};
use std::path::PathBuf;
use std::process::Command;

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

const AC3_FILES: [&str; 3] = [
    "millers_crossing_4.0.ac3",
    "monsters_inc_5.1_448_small.ac3",
    "monsters_inc_2.0_192_small.ac3",
];

const EAC3_FILES: [&str; 5] = [
    "serenity_english_5.1_1536_small.eac3",
    "matrix2_commentary1_stereo_192_small.eac3",
    "csi_miami_5.1_256_spx_small.eac3",
    "csi_miami_stereo_128_spx_small.eac3",
    "the_great_wall_7.1.eac3",
];

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fate_dir(name: &str) -> PathBuf {
    let folder = if AC3_FILES.contains(&name) {
        "ac3"
    } else {
        "eac3"
    };
    workspace().join("target/fate").join(folder)
}

fn expected_channels(name: &str) -> usize {
    match name {
        "millers_crossing_4.0.ac3" => 4,
        "monsters_inc_5.1_448_small.ac3" => 6,
        "monsters_inc_2.0_192_small.ac3" => 2,
        "serenity_english_5.1_1536_small.eac3" => 6,
        "matrix2_commentary1_stereo_192_small.eac3" => 2,
        "csi_miami_5.1_256_spx_small.eac3" => 6,
        "csi_miami_stereo_128_spx_small.eac3" => 2,
        "the_great_wall_7.1.eac3" => 8,
        _ => 0,
    }
}

fn stream(codec: Codec) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec,
        time_base: Rational { num: 1, den: 48000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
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

/// Split a raw stream into access units: an independent frame and the dependent ones after it.
fn access_units(raw: &[u8]) -> Vec<&[u8]> {
    let mut units: Vec<&[u8]> = Vec::new();
    let mut pos = 0;
    let mut start = 0;
    while let Ok(header) = parse_header(&raw[pos..]) {
        if pos + header.frame_size > raw.len() {
            break;
        }
        if header.frame_type != 1 && pos > start {
            units.push(&raw[start..pos]);
            start = pos;
        }
        pos += header.frame_size;
    }
    if pos > start {
        units.push(&raw[start..pos]);
    }
    units
}

type Decoded = (Vec<f32>, usize, usize, Vec<i64>, Vec<usize>);

/// Decode a whole raw file and return (interleaved samples, channels, frames,
/// pts and sample count of every packet).
fn decode_file(name: &str) -> Option<Decoded> {
    let path = fate_dir(name).join(name);
    let raw = std::fs::read(&path).ok()?;
    let codec = if name.ends_with(".ac3") {
        Codec::Ac3
    } else {
        Codec::Eac3
    };
    let mut decoder = Decoder::new(&stream(codec)).expect("decoder");
    let mut samples = Vec::new();
    let mut channels = 0usize;
    let mut frames = 0usize;
    let mut pts = Vec::new();
    let mut block_samples = Vec::new();
    // One access unit per packet, as the demuxers deliver it; a whole file overflows the queue.
    for (i, unit) in access_units(&raw).into_iter().enumerate() {
        let mut unit = packet(unit.to_vec());
        unit.pts = (i == 0).then_some(0);
        decoder
            .send(&unit)
            .unwrap_or_else(|error| panic!("{name}: access unit {i}: {error}"));
        while let Some(frame) = decoder.receive().expect("receive") {
            channels = frame.channels as usize;
            frames += 1;
            pts.push(frame.pts);
            block_samples.push(frame.samples.len() / channels.max(1));
            samples.extend_from_slice(&frame.samples);
        }
    }
    Some((samples, channels, frames, pts, block_samples))
}

fn reference_f32(name: &str) -> Option<Vec<f32>> {
    let path = fate_dir(name).join(name);
    let cache = workspace()
        .join("target/ac3-oracle")
        .join(format!("{name}.f32"));
    if let Ok(data) = std::fs::read(&cache)
        && !data.is_empty()
    {
        return Some(
            data.as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| f32::from_le_bytes(*bytes))
                .collect(),
        );
    }
    let output = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(&path)
        .args(["-f", "f32le", "-"])
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    let _ = std::fs::create_dir_all(cache.parent().unwrap());
    let _ = std::fs::write(&cache, &output.stdout);
    Some(
        output
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect(),
    )
}

fn reference_s16(name: &str) -> Option<Vec<f32>> {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let path = fate_dir(name).join(format!("{stem}_v2.pcm"));
    let bytes = std::fs::read(path).ok()?;
    Some(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair) as f32 / 32768.0)
            .collect(),
    )
}

fn compare(ours: &[f32], reference: &[f32], channels: usize) -> (f32, f32, usize) {
    let n = ours.len().min(reference.len());
    assert!(n > channels * 48000 / 2, "too few samples compared");
    let mut peak = 0.0f32;
    let mut sum = 0.0f64;
    for (a, b) in ours[..n].iter().zip(&reference[..n]) {
        let d = a - b;
        peak = peak.max(d.abs());
        sum += (d * d) as f64;
    }
    (peak, (sum / n as f64).sqrt() as f32, n)
}

fn check_fate_reference(name: &str) {
    let Some((ours, channels, frames, pts, block_samples)) = decode_file(name) else {
        eprintln!("skipping {name}: FATE sample not present");
        return;
    };
    assert!(frames > 0 && channels > 0);
    assert_eq!(channels, expected_channels(name), "{name}: channels");
    let mut expected_pts = 0i64;
    for (i, &p) in pts.iter().enumerate() {
        assert_eq!(p, expected_pts, "{name}: pts sequence at frame {i}");
        expected_pts += block_samples[i] as i64;
    }
    let Some(reference) = reference_s16(name) else {
        return;
    };
    let (peak, rms, compared) = compare(&ours, &reference, channels);
    eprintln!(
        "{name}: frames={frames} channels={channels} samples={} compared={compared} peak={peak} rms={rms}",
        ours.len() / channels
    );
    assert!(peak < 3e-5, "{name}: peak {peak}");
    assert!(rms < 1.2e-5, "{name}: rms {rms}");
}

fn check_ffmpeg_float(name: &str) {
    let Some((ours, channels, _, _, _)) = decode_file(name) else {
        eprintln!("skipping {name}: FATE sample not present");
        return;
    };
    let Some(reference) = reference_f32(name) else {
        eprintln!("skipping {name}: ffmpeg oracle not available");
        return;
    };
    let ours_samples = ours.len() / channels;
    let reference_samples = reference.len() / channels;
    // A truncated last frame is dropped instead of concealed; FATE's 100 kB
    // AC-3 samples end mid-frame, so at most one frame may be missing.
    assert!(
        ours_samples.abs_diff(reference_samples) <= 1536,
        "{name}: {ours_samples} vs {reference_samples} samples"
    );
    let (peak, rms, _) = compare(&ours, &reference, channels);
    eprintln!("{name}: float peak={peak} rms={rms}");
    assert!(peak < 1e-6, "{name}: float peak {peak}");
    assert!(rms < 1e-7, "{name}: float rms {rms}");
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn ac3_fate_matches_reference() {
    for name in AC3_FILES {
        check_fate_reference(name);
        check_ffmpeg_float(name);
    }
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn eac3_fate_matches_reference() {
    for name in EAC3_FILES {
        check_fate_reference(name);
        check_ffmpeg_float(name);
    }
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn invalid_input_does_not_panic() {
    let mut decoder = Decoder::new(&stream(Codec::Ac3)).expect("decoder");
    for data in [
        Vec::new(),
        vec![0u8; 32],
        vec![0x0b, 0x77],
        vec![0x0b, 0x77, 0xff, 0xff, 0xff, 0xff, 0xff],
    ] {
        let _ = decoder.send(&packet(data));
        while let Ok(Some(_)) = decoder.receive() {}
    }
    // A truncated real frame must end at Eof/Invalid, never panic.
    if let Ok(raw) =
        std::fs::read(fate_dir("millers_crossing_4.0.ac3").join("millers_crossing_4.0.ac3"))
    {
        let cut = raw[..raw.len() / 3].to_vec();
        let _ = decoder.send(&packet(cut));
        while let Ok(Some(_)) = decoder.receive() {}
    }
}

/// Mutation fuzz with a fixed, recorded seed. The default run is a few
/// seconds; `RPV_FUZZ_SECS=600` performs the ten-minute run required by the
/// task.
#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn mutation_never_panics() {
    let seconds: u64 = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let base = std::fs::read(
        fate_dir("csi_miami_5.1_256_spx_small.eac3").join("csi_miami_5.1_256_spx_small.eac3"),
    )
    .unwrap_or_default();
    if base.is_empty() {
        eprintln!("skipping fuzz: FATE sample not present");
        return;
    }
    let mut rng = 0x5250_5641_4143_3331u64;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let mut cases = 0u64;
    let mut rejected = 0u64;
    let mut decoder = Decoder::new(&stream(Codec::Eac3)).expect("decoder");
    while std::time::Instant::now() < deadline {
        let mut data = base.clone();
        for _ in 0..(1 + (rng % 8)) {
            let at = (rng as usize) % data.len();
            data[at] ^= 1 << ((rng >> 8) % 8);
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
        }
        decoder.flush();
        match decoder.send(&packet(data)) {
            Ok(()) => while let Ok(Some(_)) = decoder.receive() {},
            Err(Error::Invalid(_)) | Err(Error::Unsupported(_)) | Err(Error::Eof) => rejected += 1,
            Err(other) => panic!("unexpected error from fuzz input: {other}"),
        }
        cases += 1;
    }
    eprintln!("mutation: {cases} cases ({rejected} rejected)");
    assert!(cases > 0);
}
