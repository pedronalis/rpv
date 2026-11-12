//! Comparison with FFmpeg's own float Speex decoder (`speex`, not libspeex), frame by frame,
//! on the libspeex-encoded fixtures (`tests/data/generate.py`): every narrowband, wideband
//! and ultra-wideband sub-mode, CBR, VBR and DTX, intensity stereo, several frames per
//! packet, and Ogg, FLV, Matroska and AVI.
//!
//! The decoder keeps FFmpeg's operation order and precision and calls the same libm, so the
//! difference is 0 on every sample of every fixture, and the tolerance is 0. A libm whose
//! `expf`/`cosf`/`exp` round differently would show up here first.

mod common;
use common::*;
use std::path::Path;

/// Peak absolute difference allowed against FFmpeg in every frame.
const TOLERANCE: f32 = 0.0;

pub const FIXTURES: &[&str] = &[
    "nb-q0.spx",
    "nb-q1.spx",
    "nb-q2.spx",
    "nb-q3.spx",
    "nb-q5.spx",
    "nb-q7.spx",
    "nb-q9.spx",
    "nb-q10.spx",
    "wb-q0.spx",
    "wb-q2.spx",
    "wb-q4.spx",
    "wb-q6.spx",
    "wb-q8.spx",
    "wb-q10.spx",
    "uwb-q0.spx",
    "uwb-q3.spx",
    "uwb-q8.spx",
    "nb-vbr.spx",
    "wb-vbr.spx",
    "uwb-vbr.spx",
    "nb-dtx.spx",
    "wb-dtx.spx",
    "uwb-dtx.spx",
    "nb-stereo.spx",
    "wb-stereo.spx",
    "uwb-stereo.spx",
    "nb-fpp4.spx",
    "wb-fpp3.spx",
    "wb.flv",
    "nb-stereo.mkv",
    "nb.avi",
];

fn check(path: &Path) -> f32 {
    let stream = read(path);
    let (native, rejected) = decode(&stream);
    let reference = ffmpeg(path);
    let decoder = rpv_speex::Decoder::new(&stream.info).unwrap();
    let frame = decoder.frame_len() * usize::from(decoder.channels());
    let context = path.display().to_string();
    let c = compare(&native, &reference, frame, &context);
    eprintln!(
        "{}: packets={} rejected={} samples={} peak={:.3e} rms={:.3e}",
        path.file_name().unwrap().to_string_lossy(),
        stream.packets.len(),
        rejected.len(),
        native.len(),
        c.peak,
        c.rms,
    );
    for (index, peak) in c.frame_peaks.iter().enumerate() {
        assert!(*peak <= TOLERANCE, "{context} frame {index}: peak {peak}");
    }
    c.peak
}

#[test]
#[ignore = "CPU PCM oracle needs system FFmpeg; inputs are versioned fixtures"]
fn fixtures_match_ffmpeg() {
    let mut peak = 0f32;
    let mut failures = Vec::new();
    for name in FIXTURES {
        match std::panic::catch_unwind(|| check(&data(name))) {
            Ok(p) => peak = peak.max(p),
            Err(_) => failures.push(*name),
        }
    }
    eprintln!("max peak {peak:.3e}");
    assert!(failures.is_empty(), "{failures:?}");
}

/// FFmpeg expands each stereo frame at a mono frame's stride, so in a packet of several
/// stereo frames the next frame overwrites half of the previous one. The reference
/// decoder (libspeex, through FFmpeg) keeps them apart; so does this decoder, within the
/// small difference between the two implementations (about 1e-4 RMS on mono fixtures).
#[test]
#[ignore = "CPU PCM oracle needs system FFmpeg with libspeex"]
fn stereo_packets_of_several_frames_match_libspeex() {
    let path = data("nb-stereo-fpp2.spx");
    let stream = read(&path);
    let (native, rejected) = decode(&stream);
    assert!(rejected.is_empty());
    let output = std::process::Command::new("/usr/bin/ffmpeg")
        .args(["-v", "quiet", "-nostdin", "-c:a", "libspeex", "-i"])
        .arg(&path)
        .args(["-f", "f32le", "-"])
        .output()
        .unwrap();
    let reference: Vec<f32> = output
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let c = compare(&native, &reference, 320, "nb-stereo-fpp2.spx");
    eprintln!(
        "nb-stereo-fpp2.spx vs libspeex: peak={:.3e} rms={:.3e}",
        c.peak, c.rms
    );
    assert!(c.rms < 5e-4 && c.peak < 0.01);
    // FFmpeg's native decode of the same packets is far off.
    let broken = compare(&ffmpeg(&path), &reference, 320, "FFmpeg");
    assert!(broken.rms > 0.01);
}
