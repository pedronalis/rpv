//! Comparison against FFmpeg's SoXR resampler. The task asks for the difference in dB, not for
//! bit equality: both are linear-phase high-quality converters with different kernels.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-resample --test soxr -- --nocapture
//! ```

use rpv_resample::Resampler;
use std::{
    f64::consts::TAU,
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

fn signal(rate: u32) -> Vec<f32> {
    let frames = rate as usize * 2;
    let mut samples = Vec::with_capacity(frames);
    let tones = [
        (440.0, 0.22),
        (997.0, 0.18),
        (3_100.0, 0.12),
        (11_025.0, 0.08),
        (19_000.0, 0.04),
    ];
    for frame in 0..frames {
        let time = frame as f64 / f64::from(rate);
        let mut value = 0.0;
        for (frequency, amplitude) in tones {
            value += amplitude * (TAU * frequency * time).sin();
        }
        samples.push(value as f32);
    }
    samples
}

fn resample(input: &[f32], in_rate: u32, out_rate: u32) -> Vec<f32> {
    let mut resampler = Resampler::new(in_rate, out_rate, 1).unwrap();
    let mut output = Vec::new();
    for chunk in input.chunks(4096) {
        resampler.process(chunk, &mut output).unwrap();
    }
    resampler.finish(&mut output).unwrap();
    output
}

/// Best lag of `reference` against `ours`, by normalized cross-correlation on a window.
fn best_lag(ours: &[f32], reference: &[f32], start: usize, window: usize, search: i64) -> i64 {
    let anchor = &ours[start..start + window];
    let mut best = (f64::NEG_INFINITY, 0i64);
    for lag in -search..=search {
        let base = start as i64 + lag;
        if base < 0 {
            continue;
        }
        let base = base as usize;
        if base + window > reference.len() {
            continue;
        }
        let mut dot = 0.0;
        let mut energy = 0.0;
        for index in 0..window {
            let sample = f64::from(reference[base + index]);
            dot += f64::from(anchor[index]) * sample;
            energy += sample * sample;
        }
        let score = if energy > 0.0 {
            dot / energy.sqrt()
        } else {
            0.0
        };
        if score > best.0 {
            best = (score, lag);
        }
    }
    best.1
}

fn difference_db(ours: &[f32], reference: &[f32], start: usize, length: usize) -> (f64, f64) {
    let mut signal = 0.0;
    let mut difference = 0.0;
    for index in 0..length {
        let a = f64::from(ours[start + index]);
        let b = f64::from(reference[start + index]);
        signal += a * a;
        difference += (a - b) * (a - b);
    }
    (
        10.0 * (difference / signal).log10(),
        (difference / length as f64).sqrt(),
    )
}

fn compare(in_rate: u32, out_rate: u32, tag: &str) {
    let directory = workspace().join("target/resample-oracle");
    fs::create_dir_all(&directory).unwrap();
    let input_path = directory.join(format!("{tag}-in.raw"));
    let output_path = directory.join(format!("{tag}-soxr.raw"));
    let input = signal(in_rate);
    let mut bytes = Vec::with_capacity(input.len() * 4);
    for sample in &input {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(&input_path, bytes).unwrap();

    let status = Command::new("nice")
        .arg("-n")
        .arg("19")
        .arg(ffmpeg_bin())
        .args(["-v", "error", "-y", "-f", "f32le", "-ar"])
        .arg(in_rate.to_string())
        .args(["-ac", "1", "-i"])
        .arg(&input_path)
        .arg("-af")
        .arg(format!("aresample={out_rate}:resampler=soxr:precision=28"))
        .args(["-f", "f32le", "-ar"])
        .arg(out_rate.to_string())
        .arg(&output_path)
        .status();
    let Ok(status) = status else {
        println!("skipping {tag}: ffmpeg is not available");
        return;
    };
    if !status.success() {
        println!("skipping {tag}: ffmpeg could not run SoXR (is libsoxr enabled?)");
        return;
    }
    let raw = fs::read(&output_path).unwrap();
    let (chunks, _) = raw.as_chunks::<4>();
    let reference: Vec<f32> = chunks
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect();
    let ours = resample(&input, in_rate, out_rate);
    let window = 8_192;
    let start = 20_000;
    assert!(ours.len() > start + window && reference.len() > start + window);
    let lag = best_lag(&ours, &reference, start, window, 4_096);
    // Refine on a longer segment once the delay is known.
    let mut refined = (f64::NEG_INFINITY, lag);
    for candidate in lag - 2..=lag + 2 {
        let base = start as i64 + candidate;
        if base < 0 {
            continue;
        }
        let base = base as usize;
        if base + 48_000 > reference.len() || start + 48_000 > ours.len() {
            continue;
        }
        let mut dot = 0.0;
        let mut energy = 0.0;
        for index in 0..48_000 {
            let sample = f64::from(reference[base + index]);
            dot += f64::from(ours[start + index]) * sample;
            energy += sample * sample;
        }
        let score = dot / energy.sqrt();
        if score > refined.0 {
            refined = (score, candidate);
        }
    }
    let lag = refined.1;
    let (decibels, rms) = difference_db(&ours, &reference, start, 48_000);
    println!(
        "{in_rate} -> {out_rate}: lag {lag} samples, difference {decibels:.1} dB (RMS {rms:.3e}) vs SoXR"
    );
    assert!(
        decibels < -60.0,
        "{in_rate} -> {out_rate} differs from SoXR by {decibels} dB"
    );
}

#[test]
fn forty_four_one_to_forty_eight_matches_soxr() {
    compare(44_100, 48_000, "44k-48k");
}

#[test]
fn forty_eight_to_forty_four_one_matches_soxr() {
    compare(48_000, 44_100, "48k-44k");
}
