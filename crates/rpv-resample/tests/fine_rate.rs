//! Continuous rate adjustment: the output-rate scale is swept over +/-0.5% for 60 s and the
//! resulting stream must stay continuous (no step or click) with a bounded position derivative.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-resample --test fine_rate -- --nocapture
//! nice -n 19 cargo test -j 4 -p rpv-resample --release --test fine_rate -- --ignored --nocapture
//! ```

use rpv_resample::Resampler;
use std::f64::consts::TAU;

struct Report {
    frames: usize,
    max_step_error: f64,
    max_sample_jump: f64,
    expected_jump: f64,
}

fn sweep(in_rate: u32, out_rate: u32, expected_jump: f64, duration: f64) -> Report {
    let frames = (duration * f64::from(in_rate)).round() as usize;
    let mut input = Vec::with_capacity(frames);
    for frame in 0..frames {
        input.push((0.8 * (TAU * 1_000.0 * frame as f64 / f64::from(in_rate)).sin()) as f32);
    }
    let block = (in_rate / 10) as usize;
    let mut resampler = Resampler::new(in_rate, out_rate, 1).unwrap();
    let nominal = resampler.nominal_step();
    let mut output = Vec::with_capacity(frames * 2);
    let mut max_step_error: f64 = 0.0;
    for (index, chunk) in input.chunks(block).enumerate() {
        let time = index as f64 * block as f64 / f64::from(in_rate);
        let scale = 1.0 + 0.005 * (TAU * time / duration).sin();
        resampler.set_rate_scale(scale).unwrap();
        let before_frames = resampler.output_frames();
        let before_position = resampler.input_position();
        resampler.process(chunk, &mut output).unwrap();
        let produced = (resampler.output_frames() - before_frames) as f64;
        if produced > 0.0 {
            let step = (resampler.input_position() - before_position) / produced;
            let low = nominal / 1.005_001;
            let high = nominal / 0.994_999;
            let error = if step < low {
                low - step
            } else if step > high {
                step - high
            } else {
                0.0
            };
            max_step_error = max_step_error.max(error / nominal);
        }
    }
    resampler.finish(&mut output).unwrap();
    let mut max_sample_jump = 0.0f64;
    for pair in output[4_800..].windows(2) {
        max_sample_jump = max_sample_jump.max((f64::from(pair[1]) - f64::from(pair[0])).abs());
    }
    Report {
        frames: output.len(),
        max_step_error,
        max_sample_jump,
        expected_jump,
    }
}

fn assert_report(report: &Report, rate: u32, duration: f64) {
    let expected = (duration * f64::from(rate)).round() as usize;
    assert!(
        report.frames.abs_diff(expected) < expected / 200,
        "{} frames, expected {expected}",
        report.frames
    );
    assert!(
        report.max_step_error < 1e-9,
        "position step left the +/-0.5% band by {} of nominal",
        report.max_step_error
    );
    assert!(
        report.max_sample_jump < report.expected_jump,
        "sample jump {} exceeds the continuous sine bound {}",
        report.max_sample_jump,
        report.expected_jump
    );
}

#[test]
fn sixty_seconds_of_rate_sweep_stay_continuous() {
    let report = sweep(8_000, 9_600, 0.7, 60.0);
    println!(
        "8k -> 9.6k, 60 s: {} frames, step error {:.3e}, max sample jump {:.6} (bound {:.6})",
        report.frames, report.max_step_error, report.max_sample_jump, report.expected_jump
    );
    assert_report(&report, 9_600, 60.0);
}

#[test]
#[ignore = "long release proof; run with --release --ignored --nocapture"]
fn sixty_seconds_at_48_khz_stay_continuous() {
    let report = sweep(48_000, 48_000, 0.15, 60.0);
    println!(
        "48k -> 48k, 60 s: {} frames, step error {:.3e}, max sample jump {:.6} (bound {:.6})",
        report.frames, report.max_step_error, report.max_sample_jump, report.expected_jump
    );
    assert_report(&report, 48_000, 60.0);
}
