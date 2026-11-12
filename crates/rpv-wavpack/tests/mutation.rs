//! Mutation fuzzing of the WavPack decoder and `.wv` demuxer: bit flips, byte overwrites,
//! truncation, insertion, duplicated runs, rewritten block header fields (sizes, sample
//! counts, flags) and whole-file damage fed through the demuxer. Every case runs under
//! `catch_unwind`; a panic saves the input to `target/wavpack-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign; the 600 s campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-wavpack --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;
use common::*;
use rpv_core::{AudioDecoder, Demuxer, Packet};
use rpv_wavpack::{Decoder, WvDemuxer};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVWVPK1".
const SEED: u64 = 0x5250_5657_5650_4b31;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn mutate(state: &mut u64, data: &mut Vec<u8>) -> u64 {
    let mut count = 0;
    for _ in 0..=next(state) % 6 {
        if data.is_empty() {
            data.push(next(state) as u8);
        }
        let at = next(state) as usize % data.len();
        match next(state) % 7 {
            0 => data[at] ^= 1 << (next(state) % 8),
            1 => data[at] = next(state) as u8,
            2 => data.truncate(at.max(1)),
            3 => data.insert(at, next(state) as u8),
            4 => {
                let end = (at + 1 + next(state) as usize % 16).min(data.len());
                let run: Vec<u8> = data[at..end].to_vec();
                data.extend(run);
            }
            5 if data.len() >= 32 => {
                // Header fields: size, sample count or flags of the first block.
                let field = [4usize, 20, 24][next(state) as usize % 3];
                let value = match next(state) % 3 {
                    0 => next(state) as u32,
                    1 => next(state) as u32 % 4096,
                    _ => {
                        u32::from_le_bytes(data[field..field + 4].try_into().unwrap())
                            ^ (1 << (next(state) % 32))
                    }
                };
                data[field..field + 4].copy_from_slice(&value.to_le_bytes());
            }
            _ => {
                // Metadata ids and sizes sit right after the 32 byte header.
                let at = 32 + next(state) as usize % 48;
                if at < data.len() {
                    data[at] = next(state) as u8;
                }
            }
        }
        count += 1;
    }
    count
}

fn campaign(duration: Duration) {
    let corpus: Vec<(Wv, Vec<u8>)> = FIXTURES
        .iter()
        .map(|(name, _)| *name)
        .chain(DSD_FIXTURES.iter().copied())
        .map(|name| {
            (
                load(name),
                std::fs::read(data(&format!("{name}.wv"))).unwrap(),
            )
        })
        .collect();
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut accepted, mut rejected, mut mutations, mut files) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    while start.elapsed() < duration {
        let (wv, file) = &corpus[next(&mut state) as usize % corpus.len()];
        let whole_file = next(&mut state).is_multiple_of(16);
        let mut data = if whole_file {
            files += 1;
            file.clone()
        } else {
            wv.packets[next(&mut state) as usize % wv.packets.len()].clone()
        };
        mutations += mutate(&mut state, &mut data);
        let info = wv.info.clone();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = Decoder::new(&info).unwrap();
            let check = |decoder: &mut Decoder, packet: Vec<u8>| {
                let packet = Packet {
                    stream: 0,
                    pts: None,
                    dts: None,
                    duration: None,
                    keyframe: true,
                    data: packet,
                };
                match decoder.send(&packet) {
                    Ok(()) => {
                        let out = decoder.receive().unwrap().unwrap();
                        assert!(out.channels > 0);
                        assert_eq!(out.samples.len() % usize::from(out.channels), 0);
                        true
                    }
                    Err(_) => false,
                }
            };
            if whole_file {
                let Ok(mut demux) = WvDemuxer::from_bytes(data.clone()) else {
                    return false;
                };
                let mut any = false;
                while let Ok(Some(packet)) = demux.read_packet() {
                    any |= check(&mut decoder, packet.data);
                }
                any
            } else {
                check(&mut decoder, data.clone())
            }
        }));
        match result {
            Ok(true) => accepted += 1,
            Ok(false) => rejected += 1,
            Err(_) => {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/wavpack-fuzz-last-input.bin");
                let _ = std::fs::write(path, &data);
                panic!(
                    "decoder panicked on {} bytes (whole file: {whole_file})",
                    data.len()
                );
            }
        }
        runs += 1;
    }
    eprintln!(
        "wavpack mutation campaign: seed {SEED:#x}, {runs} runs ({files} whole files), \
         {mutations} mutations, {accepted} decoded, {rejected} rejected, 0 panics, {:.2}s",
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
