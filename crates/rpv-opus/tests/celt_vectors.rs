//! Official CELT conformance vectors and the RFC 8251 `opus_compare` metric.
//!
//! The 12 official vectors mix SILK, hybrid and CELT. Only the three pure-CELT vectors are
//! decoded here: 01, 07 and 11. Every packet is checked against the final range recorded in
//! the `.bit` file, every frame against the reference `.dec` output, and the whole file
//! against the quality metric of RFC 8251.
//!
//! ```text
//! nice -n 19 cargo test -j 4 -p rpv-opus --release --test celt_vectors -- --ignored --nocapture
//! ```

use rpv_opus::CeltDecoder;
use rpv_opus::packet::{Mode, parse};
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn vector_dir() -> PathBuf {
    workspace().join("target/ref/testvectors/opus_newvectors")
}

fn decode_vector(name: &str) -> (Vec<f32>, Vec<i16>) {
    let directory = vector_dir();
    let bits = std::fs::read(directory.join(format!("{name}.bit"))).expect(".bit");
    let reference = std::fs::read(directory.join(format!("{name}.dec"))).expect(".dec");
    let mut decoder = CeltDecoder::new(2);
    let mut output = Vec::new();
    let mut at = 0usize;
    let mut packet_index = 0usize;
    while at + 8 <= bits.len() {
        let length = u32::from_be_bytes(bits[at..at + 4].try_into().unwrap()) as usize;
        let expected_range = u32::from_be_bytes(bits[at + 4..at + 8].try_into().unwrap());
        at += 8;
        let payload = &bits[at..at + length];
        at += length;
        let parsed = parse(payload, false).expect("packet");
        assert_eq!(parsed.toc.mode, Mode::Celt, "{name}: not a CELT packet");
        for frame in &parsed.frames {
            match decoder.decode_frame(frame.data, &parsed.toc) {
                Ok(samples) => output.extend(samples),
                Err(error) => panic!("{name}: packet {packet_index}: {error}"),
            }
        }
        assert_eq!(
            decoder.range(),
            expected_range,
            "{name}: packet {packet_index} final range"
        );
        packet_index += 1;
    }
    let reference: Vec<i16> = reference
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect();
    (output, reference)
}

fn sample_error(name: &str, ours: &[f32], reference: &[i16]) -> (f64, f32) {
    assert_eq!(ours.len(), reference.len(), "{name}: sample count");
    let mut energy = 0.0f64;
    let mut noise = 0.0f64;
    let mut peak = 0.0f32;
    for (&sample, &expected) in ours.iter().zip(reference) {
        let target = expected as f32 / 32768.0;
        let difference = (sample - target).abs();
        peak = peak.max(difference);
        noise += f64::from(difference) * f64::from(difference);
        energy += f64::from(target) * f64::from(target);
    }
    ((noise / energy).sqrt(), peak)
}

#[test]
#[ignore = "decodes 8 million samples; run with --release --ignored"]
fn celt_vectors_match_the_reference_and_the_final_range() {
    if !vector_dir().exists() {
        eprintln!("reference vectors are not downloaded; skipping");
        return;
    }
    for name in ["testvector01", "testvector07", "testvector11"] {
        let (ours, reference) = decode_vector(name);
        let (relative, peak) = sample_error(name, &ours, &reference);
        eprintln!(
            "{name}: {} samples, relative RMS {relative:.6}, peak {peak:.6}",
            ours.len()
        );
        assert!(relative < 0.05, "{name}: relative error {relative}");
        assert!(peak < 0.2, "{name}: peak error {peak}");
    }
}

const BANDS: [usize; 22] = [
    0, 2, 4, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 40, 48, 56, 68, 80, 96, 120, 156, 200,
];
const NBANDS: usize = 21;
const NFREQS: usize = 240;
const WINDOW: usize = 480;
const STEP: usize = 120;

fn band_energy(output: Option<&mut [f32]>, spectrum: &mut [f32], input: &[f32], frames: usize) {
    let channels = 2;
    let mut window = vec![0.0f32; WINDOW];
    let mut cosine = vec![0.0f32; WINDOW];
    let mut sine = vec![0.0f32; WINDOW];
    for index in 0..WINDOW {
        let angle = 2.0 * std::f64::consts::PI / (WINDOW - 1) as f64 * index as f64;
        window[index] = (0.5 - 0.5 * angle.cos()) as f32;
        let angle = 2.0 * std::f64::consts::PI / WINDOW as f64 * index as f64;
        cosine[index] = angle.cos() as f32;
        sine[index] = angle.sin() as f32;
    }
    let mut output = output;
    for frame in 0..frames {
        for channel in 0..channels {
            let mut samples = vec![0.0f32; WINDOW];
            for index in 0..WINDOW {
                samples[index] = window[index] * input[(frame * STEP + index) * channels + channel];
            }
            let mut frequency = 0usize;
            for band in 0..NBANDS {
                let mut power = [0.0f32; 2];
                while frequency < BANDS[band + 1] {
                    let mut real = 0.0f32;
                    let mut imaginary = 0.0f32;
                    let mut twiddle = 0usize;
                    for sample in &samples {
                        real += cosine[twiddle] * sample;
                        imaginary -= sine[twiddle] * sample;
                        twiddle += frequency;
                        if twiddle >= WINDOW {
                            twiddle -= WINDOW;
                        }
                    }
                    let value = real * real + imaginary * imaginary + 100_000.0;
                    spectrum[(frame * NFREQS + frequency) * channels + channel] = value;
                    power[channel] += value;
                    frequency += 1;
                }
                if let Some(output) = output.as_deref_mut() {
                    output[(frame * NBANDS + band) * channels + channel] =
                        power[channel] / (BANDS[band + 1] - BANDS[band]) as f32;
                }
            }
        }
    }
}

/// The RFC 8251 quality metric (`opus_compare`), in decibels above the failure threshold.
fn opus_compare(ours: &[f32], reference: &[i16]) -> f64 {
    let channels = 2;
    let length = reference.len() / channels;
    assert_eq!(ours.len() / channels, length);
    let x: Vec<f32> = reference.iter().map(|&value| f32::from(value)).collect();
    let y: Vec<f32> = ours.iter().map(|value| value * 32768.0).collect();
    let frames = (length - WINDOW + STEP) / STEP;
    assert!(frames > 0);
    let mut xb = vec![0.0f32; frames * NBANDS * channels];
    let mut x_spectrum = vec![0.0f32; frames * NFREQS * channels];
    let mut y_spectrum = vec![0.0f32; frames * NFREQS * channels];
    band_energy(Some(&mut xb), &mut x_spectrum, &x, frames);
    band_energy(None, &mut y_spectrum, &y, frames);

    for frame in 0..frames {
        for band in 1..NBANDS {
            for channel in 0..channels {
                let previous = xb[(frame * NBANDS + band - 1) * channels + channel];
                xb[(frame * NBANDS + band) * channels + channel] += 0.1 * previous;
            }
        }
        for band in (0..NBANDS - 1).rev() {
            for channel in 0..channels {
                let next = xb[(frame * NBANDS + band + 1) * channels + channel];
                xb[(frame * NBANDS + band) * channels + channel] += 0.03 * next;
            }
        }
        if frame > 0 {
            for band in 0..NBANDS {
                for channel in 0..channels {
                    let previous = xb[((frame - 1) * NBANDS + band) * channels + channel];
                    xb[(frame * NBANDS + band) * channels + channel] += 0.5 * previous;
                }
            }
        }
        for band in 0..NBANDS {
            let left = xb[(frame * NBANDS + band) * channels];
            let right = xb[(frame * NBANDS + band) * channels + 1];
            xb[(frame * NBANDS + band) * channels] += 0.01 * right;
            xb[(frame * NBANDS + band) * channels + 1] += 0.01 * left;
        }
        for band in 0..NBANDS {
            for frequency in BANDS[band]..BANDS[band + 1] {
                for channel in 0..channels {
                    let mask = 0.1 * xb[(frame * NBANDS + band) * channels + channel];
                    x_spectrum[(frame * NFREQS + frequency) * channels + channel] += mask;
                    y_spectrum[(frame * NFREQS + frequency) * channels + channel] += mask;
                }
            }
        }
    }

    for band in 0..NBANDS {
        for frequency in BANDS[band]..BANDS[band + 1] {
            for channel in 0..channels {
                let mut previous_x = x_spectrum[frequency * channels + channel];
                let mut previous_y = y_spectrum[frequency * channels + channel];
                for frame in 1..frames {
                    let index = (frame * NFREQS + frequency) * channels + channel;
                    let current_x = x_spectrum[index];
                    let current_y = y_spectrum[index];
                    x_spectrum[index] += previous_x;
                    y_spectrum[index] += previous_y;
                    previous_x = current_x;
                    previous_y = current_y;
                }
            }
        }
    }

    let mut error = 0.0f64;
    for frame in 0..frames {
        let mut frame_error = 0.0f64;
        for band in 0..NBANDS {
            let mut band_error = 0.0f64;
            for frequency in BANDS[band]..BANDS[band + 1] {
                for channel in 0..channels {
                    let reference_power =
                        x_spectrum[(frame * NFREQS + frequency) * channels + channel];
                    let ours_power = y_spectrum[(frame * NFREQS + frequency) * channels + channel];
                    let ratio = (ours_power / reference_power) as f64;
                    let mut value = ratio - ratio.ln() - 1.0;
                    if (79..=81).contains(&frequency) {
                        value *= 0.1;
                    }
                    if frequency == 80 {
                        value *= 0.1;
                    }
                    band_error += value;
                }
            }
            band_error /= ((BANDS[band + 1] - BANDS[band]) * channels) as f64;
            frame_error += band_error * band_error;
        }
        frame_error /= NBANDS as f64;
        frame_error *= frame_error;
        error += frame_error * frame_error;
    }
    let error = (error / frames as f64).powf(1.0 / 16.0);
    100.0 * (1.0 - 0.5 * (1.0 + error).ln() / 1.13f64.ln())
}

#[test]
#[ignore = "heavy spectral metric; run with --release --ignored"]
fn celt_vectors_pass_opus_compare() {
    if !vector_dir().exists() {
        eprintln!("reference vectors are not downloaded; skipping");
        return;
    }
    for name in ["testvector01", "testvector07", "testvector11"] {
        let (ours, reference) = decode_vector(name);
        let quality = opus_compare(&ours, &reference);
        eprintln!("{name}: opus_compare {quality:.1} %");
        assert!(quality > 0.0, "{name}: opus_compare failed ({quality:.1})");
    }
}
