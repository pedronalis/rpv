//! Mutation fuzzing of the Speex decoder and its Ogg path: bit flips, byte overwrites,
//! truncation, insertion, duplicated runs and merged packets applied to short packet
//! sequences (so damage carries through the predictors and the enhancer's history), plus
//! mutated headers and mutated whole Ogg files fed to the demuxer. Every case runs under
//! `catch_unwind`; a panic saves the input to `target/speex-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign; a longer one is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=180 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-speex --test mutation mutation_campaign -- --ignored --nocapture
//! ```

mod common;
use common::*;
use rpv_core::{AudioDecoder, Demuxer, Packet, StreamKind};
use rpv_speex::Decoder;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVSPX01".
const SEED: u64 = 0x5250_5653_5058_3031;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

const CORPUS: &[&str] = &[
    "nb-q0.spx",
    "nb-q1.spx",
    "nb-q10.spx",
    "nb-vbr.spx",
    "nb-dtx.spx",
    "nb-fpp4.spx",
    "nb-stereo-fpp2.spx",
    "wb-q2.spx",
    "wb-q10.spx",
    "wb-vbr.spx",
    "wb-dtx.spx",
    "wb-stereo.spx",
    "uwb-q0.spx",
    "uwb-vbr.spx",
    "uwb-dtx.spx",
    "uwb-stereo.spx",
    "wb.flv",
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

fn campaign(duration: Duration) {
    let corpus: Vec<Stream> = CORPUS.iter().map(|name| read(&data(name))).collect();
    let files: Vec<Vec<u8>> = CORPUS
        .iter()
        .filter(|name| name.ends_with(".spx"))
        .map(|name| std::fs::read(data(name)).unwrap())
        .collect();
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut packets, mut accepted, mut rejected, mut mutations, mut demuxed) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    while start.elapsed() < duration {
        let mut inputs: Vec<Vec<u8>> = Vec::new();
        let case = next(&mut state) % 16;
        let stream = &corpus[next(&mut state) as usize % corpus.len()];
        let mut info = stream.info.clone();
        if case == 0 {
            // A mutated file through the Ogg demuxer: pages, headers and truncation.
            let mut file = files[next(&mut state) as usize % files.len()].clone();
            let keep = 28 + next(&mut state) as usize % 1200;
            file.truncate(keep.min(file.len()));
            mutations += mutate(&mut file, &mut state);
            inputs.push(file);
        } else {
            if case == 1 && !info.extradata.is_empty() {
                // A mutated Speex header: mode, channels, frame size, frames per packet.
                let at = 36 + next(&mut state) as usize % 36;
                info.extradata[at] = next(&mut state) as u8;
                mutations += 1;
            }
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
            if case == 0 {
                let Ok(mut demux) = rpv_ogg::OggDemuxer::from_bytes(inputs[0].clone()) else {
                    return (0, 0, 1);
                };
                let Some(found) = demux
                    .streams()
                    .iter()
                    .find(|s| s.kind == StreamKind::Audio)
                    .cloned()
                else {
                    return (0, 0, 1);
                };
                info = found;
                packets.clear();
                while let Ok(Some(packet)) = demux.read_packet() {
                    packets.push(packet.data);
                }
                let _ = demux.duration();
            }
            let Ok(mut decoder) = Decoder::new(&info) else {
                return (0, 1, u64::from(case == 0));
            };
            let channels = usize::from(decoder.channels());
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
                    assert!(out.samples.iter().all(|s| s.is_finite()));
                    assert_eq!(out.samples.len() % (decoder.frame_len() * channels), 0);
                }
            }
            (ok, bad, u64::from(case == 0))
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
                    .join("../../target/speex-fuzz-last-input.bin");
                let _ = std::fs::write(path, inputs.concat());
                panic!("panicked (case {case}) with {:02x?}", inputs);
            }
        }
        runs += 1;
    }
    eprintln!(
        "speex mutation campaign: seed {SEED:#x}, {runs} runs ({demuxed} demuxed files), \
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
#[ignore = "long mutation campaign; set RPV_FUZZ_SECS"]
fn mutation_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(180);
    campaign(Duration::from_secs(seconds));
}
