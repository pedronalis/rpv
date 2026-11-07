//! Container integration: MPEG-TS, MP4 (`ac-3`/`ec-3`) and Matroska
//! (`A_AC3`/`A_EAC3`), each compared against `ffmpeg -f f32le`.
//!
//! Two fixtures are remuxed from the FATE streams with FFmpeg when they are
//! missing: `ac3-5.1.mp4` and `eac3-7.1.mkv`. The 7.1 Matroska fixture stores
//! the independent frame together with its dependent substream, which is the
//! layout the decoder merges into eight channels.

use rpv_ac3::Decoder;
use rpv_core::{AudioDecoder, Codec, Demuxer, Packet, StreamInfo, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_mp4::Mp4Demuxer;
use rpv_ts::TsDemuxer;
use std::path::{Path, PathBuf};
use std::process::Command;

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn reference(path: &Path, ordinal: usize, cache_name: &str) -> Option<Vec<f32>> {
    let cache = workspace().join("target/ac3-oracle").join(cache_name);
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
        .arg(path)
        .args(["-map", &format!("0:a:{ordinal}"), "-f", "f32le", "-"])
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

fn select_stream(demux: &dyn Demuxer) -> (StreamInfo, usize) {
    let streams = demux.streams();
    let stream = streams
        .iter()
        .find(|s| s.kind == StreamKind::Audio && matches!(s.codec, Codec::Ac3 | Codec::Eac3))
        .cloned()
        .expect("ac3/eac3 stream");
    let ordinal = streams
        .iter()
        .filter(|s| s.kind == StreamKind::Audio)
        .position(|s| s.index == stream.index)
        .expect("audio ordinal");
    (stream, ordinal)
}

fn decode_demux(mut demux: Box<dyn Demuxer>) -> (Vec<f32>, usize, usize, u32, Vec<i64>) {
    let (stream, _ordinal) = select_stream(demux.as_ref());
    let mut decoder = Decoder::new(&stream).expect("decoder");
    let mut samples = Vec::new();
    let mut frames = 0usize;
    let mut channels = 0usize;
    let mut rate = 0u32;
    let mut pts = Vec::new();
    while let Some(packet) = demux.read_packet().expect("packet") {
        if packet.stream != stream.index {
            continue;
        }
        decoder.send(&packet).expect("send");
        while let Some(frame) = decoder.receive().expect("receive") {
            channels = frame.channels as usize;
            rate = frame.sample_rate;
            frames += 1;
            pts.push(frame.pts);
            samples.extend_from_slice(&frame.samples);
        }
    }
    (samples, channels, frames, rate, pts)
}

fn check(
    path: PathBuf,
    demux: Box<dyn Demuxer>,
    ordinal: usize,
    cache: &str,
    expected_channels: usize,
) {
    let (ours, channels, frames, rate, pts) = decode_demux(demux);
    assert_eq!(channels, expected_channels, "{}: channels", path.display());
    assert_eq!(rate, 48000, "{}: sample rate", path.display());
    assert!(frames > 0);
    for pair in pts.windows(2) {
        assert!(pair[1] > pair[0], "{}: pts not increasing", path.display());
    }
    let Some(reference) = reference(&path, ordinal, cache) else {
        eprintln!("skipping {}: ffmpeg reference unavailable", path.display());
        return;
    };
    let ours_samples = ours.len() / channels;
    let reference_samples = reference.len() / channels;
    assert!(
        ours_samples.abs_diff(reference_samples) <= 1536,
        "{}: {ours_samples} vs {reference_samples} samples",
        path.display()
    );
    let n = ours.len().min(reference.len());
    let mut peak = 0.0f32;
    let mut sum = 0.0f64;
    for (a, b) in ours[..n].iter().zip(&reference[..n]) {
        let d = a - b;
        peak = peak.max(d.abs());
        sum += (d * d) as f64;
    }
    let rms = (sum / n as f64).sqrt() as f32;
    eprintln!(
        "{}: {frames} frames, {ours_samples} samples, peak={peak} rms={rms}",
        path.display()
    );
    assert!(peak < 1e-6, "{}: peak {peak}", path.display());
    assert!(rms < 1e-7, "{}: rms {rms}", path.display());
}

fn remux(input: &Path, output: &Path, args: &[&str]) {
    if output.exists() {
        return;
    }
    std::fs::create_dir_all(output.parent().unwrap()).expect("create fixture dir");
    let status = Command::new("nice")
        .args(["-n", "19"])
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-y", "-i"])
        .arg(input)
        .args(["-c", "copy"])
        .args(args)
        .arg(output)
        .status()
        .expect("run ffmpeg");
    assert!(status.success(), "remux {} failed", input.display());
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn fate_ts_ac3_descriptor_matches_ffmpeg() {
    // The FATE TS declares the same PID first as MPEG audio and then as private
    // data with the AC-3 descriptor; the later declaration must win.
    let path = workspace().join("target/fate/ac3/mp3ac325-4864-small.ts");
    if !path.exists() {
        eprintln!("skipping: FATE sample not present");
        return;
    }
    let demux = TsDemuxer::open(&path).expect("open ts");
    check(path, Box::new(demux), 0, "fate-ts-ac3-5.1.f32", 6);
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn mpeg_ts_matches_ffmpeg() {
    // Remux with the ATSC stream type (0x81), the layout a broadcast TS uses
    // for AC-3; this covers the table entry rather than the descriptor path.
    let input = workspace().join("target/fate/ac3/monsters_inc_5.1_448_small.ac3");
    let path = workspace().join("target/ac3-fixtures/ac3-5.1.ts");
    if !input.exists() {
        eprintln!("skipping: FATE sample not present");
        return;
    }
    remux(&input, &path, &["-f", "mpegts"]);
    let demux = TsDemuxer::open(&path).expect("open ts");
    check(path, Box::new(demux), 0, "ts-ac3-5.1.f32", 6);
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn mp4_ac3_matches_ffmpeg() {
    let input = workspace().join("target/fate/ac3/monsters_inc_5.1_448_small.ac3");
    let path = workspace().join("target/ac3-fixtures/ac3-5.1.mp4");
    if !input.exists() {
        eprintln!("skipping: FATE sample not present");
        return;
    }
    remux(&input, &path, &["-f", "mp4"]);
    let demux = Mp4Demuxer::open(&path).expect("open mp4");
    check(path, Box::new(demux), 0, "mp4-ac3-5.1.f32", 6);
}

#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn mkv_eac3_7_1_merges_dependent_substream() {
    let input = workspace().join("target/fate/eac3/the_great_wall_7.1.eac3");
    let path = workspace().join("target/ac3-fixtures/eac3-7.1.mkv");
    if !input.exists() {
        eprintln!("skipping: FATE sample not present");
        return;
    }
    remux(&input, &path, &["-f", "matroska"]);
    let demux = MkvDemuxer::open(&path).expect("open mkv");
    check(path, Box::new(demux), 0, "mkv-eac3-7.1.f32", 8);
}

#[test]
fn empty_packet_is_ignored() {
    let mut decoder = Decoder::new(&StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Ac3,
        time_base: rpv_core::Rational { num: 1, den: 48000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
    })
    .expect("decoder");
    decoder
        .send(&Packet {
            stream: 0,
            pts: None,
            dts: None,
            duration: None,
            keyframe: true,
            data: Vec::new(),
        })
        .expect("send empty");
    assert!(decoder.receive().expect("receive").is_none());
}
