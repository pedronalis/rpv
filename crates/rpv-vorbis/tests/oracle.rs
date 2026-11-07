//! FFmpeg oracle for the native Vorbis decoder.
//!
//! The normal test uses the committed Ogg fixture. The heavier corpus test is opt-in:
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-vorbis --test oracle -- --ignored --nocapture
//! ```

use rpv_core::{AudioDecoder, Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_ogg::OggDemuxer;
use rpv_vorbis::Decoder;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn ffprobe_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFPROBE").unwrap_or_else(|| "ffprobe".into())
}

struct Decoded {
    channels: u16,
    sample_rate: u32,
    pts: i64,
    samples: Vec<f32>,
    frames: Vec<(i64, usize)>,
}

fn decode_packets(
    demux: &mut dyn Demuxer,
    stream: &rpv_core::StreamInfo,
) -> Result<Decoded, String> {
    let mut decoder = Decoder::new(stream).map_err(|error| format!("decoder: {error}"))?;
    let mut samples = Vec::new();
    let mut first_pts = None;
    let mut frames = Vec::new();
    let mut packets = 0usize;
    while let Some(packet) = demux
        .read_packet()
        .map_err(|error| format!("packet: {error}"))?
    {
        if packet.stream != stream.index {
            continue;
        }
        packets += 1;
        decoder
            .send(&packet)
            .map_err(|error| format!("packet {packets} ({} bytes): {error}", packet.data.len()))?;
        while let Some(frame) = decoder
            .receive()
            .map_err(|error| format!("receive: {error}"))?
        {
            first_pts.get_or_insert(frame.pts);
            if frame.channels != stream.channels || frame.sample_rate != stream.sample_rate {
                return Err("frame format mismatch".into());
            }
            if !frame.samples.iter().all(|sample| sample.is_finite()) {
                return Err("non-finite sample".into());
            }
            frames.push((frame.pts, frame.samples.len() / frame.channels as usize));
            samples.extend_from_slice(&frame.samples);
        }
    }
    Ok(Decoded {
        channels: stream.channels,
        sample_rate: stream.sample_rate,
        pts: first_pts.unwrap_or(0),
        samples,
        frames,
    })
}

fn decode_ogg(path: &Path) -> Result<Decoded, String> {
    let mut demux = OggDemuxer::open(path).map_err(|error| format!("open: {error}"))?;
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Vorbis)
        .ok_or_else(|| "no Vorbis stream".to_string())?
        .clone();
    decode_packets(&mut demux, &stream)
}

fn decode_mkv(path: &Path) -> Result<Decoded, String> {
    let mut demux = MkvDemuxer::open(path).map_err(|error| format!("open: {error}"))?;
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Vorbis)
        .ok_or_else(|| "no Vorbis stream".to_string())?
        .clone();
    decode_packets(&mut demux, &stream)
}

fn reference(path: &Path) -> Result<Vec<f32>, String> {
    let output = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "f32le", "-"])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect())
}

fn reference_frames(path: &Path) -> Result<Vec<(i64, usize)>, String> {
    let output = Command::new(ffprobe_bin())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_frames",
            "-show_entries",
            "frame=pts,nb_samples",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let mut frames = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let line = line.trim().trim_end_matches(',');
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split(',').collect();
        if fields.len() < 2 {
            continue;
        }
        let pts = fields[0]
            .parse::<i64>()
            .map_err(|error| error.to_string())?;
        let samples = fields[1]
            .parse::<usize>()
            .map_err(|error| error.to_string())?;
        frames.push((pts, samples));
    }
    Ok(frames)
}

fn compare_frame_timing(path: &Path, decoded: &Decoded) -> Result<(), String> {
    let expected = reference_frames(path)?;
    if decoded.frames.len() != expected.len() {
        return Err(format!(
            "frame count {} != {}",
            decoded.frames.len(),
            expected.len()
        ));
    }
    for (index, (ours, reference)) in decoded.frames.iter().zip(&expected).enumerate() {
        if ours != reference {
            return Err(format!(
                "frame {index}: pts/samples {ours:?} != {reference:?}"
            ));
        }
    }
    Ok(())
}

fn compare(path: &Path, decoded: &Decoded, reference: &[f32]) -> Result<(f32, usize), String> {
    if decoded.samples.len() != reference.len() {
        return Err(format!(
            "sample count {} != {} ({} frames vs {})",
            decoded.samples.len(),
            reference.len(),
            decoded.samples.len() / decoded.channels as usize,
            reference.len() / decoded.channels as usize
        ));
    }
    let mut worst = 0.0f32;
    let mut at = 0usize;
    for (index, (ours, expected)) in decoded.samples.iter().zip(reference).enumerate() {
        let error = (ours - expected).abs();
        if error > worst {
            worst = error;
            at = index;
        }
    }
    let _ = path;
    Ok((worst, at))
}

/// Fixed tolerance: f32 decoder arithmetic differs from FFmpeg's f32 MDCT and window order, and
/// the measured worst error on the FATE corpus is 3.7e-8. 1e-6 leaves more than an order of
/// magnitude of headroom while still catching any real decode mistake.
const TOLERANCE: f32 = 1e-6;

#[test]
fn fixture_matches_ffmpeg() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tos.ogg");
    let decoded = decode_ogg(&path).expect("decode fixture");
    let reference = reference(&path).expect("ffmpeg fixture");
    let (worst, at) = compare(&path, &decoded, &reference).expect("compare fixture");
    assert_eq!(decoded.channels, 2);
    assert_eq!(decoded.sample_rate, 44100);
    assert_eq!(decoded.pts, 0);
    compare_frame_timing(&path, &decoded).expect("fixture frame timing");
    assert!(
        worst <= TOLERANCE,
        "fixture worst error {worst} at sample {at} (tolerance {TOLERANCE})"
    );
}

#[test]
fn metadata_headers_are_exposed() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tos.ogg");
    let demux = OggDemuxer::open(&path).expect("open fixture");
    let stream = demux
        .streams()
        .iter()
        .find(|stream| stream.kind == StreamKind::Audio && stream.codec == Codec::Vorbis)
        .expect("vorbis stream")
        .clone();
    let decoder = Decoder::new(&stream).expect("decoder");
    assert_eq!(decoder.identification().channels, 2);
    assert_eq!(decoder.identification().sample_rate, 44100);
    assert_eq!(decoder.identification().blocksize, [256, 2048]);
    assert_eq!(decoder.comments().vendor, "Xiph.Org libVorbis I 20020717");
    assert_eq!(decoder.setup().modes.len(), 2);
}

#[test]
fn matroska_a_vorbis_matches_ffmpeg() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tos.mkv");
    let decoded = decode_mkv(&path).expect("decode mkv");
    let reference = reference(&path).expect("ffmpeg mkv");
    let (worst, at) = compare(&path, &decoded, &reference).expect("compare mkv");
    assert_eq!(decoded.channels, 2);
    assert_eq!(decoded.sample_rate, 44100);
    compare_frame_timing(&path, &decoded).expect("mkv frame timing");
    assert!(
        worst <= TOLERANCE,
        "mkv worst error {worst} at sample {at} (tolerance {TOLERANCE})"
    );
}

#[test]
fn six_channel_order_matches_ffmpeg() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/six.ogg");
    let decoded = decode_ogg(&path).expect("decode six");
    let reference = reference(&path).expect("ffmpeg six");
    let (worst, at) = compare(&path, &decoded, &reference).expect("compare six");
    assert_eq!(decoded.channels, 6);
    compare_frame_timing(&path, &decoded).expect("six frame timing");
    assert!(
        worst <= TOLERANCE,
        "six worst error {worst} at sample {at} (tolerance {TOLERANCE})"
    );
}

#[test]
#[ignore = "scans the downloaded FATE corpus and real media"]
fn fate_corpus_matches_ffmpeg() {
    let directory = workspace().join("target/fate/vorbis");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&directory)
        .expect("FATE corpus in target/fate/vorbis")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|extension| extension == "ogg"))
        .collect();
    files.sort();
    if let Ok(only) = std::env::var("VORBIS_ONLY") {
        files.retain(|path| path.file_name().is_some_and(|name| name == only.as_str()));
    }
    let mut passed = 0usize;
    let mut failures = Vec::new();
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        match decode_ogg(path).and_then(|decoded| {
            let reference = reference(path)?;
            compare_frame_timing(path, &decoded)?;
            compare(path, &decoded, &reference).map(|(worst, at)| (decoded, worst, at))
        }) {
            Ok((decoded, worst, at)) => {
                let ok = worst <= TOLERANCE;
                println!(
                    "{name}: {} ch, {} Hz, {} samples, worst {worst:e} at {at} {}",
                    decoded.channels,
                    decoded.sample_rate,
                    decoded.samples.len(),
                    if ok { "ok" } else { "FAIL" }
                );
                if ok {
                    passed += 1;
                } else {
                    failures.push(format!("{name}: worst {worst:e} at {at}"));
                }
            }
            Err(error) => {
                println!("{name}: SKIP ({error})");
                failures.push(format!("{name}: {error}"));
            }
        }
    }
    println!("{passed}/{} FATE files within {TOLERANCE:e}", files.len());
    assert!(failures.is_empty(), "failures: {failures:#?}");
}
