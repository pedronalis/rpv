//! Mutation fuzzing of the `.dsf` and `.dff` demuxers and the DSD decoder: bit flips, byte
//! overwrites, truncation, insertion, duplicated runs and rewritten header fields (chunk
//! sizes, channel type and count, rates, bit order, block size, sample count, property
//! chunks), each whole file demuxed and decoded to its end. Every case runs under
//! `catch_unwind`; a panic saves the input to `target/dsd-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign; the 600 s campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-dsd --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;
use common::*;
use rpv_core::{AudioDecoder, Packet};
use rpv_dsd::Decoder;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVDSDM1".
const SEED: u64 = 0x5250_5644_5344_4d31;
/// Every DSD byte sums to at most the absolute sum of the 96 taps (about 1.1).
const BOUND: f32 = 1.2;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Offsets of the header fields worth rewriting in `name`'s layout.
fn fields(name: &str, data: &[u8]) -> Vec<usize> {
    if name.ends_with(".dsf") {
        return vec![4, 12, 20, 32, 40, 44, 48, 52, 56, 60, 64, 68, 72, 84];
    }
    // Every chunk and property size, plus the first payload word of each.
    let mut out = vec![4];
    let mut at = 16;
    while at + 12 <= data.len() {
        out.extend([at + 4, at + 8, at + 12]);
        let size = u64::from_be_bytes(data[at + 4..at + 12].try_into().unwrap());
        if &data[at..at + 4] == b"PROP" {
            let mut sub = at + 16;
            while sub + 12 <= data.len() && sub < at + 12 + size as usize {
                out.extend([sub + 4, sub + 8, sub + 12]);
                let s = u64::from_be_bytes(data[sub + 4..sub + 12].try_into().unwrap());
                sub = sub
                    .saturating_add(12)
                    .saturating_add(s as usize + (s as usize & 1));
            }
        }
        at = at
            .saturating_add(12)
            .saturating_add(size as usize + (size as usize & 1));
    }
    out
}

fn mutate(state: &mut u64, name: &str, data: &mut Vec<u8>) -> u64 {
    let fields = fields(name, data);
    let mut count = 0;
    for _ in 0..=next(state) % 5 {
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
                data.splice(at..at, run);
            }
            _ => {
                let field = fields[next(state) as usize % fields.len()];
                let width = if next(state).is_multiple_of(2) { 4 } else { 8 };
                if field + width <= data.len() {
                    let old = data[field..field + width].to_vec();
                    let value: Vec<u8> = match next(state) % 4 {
                        0 => next(state).to_le_bytes()[..width].to_vec(),
                        1 => (next(state) % 9000).to_le_bytes()[..width].to_vec(),
                        2 => (next(state) % 9000).to_be_bytes()[8 - width..].to_vec(),
                        _ => {
                            let mut v = old;
                            v[next(state) as usize % width] ^= 1 << (next(state) % 8);
                            v
                        }
                    };
                    data[field..field + width].copy_from_slice(&value);
                }
            }
        }
        count += 1;
    }
    count
}

/// Demuxes and decodes `data` to its end; whether any audio came out.
fn run(name: &str, data: Vec<u8>, split: usize) -> bool {
    let Ok(mut demux) = demux_bytes(name, data) else {
        return false;
    };
    let info = demux.streams()[0].clone();
    assert!(info.channels > 0 && info.sample_rate > 0);
    let Ok(mut decoder) = Decoder::new(&info) else {
        return false;
    };
    let mut any = false;
    let mut packets = 0;
    while let Ok(Some(packet)) = demux.read_packet() {
        packets += 1;
        assert!(packets < 100_000, "demuxer does not end");
        // Split some packets to exercise the filter across packet edges.
        let cut = split.min(packet.data.len());
        for part in [&packet.data[..cut], &packet.data[cut..]] {
            let piece = Packet {
                data: part.to_vec(),
                ..packet.clone()
            };
            decoder.send(&piece).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                assert_eq!(frame.channels, info.channels);
                assert_eq!(frame.samples.len() % usize::from(frame.channels), 0);
                assert!(frame.samples.iter().all(|s| s.abs() <= BOUND));
                any = true;
            }
        }
    }
    any
}

fn campaign(duration: Duration) {
    let corpus: Vec<(String, Vec<u8>)> = fixtures()
        .into_iter()
        .map(|(name, ..)| name)
        .chain(["dst.dff".to_owned()])
        .map(|name| {
            let bytes = std::fs::read(data(&name)).unwrap();
            (name, bytes)
        })
        .collect();
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut accepted, mut rejected, mut mutations) = (0u64, 0u64, 0u64, 0u64);
    while start.elapsed() < duration {
        let (name, file) = &corpus[next(&mut state) as usize % corpus.len()];
        let mut data = file.clone();
        mutations += mutate(&mut state, name, &mut data);
        let split = next(&mut state) as usize % 20_000;
        let input = data.clone();
        match catch_unwind(AssertUnwindSafe(|| run(name, input, split))) {
            Ok(true) => accepted += 1,
            Ok(false) => rejected += 1,
            Err(_) => {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/dsd-fuzz-last-input.bin");
                let _ = std::fs::write(path, &data);
                panic!("{name}: panicked on {} bytes", data.len());
            }
        }
        runs += 1;
    }
    eprintln!(
        "dsd mutation campaign: seed {SEED:#x}, {runs} runs, {mutations} mutations, \
         {accepted} decoded, {rejected} rejected, 0 panics, {:.2}s",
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
