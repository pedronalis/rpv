//! Oracle checks for Layer I and Layer II.
//!
//! The FATE suite has no elementary MP1/MP2 conformance vectors: `mp3-conformance` holds only
//! Layer III (its `he_*`, `si_*` and `compl` files are all Layer III). The real MP2 vector used
//! here comes from the FATE container that carries MP2, extracted losslessly with `-c:a copy`:
//!
//! * `mpeg2/xdcam8mp2-1s_small.ts` (48 kHz stereo, 384 kbit/s, 84 frames)
//!
//! The committed `tests/data/layer12` vectors are synthetic frames built from the standard:
//! every Layer II allocation table (0-4), every quantizer class 0-16, all four scalefactor
//! groups, MPEG-2 LSF, and joint/intensity stereo for both layers. The reference is always
//! `/usr/bin/ffmpeg -f f32le`; its default MP1/MP2 decoder is the fixed-point one, which rounds
//! to 16 bits, so the fixed tolerance is 1e-4 peak and 2e-5 RMS (measured about 3.1e-5 and
//! 1.25e-5, one half of a 16-bit step).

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
            den: sample_rate.max(1) as i64,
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

#[derive(Debug, Default)]
struct Diff {
    max: f32,
    rms: f64,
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
    }
}

fn vectors(folder: &Path, skip_synthetic: bool) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "mp2" || extension == "mp1")
                && !(skip_synthetic
                    && path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("synth")))
        })
        .collect();
    paths.sort();
    paths
}

fn check_vectors(paths: &[PathBuf]) -> usize {
    let mut checked = 0usize;
    for path in paths {
        let data = fs::read(path).expect("vector");
        let ours = decode(&data, 48000, 2).expect("decode");
        let expected = reference(path).expect("ffmpeg");
        let diff = compare(&ours, &expected);
        eprintln!(
            "{}: samples {} ref {} rms {:.3e} max {:.3e} peak {:.4}",
            path.display(),
            ours.len(),
            expected.len(),
            diff.rms,
            diff.max,
            ours.iter()
                .fold(0.0f32, |peak, value| peak.max(value.abs()))
        );
        assert_eq!(
            ours.len(),
            expected.len(),
            "{} sample count",
            path.display()
        );
        assert!(
            diff.max <= 1.0e-4,
            "{} max error {:.3e} above 1e-4",
            path.display(),
            diff.max
        );
        assert!(
            diff.rms <= 2.0e-5,
            "{} RMS error {:.3e} above 2e-5",
            path.display(),
            diff.rms
        );
        checked += 1;
    }
    checked
}

#[test]
fn synthetic_layer12_vectors_match_ffmpeg() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/layer12");
    let paths = vectors(&folder, false);
    assert_eq!(paths.len(), 11, "all committed Layer I/II vectors");
    assert_eq!(check_vectors(&paths), 11);
}

#[test]
#[ignore = "FATE MP2 container (read only, extracted to target/mp12)"]
fn fate_mp2() {
    let folder = workspace().join("target/mp12");
    fs::create_dir_all(&folder).unwrap();
    let extracted = folder.join("xdcam.mp2");
    let container = workspace().join("target/fate/mpeg2/xdcam8mp2-1s_small.ts");
    if !extracted.is_file() && container.is_file() {
        let status = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-threads", "2", "-i"])
            .arg(&container)
            .args(["-map", "0:a:0", "-c:a", "copy", "-f", "mp2"])
            .arg(&extracted)
            .status()
            .expect("extract MP2");
        assert!(status.success(), "extract FATE MP2 from TS");
    }
    let paths = vectors(&folder, true);
    assert!(!paths.is_empty(), "no extracted FATE MP2 vector");
    assert!(check_vectors(&paths) >= 1);
}

/// The FATE `he_free` vector is a free-format Layer III stream: every frame header has bitrate
/// index zero, so FFmpeg's demuxer and decoder both reject it. The oracle is a small libavcodec
/// program (`tests/mpa-free-oracle.c`) that splits the 391/392-byte frames itself, rewrites the
/// bitrate index only for the decoder header, and decodes one frame per packet. The ISO PCM
/// reference that ships beside the bitstream is also checked: its 67 frames are the first 67 of
/// the 68 in the file.
#[test]
#[ignore = "FFmpeg free-format Layer III vector"]
fn free_format_he_free() {
    let input = workspace().join("target/fate/mp3-conformance/he_free.bit");
    if !input.is_file() {
        eprintln!("no {}", input.display());
        return;
    }
    let helper = workspace().join("target/mpa-free-oracle");
    if !helper.is_file() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mpa-free-oracle.c");
        let flags = Command::new("pkg-config")
            .args(["--cflags", "--libs", "libavcodec", "libavutil"])
            .output()
            .expect("pkg-config");
        assert!(flags.status.success(), "pkg-config libavcodec");
        let mut build = Command::new("cc");
        build.args(["-O2", "-o"]).arg(&helper).arg(&source);
        for flag in String::from_utf8_lossy(&flags.stdout).split_whitespace() {
            build.arg(flag);
        }
        let status = build.status().expect("cc");
        assert!(status.success(), "build free-format oracle");
    }
    let reference_path = workspace().join("target/mp12/he_free.ref.f32");
    fs::create_dir_all(reference_path.parent().unwrap()).unwrap();
    let status = Command::new(&helper)
        .arg(&input)
        .arg(&reference_path)
        .status()
        .expect("oracle");
    assert!(status.success(), "free-format oracle");
    let reference_bytes = fs::read(&reference_path).expect("reference");
    let expected: Vec<f32> = reference_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect();
    let data = fs::read(&input).expect("he_free");
    let ours = decode(&data, 44100, 2).expect("decode");
    let diff = compare(&ours, &expected);
    eprintln!(
        "he_free: samples {} ref {} rms {:.3e} max {:.3e} peak {:.4}",
        ours.len(),
        expected.len(),
        diff.rms,
        diff.max,
        ours.iter()
            .fold(0.0f32, |peak, value| peak.max(value.abs()))
    );
    assert_eq!(ours.len(), expected.len(), "he_free sample count");
    assert!(diff.max < 1.0e-4, "he_free max error {:.3e}", diff.max);

    // The suite's ISO reference is 67 frames of signed 16-bit stereo; the 68th frame in the
    // bitstream has no counterpart there.
    let pcm = workspace().join("target/fate/mp3-conformance/he_free.pcm");
    if let Ok(bytes) = fs::read(&pcm) {
        let expected16: Vec<i16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| i16::from_le_bytes(*chunk))
            .collect();
        let frames = expected16.len() / 2 / 1152;
        let mut worst = 0i32;
        for index in 0..expected16.len() {
            let ours16 = (ours[index] * 32768.0).round() as i32;
            worst = worst.max((ours16 - expected16[index] as i32).abs());
        }
        eprintln!(
            "he_free ISO PCM: {frames} frames ({} samples), worst {worst} LSB",
            expected16.len()
        );
        assert!(worst <= 1, "he_free ISO PCM differs by {worst} LSB");
    }
}
