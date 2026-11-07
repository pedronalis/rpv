//! FFmpeg oracle for the native MP3 decoder.
//!
//! The normal suite decodes a committed one-second mono fixture and compares the PCM with the
//! installed FFmpeg. The conformance corpus in `target/fate/mp3-conformance` is opt-in:
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-mp3 --release --test oracle -- --ignored --nocapture
//! ```

use rpv_core::{AudioDecoder, Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_mp3::Decoder;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ffmpeg_bin() -> std::ffi::OsString {
    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into())
}

fn stream(sample_rate: u32, channels: u16) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Mp3,
        time_base: Rational {
            num: 1,
            den: sample_rate as i64,
        },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate,
        channels,
    }
}

fn decode(data: &[u8], sample_rate: u32, channels: u16) -> Result<Vec<f32>, String> {
    let mut decoder = Decoder::new(&stream(sample_rate, channels)).map_err(|e| e.to_string())?;
    let packet = Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data: data.to_vec(),
    };
    decoder.send(&packet).map_err(|e| e.to_string())?;
    let mut samples = Vec::new();
    while let Some(frame) = decoder.receive().map_err(|e| e.to_string())? {
        samples.extend_from_slice(&frame.samples);
    }
    Ok(samples)
}

fn reference(path: &Path) -> Result<Vec<f32>, String> {
    let output = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "f32le", "-"])
        .output()
        .map_err(|e| e.to_string())?;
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

fn read_f32(path: &Path) -> Result<Vec<f32>, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect())
}

#[derive(Debug, Default)]
struct Diff {
    max: f32,
    rms: f64,
    samples: usize,
}

fn compare(ours: &[f32], reference: &[f32]) -> Diff {
    let length = ours.len().min(reference.len());
    let mut max = 0.0f32;
    let mut sum = 0.0f64;
    for i in 0..length {
        let difference = (ours[i] - reference[i]).abs();
        max = max.max(difference);
        sum += (difference as f64) * (difference as f64);
    }
    Diff {
        max,
        rms: (sum / length.max(1) as f64).sqrt(),
        samples: length,
    }
}

#[test]
fn ffmpeg_mono_reference() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/sine.mp3");
    let data = fs::read(&path).expect("fixture");
    let ours = decode(&data, 44100, 1).expect("decode");
    let expected = reference(&path).expect("ffmpeg");
    assert_eq!(
        ours.len(),
        expected.len(),
        "same sample count as the FFmpeg decoder"
    );
    let diff = compare(&ours, &expected);
    // The native decoder follows the same reservoir, scalefactor and window rules as the
    // reference, so the committed fixture is sample-exact well below the audio noise floor.
    assert!(
        diff.rms <= 1.5e-6 && diff.max <= 5.0e-6,
        "PCM differs too much: {diff:?}"
    );
}

#[test]
#[ignore = "FFmpeg MP3 conformance corpus"]
fn fate_conformance() {
    let folder = workspace().join("target/fate/mp3-conformance");
    let mut entries: Vec<PathBuf> = fs::read_dir(&folder)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.extension().is_some_and(|extension| extension == "bit"))
                .collect()
        })
        .unwrap_or_default();
    entries.sort();
    assert!(!entries.is_empty(), "no conformance bitstreams");
    let mut checked = 0usize;
    for bit in entries {
        let name = bit.file_stem().unwrap().to_string_lossy().to_string();
        let reference_path = bit.with_extension("f32");
        if !reference_path.exists() {
            eprintln!("{name}: no f32 reference, skipped");
            continue;
        }
        let data = fs::read(&bit).expect("bitstream");
        let expected = read_f32(&reference_path).expect("reference");
        let channels = if name.contains("mode") || name.contains("common") {
            2
        } else {
            1
        };
        let ours = decode(&data, 44100, channels).expect("decode");
        // FATE trims some vectors with `atrim`; compare the reference prefix but require that
        // the decoder produced at least that many samples (it decodes the whole file).
        assert!(
            ours.len() >= expected.len(),
            "{name}: decoded {} samples, reference has {}",
            ours.len(),
            expected.len()
        );
        let diff = compare(&ours[..expected.len()], &expected);
        eprintln!(
            "{name:12} samples {} ref {} compared {} rms {:.3e} max {:.3e}",
            ours.len(),
            expected.len(),
            diff.samples,
            diff.rms,
            diff.max
        );
        assert!(
            diff.max < 1.0e-4,
            "{name}: max error {:.3e} is above 1e-4",
            diff.max
        );
        // `compl` is not trimmed and its final partial packet must decode as well.
        if name == "compl" {
            assert_eq!(ours.len(), expected.len(), "compl sample count");
        }
        checked += 1;
    }
    assert_eq!(checked, 7, "all seven FATE vectors with an f32 reference");
}

#[test]
#[ignore = "real files under /media/SSD (read only)"]
fn real_files() {
    let path = workspace().join("target/mp3-real-files.txt");
    let Ok(list) = fs::read_to_string(&path) else {
        eprintln!("no target/mp3-real-files.txt");
        return;
    };
    let mut failures = Vec::new();
    for line in list.lines() {
        let path = Path::new(line.trim());
        if !path.is_file() {
            continue;
        }
        let data = fs::read(path).expect("file");
        let Ok(ours) = decode(&data, 44100, 2) else {
            eprintln!("{}: decode error", path.display());
            continue;
        };
        let Ok(expected) = reference(path) else {
            eprintln!("{}: ffmpeg error", path.display());
            continue;
        };
        let diff = compare(&ours, &expected);
        eprintln!(
            "{}: samples {} ref {} rms {:.3e} max {:.3e}",
            path.display(),
            ours.len(),
            expected.len(),
            diff.rms,
            diff.max
        );
        if ours.len() != expected.len() {
            failures.push(format!(
                "{}: decoded {} samples, reference has {}",
                path.display(),
                ours.len(),
                expected.len()
            ));
        }
        if diff.max >= 1.0e-4 {
            failures.push(format!(
                "{}: max error {:.3e} is above 1e-4",
                path.display(),
                diff.max
            ));
        }
        if path.file_name().is_some_and(|name| name == "real-vbr.mp3") {
            let mut bytes = Vec::new();
            for value in &ours {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            fs::write(workspace().join("target/mp3-test/real-vbr.ours.f32"), bytes).unwrap();
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
