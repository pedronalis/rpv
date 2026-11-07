//! Deterministic mutation campaign for the ALAC decoder.
//!
//! The corpus is taken from the real MP4/Matroska fixtures (16, 20, 24 and 32 bit, stereo,
//! 5.1 and 7.1) through the demuxers. Mutations flip bytes, overwrite runs, truncate, insert and
//! duplicate. Every decode runs under `catch_unwind`; a panic saves the exact input to
//! `target/alac-fuzz-last-input.bin` before failing.
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-alac --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

use rpv_alac::{Decoder, StreamInfo};
use rpv_core::{Codec, Demuxer, Rational};
use rpv_mkv::MkvDemuxer;
use rpv_mp4::Mp4Demuxer;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    time::{Duration, Instant},
};

/// "RPVALAC1", registered here and in the final report.
const SEED: u64 = 0x5250_5641_4c41_4331;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

struct Corpus {
    info: StreamInfo,
    rate: u32,
    frames: Vec<Vec<u8>>,
}

fn load(path: &Path, corpus: &mut Vec<Corpus>, max_frames: usize) {
    let demux: Box<dyn Demuxer> = if path
        .extension()
        .is_some_and(|extension| extension == "mka" || extension == "mkv")
    {
        match MkvDemuxer::open(path) {
            Ok(demux) => Box::new(demux),
            Err(_) => return,
        }
    } else {
        match Mp4Demuxer::open(path) {
            Ok(demux) => Box::new(demux),
            Err(_) => return,
        }
    };
    let Some(stream) = demux
        .streams()
        .iter()
        .find(|stream| stream.codec == Codec::Alac)
        .cloned()
    else {
        return;
    };
    let Ok(decoder) = Decoder::new(&stream) else {
        return;
    };
    let info = decoder.streaminfo().clone();
    let rate = info.sample_rate;
    let mut demux = demux;
    let mut frames = Vec::new();
    while frames.len() < max_frames {
        let Ok(Some(packet)) = demux.read_packet() else {
            break;
        };
        if packet.stream == stream.index && !packet.data.is_empty() {
            frames.push(packet.data);
        }
    }
    if !frames.is_empty() {
        corpus.push(Corpus { info, rate, frames });
    }
}

fn corpus(include_external: bool) -> Vec<Corpus> {
    let mut corpus = Vec::new();
    for path in [
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/alac-20.m4a"),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/alac-32.m4a"),
    ] {
        if path.is_file() {
            load(&path, &mut corpus, 24);
        }
    }
    if include_external {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for name in [
            "test-data/mp4-alac.mp4",
            "target/alac-corpus/alac-16.m4a",
            "target/alac-corpus/alac-51-24.m4a",
            "target/alac-corpus/alac-71-24.m4a",
            "target/alac-corpus/alac-16.mka",
        ] {
            load(&root.join(name), &mut corpus, 24);
        }
    }
    corpus
}

fn mutate(state: &mut u64, data: &mut Vec<u8>) {
    let operations = 1 + (next(state) % 8) as usize;
    for _ in 0..operations {
        if data.is_empty() {
            data.push(next(state) as u8);
            continue;
        }
        let at = (next(state) as usize) % data.len();
        match next(state) % 8 {
            0 => data[at] ^= 1 << (next(state) % 8),
            1 => data[at] = next(state) as u8,
            2 => {
                let count = (1 + next(state) as usize % 32).min(data.len() - at);
                for value in &mut data[at..at + count] {
                    *value = next(state) as u8;
                }
            }
            3 => data.truncate(at),
            4 => data.insert(at, next(state) as u8),
            5 => {
                let count = (1 + next(state) as usize % 16).min(data.len() - at);
                let copy = data[at..at + count].to_vec();
                data.splice(at..at, copy);
            }
            6 => {
                let count = (1 + next(state) as usize % 16).min(data.len() - at);
                data.drain(at..at + count);
            }
            _ => {
                let count = (1 + next(state) as usize % 64).min(data.len() - at);
                data[at..at + count].fill(0);
            }
        }
    }
    if data.len() > 64 * 1024 {
        data.truncate(64 * 1024);
    }
}

fn campaign(seconds: u64, include_external: bool) {
    let corpus = corpus(include_external);
    assert!(!corpus.is_empty(), "no ALAC fixture for the fuzzer");
    let mut state = SEED;
    let start = Instant::now();
    let limit = Duration::from_secs(seconds);
    let mut cases = 0u64;
    let mut rejected = 0u64;
    while start.elapsed() < limit {
        let entry = &corpus[(next(&mut state) as usize) % corpus.len()];
        let packet = &entry.frames[(next(&mut state) as usize) % entry.frames.len()];
        let mut data = packet.clone();
        mutate(&mut state, &mut data);
        let info = entry.info.clone();
        let rate = entry.rate;
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = Decoder::from_streaminfo(
                info,
                Rational {
                    num: 1,
                    den: rate as i64,
                },
            )
            .unwrap();
            decoder.decode_packet(&data, Some(0))
        }));
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => rejected += 1,
            Err(_) => {
                let _ = std::fs::write(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../target/alac-fuzz-last-input.bin"),
                    &data,
                );
                panic!("ALAC decoder panicked on a {rate} Hz frame");
            }
        }
        cases += 1;
    }
    println!(
        "ALAC fuzz: seed {SEED:#x}, {cases} cases, {rejected} rejected, {} s",
        start.elapsed().as_secs_f64()
    );
}

#[test]
fn smoke() {
    campaign(2, false);
}

#[test]
#[ignore = "ten-minute mutation campaign; set RPV_FUZZ_SECS"]
fn mutation_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    campaign(seconds, true);
}
