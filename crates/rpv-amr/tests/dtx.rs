//! Discontinuous transmission: SID frames and the `NO_DATA` frames between them decode to
//! comfort noise. FFmpeg does not implement it, so the reference is the 3GPP fixed-point
//! decoder (libopencore-amrnb/-amrwb), whose per-frame level `tests/data/generate.py` stores
//! in `*-dtx.ref`. The noise follows the reference's pseudo-random generators, so the same
//! pulses or samples come out and the per-frame level is compared; the spectrum and the
//! level are evaluated in floating point, so the waveform is not bit exact. Measured: at
//! most 0.38 dB (NB) and 0.27 dB (WB) on every comfort noise frame above -70 dBFS.
//!
//! Speech is compared with FFmpeg in `oracle.rs`; after a silence period it restarts from
//! the reset state of the reference, which FFmpeg (no comfort noise) cannot show.

mod common;
use common::*;

/// Per-frame RMS in dB re full scale, -200 for digital silence.
fn levels(samples: &[f32], frame: usize) -> Vec<f64> {
    samples
        .chunks(frame)
        .map(|f| {
            let energy = f.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / frame as f64;
            if energy > 0.0 {
                10.0 * energy.log10()
            } else {
                -200.0
            }
        })
        .collect()
}

/// (frame type, level) per frame of the reference decode.
fn reference(name: &str) -> Vec<(u8, f64)> {
    std::fs::read_to_string(data(name))
        .unwrap()
        .lines()
        .map(|line| {
            let (kind, level) = line.split_once(' ').unwrap();
            (kind.parse().unwrap(), level.parse().unwrap())
        })
        .collect()
}

/// Largest level difference allowed on a comfort noise frame.
const TOLERANCE_DB: f64 = 0.5;
/// Below this the reference's 13-bit output (it clears the 3 low bits) dominates the level.
const FLOOR_DB: f64 = -70.0;

/// Decodes `stream` and compares each comfort noise frame's level with the reference;
/// returns the largest difference.
fn check(stream: &str, reference_name: &str, sid: u8) -> f64 {
    let stream = read(&data(stream));
    let (native, rejected) = decode(&stream);
    assert!(rejected.is_empty(), "{rejected:?}");
    let frame = rpv_amr::Band::of(&stream.info.codec).unwrap().frame_len();
    let native = levels(&native, frame);
    let reference = reference(reference_name);
    // SID and NO_DATA frames produce 20 ms each, so the decodes align frame by frame.
    assert_eq!(native.len(), reference.len());
    let (mut noise, mut count) = (0f64, 0);
    for (index, (level, (kind, expected))) in native.iter().zip(&reference).enumerate() {
        if *kind < sid || *expected < FLOOR_DB {
            continue;
        }
        let diff = (level - expected).abs();
        assert!(
            diff <= TOLERANCE_DB,
            "{reference_name} frame {index}: {level:.2} dB, reference {expected:.2} dB"
        );
        noise = noise.max(diff);
        count += 1;
    }
    assert!(count > 50, "{count} comfort noise frames");
    eprintln!("{reference_name}: {count} comfort noise frames, max level difference {noise:.2} dB");
    noise
}

#[test]
fn nb_comfort_noise_follows_the_reference_level() {
    check("nb-dtx.amr", "nb-dtx.ref", 8);
}

#[test]
fn wb_comfort_noise_follows_the_reference_level() {
    check("wb-dtx.awb", "wb-dtx.ref", 9);
}
