//! Mutation fuzzing of the AMR decoders and the storage demuxer: bit flips, byte overwrites,
//! truncation, insertion, duplicated runs and merged frames applied to short packet sequences
//! (so damage carries through the predictors), plus mutated whole files fed to the demuxer.
//! Every case runs under `catch_unwind`; a panic saves the input to
//! `target/amr-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign; the 600 s campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-amr --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;
use common::*;
use rpv_amr::{AmrDemuxer, Decoder};
use rpv_core::{AudioDecoder, Demuxer, Packet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVAMR01".
const SEED: u64 = 0x5250_5641_4d52_3031;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

const CORPUS: &[&str] = &[
    "nb-switch.amr",
    "nb-loud.amr",
    "nb-lossy.amr",
    "nb-dtx.amr",
    "nb-multi.3gp",
    "wb-switch.awb",
    "wb-loud.awb",
    "wb-lossy.awb",
    "wb-dtx.awb",
    "wb-multi.3gp",
];

fn mutate(data: &mut Vec<u8>, state: &mut u64) -> u64 {
    let mut count = 0;
    for _ in 0..=next(state) % 6 {
        if data.is_empty() {
            break;
        }
        let at = next(state) as usize % data.len();
        match next(state) % 5 {
            0 => data[at] ^= 1 << (next(state) % 8),
            1 => data[at] = next(state) as u8,
            2 => data.truncate(at),
            3 => data.insert(at, next(state) as u8),
            _ => {
                let end = (at + 1 + next(state) as usize % 16).min(data.len());
                let run: Vec<u8> = data[at..end].to_vec();
                data.extend(run);
            }
        }
        count += 1;
    }
    count
}

fn check_frame(samples: &[f32]) {
    assert!(samples.iter().all(|s| s.is_finite()));
}

fn campaign(duration: Duration) {
    let corpus: Vec<Stream> = CORPUS.iter().map(|name| read(&data(name))).collect();
    let files: Vec<Vec<u8>> = CORPUS
        .iter()
        .filter(|name| !name.ends_with(".3gp"))
        .map(|name| std::fs::read(data(name)).unwrap())
        .collect();
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut packets, mut accepted, mut rejected, mut mutations, mut demuxed) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    while start.elapsed() < duration {
        let mut inputs: Vec<Vec<u8>> = Vec::new();
        let demux_case = next(&mut state).is_multiple_of(8);
        let stream = &corpus[next(&mut state) as usize % corpus.len()];
        if demux_case {
            // A mutated file through the demuxer: header, frame sizes and truncation.
            let mut file = files[next(&mut state) as usize % files.len()].clone();
            let keep = 6 + next(&mut state) as usize % 400;
            file.truncate(keep.min(file.len()));
            mutations += mutate(&mut file, &mut state);
            inputs.push(file);
        } else {
            // A run of consecutive packets, each possibly mutated or merged with the next.
            let count = 1 + next(&mut state) as usize % 8;
            let first = next(&mut state) as usize % stream.packets.len();
            for index in first..(first + count).min(stream.packets.len()) {
                let mut data = stream.packets[index].clone();
                if next(&mut state).is_multiple_of(4) && index + 1 < stream.packets.len() {
                    data.extend(&stream.packets[index + 1]);
                }
                if !next(&mut state).is_multiple_of(3) {
                    mutations += mutate(&mut data, &mut state);
                }
                inputs.push(data);
            }
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            let (mut ok, mut bad) = (0, 0);
            let mut packets = inputs.clone();
            let mut info = stream.info.clone();
            if demux_case {
                let Ok(mut demux) = AmrDemuxer::from_bytes(inputs[0].clone()) else {
                    return (0, 0, 1);
                };
                info = demux.streams()[0].clone();
                packets.clear();
                while let Some(packet) = demux.read_packet().unwrap() {
                    packets.push(packet.data);
                }
                let _ = demux.duration();
            }
            let mut decoder = Decoder::new(&info).unwrap();
            for data in packets {
                let packet = Packet {
                    stream: 0,
                    pts: None,
                    dts: None,
                    duration: None,
                    keyframe: true,
                    data,
                };
                match decoder.send(&packet) {
                    Ok(()) => ok += 1,
                    Err(rpv_core::Error::Invalid(_)) => bad += 1,
                    Err(error) => panic!("unexpected {error}"),
                }
                while let Some(out) = decoder.receive().unwrap() {
                    check_frame(&out.samples);
                    assert_eq!(out.samples.len() % decoder.frame_len(), 0);
                }
            }
            (ok, bad, u64::from(demux_case))
        }));
        match result {
            Ok((ok, bad, files)) => {
                accepted += ok;
                rejected += bad;
                packets += ok + bad;
                demuxed += files;
            }
            Err(_) => {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/amr-fuzz-last-input.bin");
                let _ = std::fs::write(path, inputs.concat());
                panic!(
                    "panicked on {:?} (demux case {demux_case}) with {:02x?}",
                    stream.info.codec, inputs
                );
            }
        }
        runs += 1;
    }
    eprintln!(
        "amr mutation campaign: seed {SEED:#x}, {runs} runs ({demuxed} demuxed files), \
         {packets} packets, {mutations} mutations, {accepted} decoded, {rejected} rejected, \
         0 panics, {:.2}s",
        start.elapsed().as_secs_f64()
    );
    assert!(accepted > 0 && rejected > 0 && demuxed > 0);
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
