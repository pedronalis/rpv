//! Comparison with FFmpeg's `amrnb`/`amrwb` float decoders, frame by frame, on the fixtures
//! written by the 3GPP reference encoders (`tests/data/generate.sh`) and FFmpeg's FATE
//! samples (`fate_samples_match_ffmpeg`).
//!
//! The decoders follow FFmpeg's evaluation order, including its single/double precision mix
//! and four-wide synthesis filter, and use the same libm, so the measured difference is 0 on
//! every frame: all 8 NB and 9 WB modes, mode switches, overload, lost, bad-quality and
//! reserved frames, multi-frame 3GP samples cut short by an error, and the 18 FATE files
//! (11 minutes). [`TOLERANCE`] leaves room for a libm whose `exp2`/`cos`/`log10` round
//! differently, still 100x tighter than the 1e-4 MP2 bound.

mod common;
use common::*;
use std::path::Path;

/// Peak absolute difference allowed against FFmpeg in every frame.
const TOLERANCE: f32 = 1e-6;

fn check(path: &Path) -> Comparison {
    let stream = read(path);
    let (native, rejected) = decode(&stream);
    let reference = ffmpeg(path);
    let frame = rpv_amr::Band::of(&stream.info.codec).unwrap().frame_len();
    let context = path.display().to_string();
    let c = compare(&native, &reference, frame, &context);
    for (index, peak) in c.frame_peaks.iter().enumerate() {
        assert!(*peak <= TOLERANCE, "{context} frame {index}: peak {peak}");
    }
    eprintln!(
        "{}: codec={:?} packets={} rejected={} samples={} peak={:.3e} rms={:.3e}",
        path.file_name().unwrap().to_string_lossy(),
        stream.info.codec,
        stream.packets.len(),
        rejected.len(),
        native.len(),
        c.peak,
        c.rms,
    );
    c
}

/// FFmpeg's FATE AMR samples (3GP for wideband): `RPV_AMR_SAMPLES` names the folder that
/// holds `amrnb/` and `amrwb/`.
#[test]
#[ignore = "needs the FATE samples and system FFmpeg"]
fn fate_samples_match_ffmpeg() {
    let root = std::env::var_os("RPV_AMR_SAMPLES").expect("RPV_AMR_SAMPLES");
    let mut count = 0;
    for band in ["amrnb", "amrwb"] {
        let mut files: Vec<_> = std::fs::read_dir(Path::new(&root).join(band))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "amr" || e == "awb"))
            .collect();
        files.sort();
        for path in files {
            check(&path);
            count += 1;
        }
    }
    assert!(count > 0);
}

/// Every speech mode, mode switches, overload, and lost, bad and reserved frames (spliced in
/// `*-lossy`), in storage files and in 3GP with one and five frames per sample.
const FIXTURES: &[&str] = &[
    "nb-4k75.amr",
    "nb-5k15.amr",
    "nb-5k9.amr",
    "nb-6k7.amr",
    "nb-7k4.amr",
    "nb-7k95.amr",
    "nb-10k2.amr",
    "nb-12k2.amr",
    "nb-switch.amr",
    "nb-loud.amr",
    "nb-lossy.amr",
    "nb-single.3gp",
    "nb-multi.3gp",
    "nb-lossy-multi.3gp",
    "wb-6k60.awb",
    "wb-8k85.awb",
    "wb-12k65.awb",
    "wb-14k25.awb",
    "wb-15k85.awb",
    "wb-18k25.awb",
    "wb-19k85.awb",
    "wb-23k05.awb",
    "wb-23k85.awb",
    "wb-switch.awb",
    "wb-loud.awb",
    "wb-lossy.awb",
    "wb-single.3gp",
    "wb-multi.3gp",
    "wb-lossy-multi.3gp",
];

#[test]
#[ignore = "CPU PCM oracle needs system FFmpeg; inputs are versioned fixtures"]
fn fixtures_match_ffmpeg() {
    let mut peak = 0f32;
    for name in FIXTURES {
        peak = peak.max(check(&data(name)).peak);
    }
    eprintln!("max peak {peak:.3e}");
}
