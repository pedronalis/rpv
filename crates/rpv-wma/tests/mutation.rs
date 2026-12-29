//! Mutation fuzzing of the WMA decoder: bit flips, byte overwrites, truncation, insertion and
//! duplicated runs applied to short packet sequences (so the bit reservoir carries damage
//! across superframes), plus corrupted extradata flags and container parameters. Every case
//! runs under `catch_unwind`; a panic saves the input to `target/wma-fuzz-last-input.bin`
//! and fails.
//!
//! The normal suite runs a two-second smoke campaign; the 600 s campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-wma --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;
#[path = "common/synth.rs"]
mod synth;
use common::*;
use rpv_core::{AudioDecoder, Packet};
use rpv_wma::Decoder;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVWMA01".
const SEED: u64 = 0x5250_5657_4d41_3031;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn corpus() -> Vec<Stream> {
    let mut out: Vec<Stream> = [
        "v2-44k-stereo-32k",
        "v2-44k-stereo-128k",
        "v2-16k-mono-24k",
        "v2-8k-mono-24k",
        "v1-44k-stereo-64k",
        "v1-22k-mono-32k",
    ]
    .iter()
    .map(|name| read_asf(&data(&format!("{name}.wma"))))
    .collect();
    for config in synth::CONFIGS {
        let (info, coding, packets) =
            synth::read_wav(&std::fs::read(data(&format!("synth-{}.wav", config.name))).unwrap());
        out.push(Stream {
            info,
            coding,
            packets,
        });
    }
    out
}

fn campaign(duration: Duration) {
    let corpus = corpus();
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut packets, mut accepted, mut rejected, mut mutations, mut bad_headers) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    while start.elapsed() < duration {
        let stream = &corpus[next(&mut state) as usize % corpus.len()];
        let mut info = stream.info.clone();
        let mut coding = stream.coding;
        if next(&mut state).is_multiple_of(10) {
            match next(&mut state) % 4 {
                0 if !info.extradata.is_empty() => {
                    let at = next(&mut state) as usize % info.extradata.len();
                    info.extradata[at] = next(&mut state) as u8;
                }
                1 => coding.bit_rate = next(&mut state) % 400_000,
                2 => coding.block_align = (next(&mut state) % 4096) as u32,
                _ => {
                    info.sample_rate = [8000, 11025, 16000, 22050, 32000, 44100, 48000, 50000]
                        [next(&mut state) as usize % 8]
                }
            }
            bad_headers += 1;
        }
        // A run of consecutive packets, each possibly mutated.
        let count = 1 + next(&mut state) as usize % 6;
        let first = next(&mut state) as usize % stream.packets.len();
        let mut inputs: Vec<Vec<u8>> = Vec::new();
        for packet in &stream.packets[first..(first + count).min(stream.packets.len())] {
            let mut data = packet.clone();
            if !next(&mut state).is_multiple_of(3) {
                for _ in 0..=next(&mut state) % 6 {
                    if data.is_empty() {
                        break;
                    }
                    let at = next(&mut state) as usize % data.len();
                    match next(&mut state) % 5 {
                        0 => data[at] ^= 1 << (next(&mut state) % 8),
                        1 => data[at] = next(&mut state) as u8,
                        2 => data.truncate(at),
                        3 => data.insert(at, next(&mut state) as u8),
                        _ => {
                            let end = (at + 1 + next(&mut state) as usize % 16).min(data.len());
                            let run: Vec<u8> = data[at..end].to_vec();
                            data.extend(run);
                        }
                    }
                    mutations += 1;
                }
            }
            inputs.push(data);
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            let Ok(mut decoder) = Decoder::new(&info, coding) else {
                return (0, 0);
            };
            let (mut ok, mut bad) = (0, 0);
            for data in &inputs {
                let packet = Packet {
                    stream: 0,
                    pts: None,
                    dts: None,
                    duration: None,
                    keyframe: true,
                    data: data.clone(),
                };
                match decoder.send(&packet) {
                    Ok(()) => {
                        while let Some(out) = decoder.receive().unwrap() {
                            assert!(out.samples.iter().all(|s| s.is_finite()));
                            assert_eq!(out.samples.len() % usize::from(out.channels), 0);
                        }
                        ok += 1;
                    }
                    Err(_) => bad += 1,
                }
            }
            decoder.finish();
            while let Some(out) = decoder.receive().unwrap() {
                assert!(out.samples.iter().all(|s| s.is_finite()));
            }
            (ok, bad)
        }));
        match result {
            Ok((ok, bad)) => {
                accepted += ok;
                rejected += bad;
                packets += ok + bad;
            }
            Err(_) => {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/wma-fuzz-last-input.bin");
                let _ = std::fs::write(path, inputs.concat());
                panic!(
                    "decoder panicked on {:02x?} with {:?} {coding:?} extradata {:02x?}",
                    inputs, info.codec, info.extradata
                );
            }
        }
        runs += 1;
    }
    eprintln!(
        "wma mutation campaign: seed {SEED:#x}, {runs} runs, {packets} packets, {mutations} \
         mutations, {bad_headers} corrupted headers, {accepted} decoded, {rejected} rejected, \
         0 panics, {:.2}s",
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
