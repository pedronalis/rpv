//! Deterministic random campaign: arbitrary rates, channel counts, block sizes and rate scales.
//!
//! The normal suite runs a two-second smoke campaign. The ten-minute campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-resample --release \
//!     --test fuzz long_campaign -- --ignored --nocapture
//! ```

use rpv_resample::{MAX_CHANNELS, MAX_RATE, MIN_RATE, Resampler};
use std::time::{Duration, Instant};

/// "RPVRES01", registered here and in the final report.
const SEED: u64 = 0x5250_5652_4553_3031;

const RATES: [u32; 10] = [
    8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 96_000, 192_000, 384_000,
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: u64) -> u64 {
        if limit == 0 { 0 } else { self.next() % limit }
    }

    fn sample(&mut self) -> f32 {
        (self.next() as u32 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    fn rate(&mut self) -> u32 {
        RATES[self.below(RATES.len() as u64) as usize]
    }

    fn random_rate(&mut self) -> u32 {
        MIN_RATE + self.below(u64::from(MAX_RATE - MIN_RATE) + 1) as u32
    }
}

fn campaign(seconds: u64) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut rng = Rng(SEED);
    let mut cases: u64 = 0;
    let mut input_frames_total: u64 = 0;
    let mut output_frames_total: u64 = 0;
    let mut last_report = Instant::now();
    while Instant::now() < deadline {
        cases += 1;
        let in_rate = if cases.is_multiple_of(32) {
            rng.random_rate()
        } else {
            rng.rate()
        };
        let out_rate = if cases.is_multiple_of(37) {
            rng.random_rate()
        } else {
            rng.rate()
        };
        let channels = match rng.below(10) {
            0 => 0,
            1 => MAX_CHANNELS + 1,
            2..=4 => [1usize, 2, 6, 8][rng.below(4) as usize],
            _ => 1 + rng.below(8) as usize,
        };
        let Ok(mut resampler) = Resampler::new(in_rate, out_rate, channels) else {
            continue;
        };
        assert!(
            resampler.taps() <= resampler.max_taps(),
            "case {cases}: {} taps",
            resampler.taps()
        );
        let scale = match rng.below(16) {
            0 => f64::NAN,
            1 => 2.0,
            2 => 0.1,
            _ => 0.95 + rng.below(1001) as f64 / 10_000.0,
        };
        if scale.is_finite() {
            resampler.set_rate_scale(scale).unwrap();
        } else {
            assert!(resampler.set_rate_scale(scale).is_err());
        }

        let mut output = Vec::new();
        let blocks = 1 + rng.below(12);
        for block_index in 0..blocks {
            let frames = match rng.below(20) {
                0 => 0,
                1 => 1,
                2..=5 => rng.below(64) as usize,
                _ => rng.below(8_192) as usize,
            };
            let mut input = Vec::with_capacity(frames * channels.max(1));
            for _ in 0..frames * channels.max(1) {
                input.push(rng.sample());
            }
            if rng.below(16) == 0 {
                input.push(rng.sample());
            }
            output.clear();
            let buffered_before = resampler.buffered_frames() as f64;
            match resampler.process(&input, &mut output) {
                Ok(produced) => {
                    assert_eq!(
                        produced * channels,
                        output.len(),
                        "case {cases} block {block_index}: produced {produced}"
                    );
                    for value in &output {
                        assert!(
                            value.is_finite() && value.abs() <= 8.0,
                            "case {cases} block {block_index}: sample {value}"
                        );
                    }
                    // A call may also drain frames buffered by earlier calls, so the bound covers
                    // the whole buffer, not only this block.
                    let expected = ((buffered_before + frames as f64) * f64::from(out_rate)
                        / f64::from(in_rate)
                        * 1.06)
                        .ceil() as usize
                        + 8;
                    assert!(
                        produced <= expected,
                        "case {cases} block {block_index}: {produced} outputs for {frames} frames"
                    );
                    assert!(
                        resampler.buffered_frames() <= frames + resampler.max_taps() + 8,
                        "case {cases} block {block_index}: {} buffered frames",
                        resampler.buffered_frames()
                    );
                    input_frames_total += frames as u64;
                    output_frames_total += produced as u64;
                    if rng.below(24) == 0 {
                        break;
                    }
                }
                Err(_) => {
                    // The one extra sample above deliberately breaks frame alignment.
                    assert_eq!(
                        input.len() % channels,
                        1 % channels,
                        "case {cases} block {block_index}: unexpected error"
                    );
                }
            }
        }
        if rng.below(8) == 0 {
            output.clear();
            resampler.finish(&mut output).unwrap();
            assert!(resampler.process(&[0.0; 1], &mut output).is_err());
            assert!(resampler.finish(&mut output).unwrap() == 0);
        }
        if last_report.elapsed() >= Duration::from_secs(10) {
            last_report = Instant::now();
            println!(
                "{cases} cases, {input_frames_total} input frames, {output_frames_total} output frames"
            );
        }
    }
    println!(
        "campaign: {cases} cases, {input_frames_total} input frames, {output_frames_total} output frames, seed {SEED:#018x}"
    );
}

#[test]
fn resampler_survives_random_blocks() {
    campaign(1);
}

#[test]
#[ignore = "ten-minute campaign; enable with RPV_FUZZ_SECS=600"]
fn long_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    campaign(seconds);
}
