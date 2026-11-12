//! Mutation fuzzing of the TTA decoder: bit flips, byte overwrites, truncation, insertion,
//! duplicated runs, CRC resealing (so damage reaches the entropy decoder and the filter) and
//! corrupted `TTA1` headers. Every case runs under `catch_unwind`; a panic saves the input to
//! `target/tta-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign; the 600 s campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-tta --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet};
use rpv_tta::Decoder;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVTTA01".
const SEED: u64 = 0x5250_5654_5441_3031;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn reseal(mut frame: Vec<u8>) -> Vec<u8> {
    let at = frame.len() - 4;
    let crc = crc32(&frame[..at]);
    frame[at..].copy_from_slice(&crc.to_le_bytes());
    frame
}

fn campaign(duration: Duration) {
    let corpus: Vec<Tta> = FIXTURES
        .iter()
        .map(|name| parse(&std::fs::read(data(&format!("{name}.tta"))).unwrap()))
        .collect();
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut accepted, mut rejected, mut mutations, mut bad_headers) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    while start.elapsed() < duration {
        let tta = &corpus[next(&mut state) as usize % corpus.len()];
        let frame = &tta.frames[next(&mut state) as usize % tta.frames.len()];
        let mut data = frame.clone();
        let mut info = tta.info.clone();
        if next(&mut state).is_multiple_of(10) {
            let at = next(&mut state) as usize % info.extradata.len();
            info.extradata[at] = next(&mut state) as u8;
            bad_headers += 1;
        }
        for _ in 0..=next(&mut state) % 6 {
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
        if !next(&mut state).is_multiple_of(4) && data.len() >= 4 {
            data = reseal(data);
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            let Ok(mut decoder) = Decoder::new(&info) else {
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
                    let out = decoder.receive().unwrap().unwrap();
                    assert!(out.samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
                    assert_eq!(out.samples.len() % out.channels as usize, 0);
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
                    .join("../../target/tta-fuzz-last-input.bin");
                let _ = std::fs::write(path, &data);
                panic!(
                    "decoder panicked on {data:02x?} with header {:02x?}",
                    info.extradata
                );
            }
        }
        runs += 1;
    }
    eprintln!(
        "tta mutation campaign: seed {SEED:#x}, {runs} runs, {mutations} mutations, \
         {bad_headers} corrupted headers, {accepted} decoded, {rejected} rejected, 0 panics, {:.2}s",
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
