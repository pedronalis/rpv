//! Measured quality of the conversion, not a bit-for-bit comparison.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-resample --test quality -- --nocapture
//! nice -n 19 cargo test -j 4 -p rpv-resample --release --test quality -- --ignored --nocapture
//! ```

use rpv_resample::Resampler;
use std::f64::consts::TAU;
use std::time::Instant;

fn resample(input: &[f32], in_rate: u32, out_rate: u32, channels: usize) -> Vec<f32> {
    let mut resampler = Resampler::new(in_rate, out_rate, channels).unwrap();
    let mut output = Vec::new();
    let block = 4096 * channels;
    for chunk in input.chunks(block) {
        resampler.process(chunk, &mut output).unwrap();
    }
    resampler.finish(&mut output).unwrap();
    output
}

fn tone(rate: u32, seconds: f64, frequency: f64, amplitude: f64, channels: usize) -> Vec<f32> {
    let frames = (seconds * f64::from(rate)).round() as usize;
    let mut samples = Vec::with_capacity(frames * channels);
    for frame in 0..frames {
        let value = (amplitude * (TAU * frequency * frame as f64 / f64::from(rate)).sin()) as f32;
        for _ in 0..channels {
            samples.push(value);
        }
    }
    samples
}

/// Least-squares fit of `a*sin + b*cos`; returns amplitude, phase and residual RMS.
fn fit_tone(samples: &[f32], rate: f64, frequency: f64) -> (f64, f64, f64) {
    let omega = TAU * frequency / rate;
    let mut ss = 0.0;
    let mut cc = 0.0;
    let mut sc = 0.0;
    let mut ys = 0.0;
    let mut yc = 0.0;
    for (index, &sample) in samples.iter().enumerate() {
        let angle = omega * index as f64;
        let s = angle.sin();
        let c = angle.cos();
        let y = f64::from(sample);
        ss += s * s;
        cc += c * c;
        sc += s * c;
        ys += y * s;
        yc += y * c;
    }
    let determinant = ss * cc - sc * sc;
    let a = (ys * cc - yc * sc) / determinant;
    let b = (yc * ss - ys * sc) / determinant;
    let mut residual = 0.0;
    for (index, &sample) in samples.iter().enumerate() {
        let angle = omega * index as f64;
        let fitted = a * angle.sin() + b * angle.cos();
        let difference = f64::from(sample) - fitted;
        residual += difference * difference;
    }
    let residual = (residual / samples.len() as f64).sqrt();
    (a.hypot(b), b.atan2(a), residual)
}

/// Blackman-Harris windowed DFT magnitude. Normalization cancels in every ratio measured here.
fn windowed_amplitude(samples: &[f32], rate: f64, frequency: f64) -> f64 {
    let count = samples.len();
    let omega = TAU * frequency / rate;
    let mut real = 0.0;
    let mut imaginary = 0.0;
    for (index, &sample) in samples.iter().enumerate() {
        let phase = TAU * index as f64 / count as f64;
        let window = 0.358_75 - 0.488_29 * phase.cos() + 0.141_28 * (2.0 * phase).cos()
            - 0.011_68 * (3.0 * phase).cos();
        let angle = omega * index as f64;
        real += f64::from(sample) * window * angle.cos();
        imaginary -= f64::from(sample) * window * angle.sin();
    }
    real.hypot(imaginary)
}

#[test]
fn passband_ripple_stays_below_a_tenth_of_a_db_to_20_khz() {
    let frequencies = [
        20.0, 50.0, 100.0, 200.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 12_000.0, 16_000.0,
        18_000.0, 19_000.0, 19_500.0, 19_900.0, 20_000.0,
    ];
    let mut worst: f64 = 0.0;
    for frequency in frequencies {
        let input = tone(44_100, 1.0, frequency, 0.5, 1);
        let output = resample(&input, 44_100, 48_000, 1);
        let segment = &output[4_800..4_800 + 40_000];
        let (amplitude, _, _) = fit_tone(segment, 48_000.0, frequency);
        let decibels = 20.0 * (amplitude / 0.5).log10();
        if decibels.abs() > worst.abs() {
            worst = decibels;
        }
    }
    println!("44.1 -> 48 pass band: worst deviation {worst:.6} dB");
    assert!(worst.abs() < 0.1, "pass-band ripple {worst} dB");
}

#[test]
fn image_rejection_is_at_least_100_db() {
    let mut worst: f64 = -400.0;
    let mut worst_case = (0.0, 0.0);
    for fundamental in [1_000.0, 3_000.0, 10_000.0, 19_000.0] {
        let input = tone(44_100, 1.0, fundamental, 0.5, 1);
        let output = resample(&input, 44_100, 48_000, 1);
        let segment = &output[..48_000];
        let reference = windowed_amplitude(segment, 48_000.0, fundamental);
        for harmonic in 1..=3u32 {
            for sign in [-1.0f64, 1.0] {
                let mut image = (f64::from(harmonic) * 44_100.0 + sign * fundamental) % 48_000.0;
                if image > 24_000.0 {
                    image = 48_000.0 - image;
                }
                if image < 20.0 || (image - fundamental).abs() < 1.0 {
                    continue;
                }
                let amplitude = windowed_amplitude(segment, 48_000.0, image);
                let decibels = 20.0 * (amplitude / reference).log10();
                if decibels > worst {
                    worst = decibels;
                    worst_case = (fundamental, image);
                }
            }
        }
    }
    println!(
        "44.1 -> 48 image rejection: worst {worst:.1} dB (tone {:.0} Hz, image {:.0} Hz)",
        worst_case.0, worst_case.1
    );
    assert!(worst < -100.0, "image rejection {worst} dB");
}

#[test]
fn thd_plus_noise_of_a_1_khz_tone_is_below_minus_110_db() {
    let input = tone(44_100, 2.0, 1_000.0, 0.5, 1);
    let output = resample(&input, 44_100, 48_000, 1);
    let segment = &output[4_800..4_800 + 48_000];
    let (amplitude, _, residual_rms) = fit_tone(segment, 48_000.0, 1_000.0);
    let fundamental_rms = amplitude / std::f64::consts::SQRT_2;
    let decibels = 20.0 * (residual_rms / fundamental_rms).log10();
    println!("44.1 -> 48 THD+N at 1 kHz: {decibels:.1} dB");
    assert!(decibels < -110.0, "THD+N {decibels} dB");
}

#[test]
fn group_delay_is_constant_and_documented() {
    let resampler = Resampler::new(44_100, 48_000, 1).unwrap();
    assert_eq!(resampler.group_delay_frames(), 52.0);
    assert!((resampler.group_delay_seconds() - 52.0 / 44_100.0).abs() < 1e-15);
    assert!((resampler.group_delay_output_frames() - 52.0 * 48_000.0 / 44_100.0).abs() < 1e-9);
    let down = Resampler::new(48_000, 44_100, 1).unwrap();
    assert_eq!(down.group_delay_frames(), 108.0);
    assert_eq!(down.taps(), 216);

    for frequency in [1_000.0, 5_000.0, 10_000.0, 15_000.0, 19_000.0] {
        let input = tone(44_100, 1.0, frequency, 0.5, 1);
        let output = resample(&input, 44_100, 48_000, 1);
        let segment = &output[4_800..4_800 + 40_000];
        let (_, phase, _) = fit_tone(segment, 48_000.0, frequency);
        assert!(phase.abs() < 0.01, "phase {phase} rad at {frequency} Hz");
    }
    println!(
        "group delay: 52 input frames = {:.3} ms at 44.1 kHz; 108 input frames = {:.3} ms at 48 kHz",
        52.0 / 44_100.0 * 1e3,
        108.0 / 48_000.0 * 1e3
    );
}

#[test]
fn impulse_response_is_symmetric() {
    let mut input = vec![0.0; 48_000];
    input[1_000] = 1.0;
    let output = resample(&input, 48_000, 48_000, 1);
    let peak = output
        .iter()
        .enumerate()
        .max_by(|left, right| left.1.abs().total_cmp(&right.1.abs()))
        .map(|(index, _)| index)
        .unwrap();
    assert_eq!(peak, 1_000);
    for distance in 1..60 {
        let left = output[peak - distance];
        let right = output[peak + distance];
        assert!(
            (left - right).abs() < 1e-6,
            "asymmetry at {distance}: {left} vs {right}"
        );
    }
}

#[test]
#[ignore = "release benchmark; run with --release --ignored --nocapture"]
fn performance_is_at_least_200_times_real_time() {
    if cfg!(debug_assertions) {
        println!("performance test skipped in debug");
        return;
    }
    let input = tone(44_100, 10.0, 1_000.0, 0.2, 2);
    let start = Instant::now();
    let output = resample(&input, 44_100, 48_000, 2);
    let elapsed = start.elapsed().as_secs_f64();
    let audio_seconds = (output.len() / 2) as f64 / 48_000.0;
    let realtime = audio_seconds / elapsed;
    println!(
        "stereo 44.1 -> 48: {:.3} s of audio in {:.6} s = {realtime:.1}x real time",
        audio_seconds, elapsed
    );
    assert!(realtime >= 200.0, "only {realtime}x real time");
}
