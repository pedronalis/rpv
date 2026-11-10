//! Mutation fuzzing of the ADPCM decoders: bit flips, byte overwrites, truncation, insertion,
//! multi-block splicing and random block alignments. Every case runs under `catch_unwind`; a
//! panic saves the input to `target/adpcm-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign; the 600 s campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-adpcm --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;
use common::*;
use rpv_adpcm::Decoder;
use rpv_core::{AudioDecoder, Packet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVADPM1".
const SEED: u64 = 0x5250_5641_4450_4d31;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn campaign(duration: Duration) {
    let corpus: Vec<Wav> = FIXTURES
        .iter()
        .map(|name| parse_wav(&std::fs::read(data(&format!("{name}.wav"))).unwrap()))
        .collect();
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut accepted, mut rejected, mut mutations) = (0u64, 0u64, 0u64, 0u64);
    let mut per_format = [0u64; 2];
    while start.elapsed() < duration {
        let wav = &corpus[next(&mut state) as usize % corpus.len()];
        let align = wav.block_align as usize;
        // Mostly the real block size; sometimes a wrong one, which the container could lie about.
        let block_align = if next(&mut state).is_multiple_of(8) {
            (next(&mut state) % 600) as u32
        } else {
            wav.block_align
        };
        let blocks = (wav.data.len() / align).max(1);
        let first = next(&mut state) as usize % blocks * align;
        let span = align * (1 + next(&mut state) as usize % 3);
        let mut data = wav.data[first..(first + span).min(wav.data.len())].to_vec();
        for _ in 0..=next(&mut state) % 8 {
            let at = next(&mut state) as usize % data.len();
            match next(&mut state) % 5 {
                0 => data[at] ^= 1 << (next(&mut state) % 8),
                1 => data[at] = next(&mut state) as u8,
                2 => data.truncate(at.max(1)),
                3 => data.insert(at, next(&mut state) as u8),
                _ => {
                    let end = (at + 1 + next(&mut state) as usize % 16).min(data.len());
                    let run: Vec<u8> = data[at..end].to_vec();
                    data.extend(run);
                }
            }
            mutations += 1;
        }
        let mut info = stream(wav);
        if next(&mut state).is_multiple_of(16) {
            info.channels = 1 + (next(&mut state) % 3) as u16;
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            let Ok(mut decoder) = Decoder::new(&info, block_align) else {
                return None;
            };
            let packet = Packet {
                stream: 0,
                pts: None,
                dts: None,
                duration: None,
                keyframe: true,
                data: data.clone(),
            };
            Some(match decoder.send(&packet) {
                Ok(()) => {
                    let frame = decoder.receive().unwrap().unwrap();
                    assert!(frame.samples.iter().all(|s| (-1.0..1.0).contains(s)));
                    assert_eq!(frame.samples.len() % frame.channels as usize, 0);
                    true
                }
                Err(_) => false,
            })
        }));
        match result {
            Ok(Some(true)) => accepted += 1,
            Ok(_) => rejected += 1,
            Err(_) => {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/adpcm-fuzz-last-input.bin");
                let _ = std::fs::write(path, &data);
                panic!("decoder panicked on {data:02x?}");
            }
        }
        per_format[(wav.codec == "adpcm_ms") as usize] += 1;
        runs += 1;
    }
    eprintln!(
        "adpcm mutation campaign: seed {SEED:#x}, {runs} runs ({} IMA, {} MS), {mutations} \
         mutations, {accepted} decoded, {rejected} rejected, 0 panics, {:.2}s",
        per_format[0],
        per_format[1],
        start.elapsed().as_secs_f64()
    );
    assert!(accepted > 0 && rejected > 0);
}

#[test]
fn mutation_smoke_never_panics() {
    campaign(Duration::from_secs(2));
}

#[test]
#[ignore = "600 second mutation campaign; set RPV_FUZZ_SECS"]
fn mutation_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    campaign(Duration::from_secs(seconds));
}
