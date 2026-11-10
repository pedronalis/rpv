//! Player-side sample-rate conversion: placement, flushing, passthrough and quality.
//!
//! Never opens an audio device: every test drives `enqueue` and the output callback by hand.
use super::*;
use std::f64::consts::TAU;

fn device(rate: u32, channels: u16) -> Audio {
    let mut audio = Audio::new(true);
    audio.simulated = false;
    audio.rate = rate;
    audio.channels = channels;
    audio
}

/// Feeds interleaved `input` in blocks of `block` frames with contiguous timestamps.
fn feed(audio: &mut Audio, input: &[f32], rate: u32, channels: u16, pts: f64, block: usize) {
    for (index, chunk) in input.chunks(block * channels as usize).enumerate() {
        audio.enqueue(
            &AudioFrame {
                pts: 0,
                sample_rate: rate,
                channels,
                samples: chunk.to_vec(),
            },
            pts + (index * block) as f64 / f64::from(rate),
        );
    }
}

/// Runs the output callback for `frames` device frames, exactly as the device would.
fn drain(audio: &Audio, frames: usize) -> Vec<f32> {
    let channels = audio.channels as usize;
    let mut state = audio.state.lock().unwrap();
    let mut output = vec![0f32; frames * channels];
    for chunk in output.chunks_mut(480 * channels) {
        fill(chunk, &mut state, audio.rate, audio.channels, 0.0);
    }
    output
}

fn channel(interleaved: &[f32], channels: usize, index: usize) -> Vec<f32> {
    interleaved.iter().skip(index).step_by(channels).copied().collect()
}

/// Deterministic noise in [-1, 1).
fn noise(count: usize, seed: u64) -> Vec<f32> {
    let mut state = seed;
    (0..count)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((state >> 40) as f32 / (1u64 << 23) as f32) - 1.0
        })
        .collect()
}

fn sine(rate: u32, frequency: f64, amplitude: f64, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|n| (amplitude * (TAU * frequency * n as f64 / f64::from(rate)).sin()) as f32)
        .collect()
}

/// Energy centroid of the pulse around `peak`: exact for a symmetric band-limited pulse whose
/// square is still band-limited below the sample rate.
fn centroid(samples: &[f32], peak: usize, radius: usize) -> f64 {
    let low = peak.saturating_sub(radius);
    let high = (peak + radius).min(samples.len() - 1);
    let (mut weighted, mut energy) = (0.0, 0.0);
    for (index, &value) in samples.iter().enumerate().take(high + 1).skip(low) {
        let power = f64::from(value) * f64::from(value);
        weighted += index as f64 * power;
        energy += power;
    }
    weighted / energy
}

/// Places one click at input frame `click` and returns (predicted, peak, centroid) device frames.
fn click_position(in_rate: u32, out_rate: u32, start: f64, lead: f64, click: usize) -> [f64; 3] {
    let mut audio = device(out_rate, 2);
    audio.reset(start);
    let frames = 8 * 1_000;
    let mut input = vec![0f32; frames];
    input[click] = 1.0;
    feed(&mut audio, &input, in_rate, 1, start + lead, 1_000);
    audio.finish();
    let total = ((lead + frames as f64 / f64::from(in_rate)) * f64::from(out_rate)) as usize;
    let output = channel(&drain(&audio, total + 2_000), 2, 0);
    let peak = output
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .unwrap()
        .0;
    let predicted = (lead + click as f64 / f64::from(in_rate)) * f64::from(out_rate);
    [predicted, peak as f64, centroid(&output, peak, 96)]
}

#[test]
fn a_click_plays_at_the_device_frame_its_pts_maps_to() {
    // Mid-block, the last frames of a block (emitted with the next block because of the filter
    // lookahead) and the stream tail (emitted only by `finish`).
    for (in_rate, out_rate) in [(44_100, 48_000), (48_000, 44_100), (32_000, 48_000)] {
        for click in [2_500, 2_997, 7_990] {
            let [predicted, peak, centroid] = click_position(in_rate, out_rate, 3.0, 0.0123, click);
            println!(
                "{in_rate} -> {out_rate} click at input {click}: predicted {predicted:.3}, \
                 peak {peak}, centroid {centroid:.4} (offset {:+.4} frames)",
                centroid - predicted
            );
            assert!(
                (peak - predicted.round()).abs() <= 1.0,
                "{in_rate} -> {out_rate}: click {click} at {peak}, pts maps to {predicted}"
            );
            assert!(
                (centroid - predicted).abs() < 0.05,
                "{in_rate} -> {out_rate}: click {click} centroid {centroid}, pts {predicted}"
            );
        }
    }
}

#[test]
fn same_rate_input_is_bit_identical() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    let input = noise(5 * 960 * 2, 7);
    feed(&mut audio, &input, 48_000, 2, 0.0, 960);
    {
        let state = audio.state.lock().unwrap();
        let queued: Vec<u32> = state.samples.iter().map(|x| x.to_bits()).collect();
        let expected: Vec<u32> = input.iter().map(|x| x.to_bits()).collect();
        assert_eq!(queued, expected);
        let starts: Vec<i64> = state.blocks.iter().map(|block| block.0).collect();
        assert_eq!(starts, [0, 960, 1_920, 2_880, 3_840]);
    }
    // Mono at the device rate is copied to every device channel, still bit for bit.
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    let mono = noise(960, 11);
    feed(&mut audio, &mono, 48_000, 1, 0.0, 960);
    audio.finish();
    let output = drain(&audio, 960);
    for (frame, &value) in mono.iter().enumerate() {
        assert_eq!(output[2 * frame].to_bits(), value.to_bits());
        assert_eq!(output[2 * frame + 1].to_bits(), value.to_bits());
    }
}

#[test]
fn seek_flushes_the_converter_history() {
    let loud = sine(44_100, 997.0, 0.9, 4 * 1_024);
    let silence = vec![0f32; 3 * 1_024];
    for shared in [false, true] {
        let mut audio = device(48_000, 2);
        audio.reset(0.0);
        feed(&mut audio, &loud, 44_100, 1, 0.0, 1_024);
        if shared {
            audio.control().reset(5.0);
        } else {
            audio.reset(5.0);
        }
        feed(&mut audio, &silence, 44_100, 1, 5.0, 1_024);
        audio.finish();
        let state = audio.state.lock().unwrap();
        assert!(!state.samples.is_empty());
        assert!(
            state.samples.iter().all(|&x| x == 0.0),
            "stale pre-seek samples leaked after a {} reset",
            if shared { "shared" } else { "direct" }
        );
    }
    // A seek right before end of stream must not flush the pre-seek tail either.
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(&mut audio, &loud, 44_100, 1, 0.0, 1_024);
    audio.reset(9.0);
    audio.finish();
    assert!(audio.state.lock().unwrap().samples.is_empty());
}

#[test]
fn input_rate_change_flushes_the_old_converter() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    let loud = sine(44_100, 997.0, 0.9, 4 * 1_024);
    feed(&mut audio, &loud, 44_100, 1, 0.0, 1_024);
    let boundary = 4_096.0 / 44_100.0;
    feed(&mut audio, &vec![0f32; 3 * 1_000], 32_000, 1, boundary, 1_000);
    audio.finish();
    let state = audio.state.lock().unwrap();
    // Every 44.1 kHz output frame before the boundary, including the filter tail: frames n with
    // n * 44100 / 48000 < 4096, that is ceil(4096 * 48000 / 44100) = 4459.
    let old: usize = state
        .blocks
        .iter()
        .take_while(|block| block.0 < 4_459)
        .map(|block| block.1)
        .sum();
    assert_eq!(old, 4_459);
    let new_start = state.blocks.iter().find(|block| block.0 >= 4_459).unwrap().0;
    assert_eq!(new_start, 4_459, "the 32 kHz segment must continue without a gap");
    let new = state.samples.iter().skip(old * 2);
    assert!(new.len() > 0);
    assert!(new.copied().all(|x| x == 0.0), "44.1 kHz history leaked");
}

/// RMS error of the queued 1 kHz tone against the analytic sine, in dB relative to the tone.
fn sine_error_db(samples: &[f32]) -> f64 {
    let (mut error, mut power) = (0.0, 0.0);
    for (n, &value) in samples.iter().enumerate().skip(4_800).take(samples.len() - 9_600) {
        let reference = 0.5 * (TAU * 1_000.0 * n as f64 / 48_000.0).sin();
        error += (f64::from(value) - reference).powi(2);
        power += reference * reference;
    }
    10.0 * (error / power).log10()
}

#[test]
fn a_1khz_tone_converted_to_48k_matches_the_analytic_sine() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(&mut audio, &sine(44_100, 1_000.0, 0.5, 2 * 44_100), 44_100, 1, 0.0, 1_024);
    audio.finish();
    let player = sine_error_db(&channel(&drain(&audio, 2 * 48_000), 2, 0));
    println!("1 kHz 44.1 -> 48 kHz error against the analytic sine: player {player:.1} dB");
    assert!(player < -110.0, "player conversion error {player:.1} dB");
}

#[test]
fn the_output_callback_does_not_allocate() {
    let mut audio = device(48_000, 2);
    audio.reset(0.0);
    feed(&mut audio, &sine(44_100, 997.0, 0.5, 8 * 1_024), 44_100, 1, 0.0, 1_024);
    let mut state = audio.state.lock().unwrap();
    let mut output = vec![0f32; 480 * 2];
    let ((), bytes) = crate::test_allocation::measure(|| {
        for _ in 0..20 {
            fill(&mut output, &mut state, 48_000, 2, 0.004);
        }
    });
    assert!(state.played >= 9_600);
    assert_eq!(bytes, 0, "the realtime callback allocated {bytes} bytes");
}
