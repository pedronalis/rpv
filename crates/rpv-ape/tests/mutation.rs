//! Mutation fuzzing of the Monkey's Audio decoder and `.ape` demuxer on files of versions
//! 3.80 to 3.99: bit flips, byte overwrites, truncation, insertion, duplicated runs,
//! rewritten block counts, offsets and frame headers, and whole-file damage fed through the
//! demuxer (descriptor, header and seek table included). Every case runs under `catch_unwind`; a panic saves the input to
//! `target/ape-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign; the 600 s campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 [RPV_FUZZ_ONLY=old/] python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-ape --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;
use common::*;
use rpv_ape::{ApeDemuxer, Decoder};
use rpv_core::{AudioDecoder, Demuxer, Packet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVAPEM1".
const SEED: u64 = 0x5250_5641_5045_4d31;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn mutate(state: &mut u64, data: &mut Vec<u8>, whole_file: bool) -> u64 {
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
            5 if data.len() >= 16 => {
                // Packet: block count, offset or frame CRC/flags; file: descriptor and
                // header fields, the frame count and the first seek table entries.
                let fields: &[usize] = if whole_file {
                    &[4, 8, 12, 16, 52, 56, 60, 64, 68, 72, 76, 80]
                } else {
                    &[0, 4, 8, 12]
                };
                let field = fields[next(state) as usize % fields.len()];
                if field + 4 <= data.len() {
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
            }
            _ => {
                // The range coder's first bytes set its state for the whole frame.
                let at = 8 + next(state) as usize % 32;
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
    // The 3.99 fixtures and the cuts of versions 3.80 to 3.97; RPV_FUZZ_ONLY keeps the
    // names starting with it ("old/" for the old versions alone).
    let old = std::fs::read_to_string(data("old/expected.sha256")).unwrap();
    let only = std::env::var("RPV_FUZZ_ONLY").unwrap_or_default();
    let names = fixtures()
        .into_iter()
        .map(|(name, _, _)| name)
        .chain(
            old.lines()
                .map(|line| format!("old/{}", line.split(' ').next().unwrap())),
        )
        .filter(|name| name.starts_with(&only));
    let corpus: Vec<(Ape, Vec<u8>)> = names
        .map(|name| {
            (
                load(&name),
                std::fs::read(data(&format!("{name}.ape"))).unwrap(),
            )
        })
        .collect();
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut accepted, mut rejected, mut mutations, mut files) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    // A loaded host can finish the time box before both outcomes appear; extend it, bounded.
    while start.elapsed() < duration
        || ((accepted == 0 || rejected == 0) && start.elapsed() < duration * 10)
    {
        let (ape, file) = &corpus[next(&mut state) as usize % corpus.len()];
        let whole_file = next(&mut state).is_multiple_of(16);
        let mut data = if whole_file {
            files += 1;
            file.clone()
        } else {
            ape.packets[next(&mut state) as usize % ape.packets.len()].clone()
        };
        mutations += mutate(&mut state, &mut data, whole_file);
        let lenient = next(&mut state).is_multiple_of(4);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let check = |decoder: &mut Decoder, packet: Vec<u8>| {
                if lenient {
                    let (samples, result) = decoder.decode_packet_lenient(&packet);
                    assert_eq!(samples.len() % decoder.channels(), 0);
                    return result.is_ok();
                }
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
                        assert!(out.samples.iter().all(|s| s.abs() <= 1.0));
                        true
                    }
                    Err(_) => false,
                }
            };
            if whole_file {
                let Ok(mut demux) = ApeDemuxer::from_bytes(data.clone()) else {
                    return false;
                };
                let info = demux.streams()[0].clone();
                let Ok(mut decoder) = Decoder::new(&info, demux.bits_per_sample()) else {
                    return false;
                };
                let mut any = false;
                while let Ok(Some(packet)) = demux.read_packet() {
                    any |= check(&mut decoder, packet.data);
                }
                any
            } else {
                check(&mut ape.decoder(), data.clone())
            }
        }));
        match result {
            Ok(true) => accepted += 1,
            Ok(false) => rejected += 1,
            Err(_) => {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/ape-fuzz-last-input.bin");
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
        "ape mutation campaign: seed {SEED:#x}, {runs} runs ({files} whole files), \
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
