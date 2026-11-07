//! Deterministic mutation campaign for the FLAC frame decoder.
//!
//! The corpus is every frame of the committed `tiny.flac` fixture plus the first frames of the
//! generated `target/flac-corpus` files when that directory exists (8/16/24/32 bit, 5.1, all
//! channel assignments, Rice/Rice2 and LPC). Mutations flip bytes, truncate, insert or zero
//! runs; STREAMINFO is mutated on its own as well. Every decode runs under `catch_unwind` so a
//! panic saves the exact input to `target/flac-fuzz-last-input.bin` before failing.
//!
//! The normal suite runs a two-second smoke campaign. The ten-minute campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-flac --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

use rpv_core::Rational;
use rpv_flac::{Decoder, FlacFile, StreamInfo};
use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// "RPVFLAC1", registered here and in the final report.
const SEED: u64 = 0x5250_5646_4c41_4331;
const MAX_FRAMES: usize = 32;

struct Corpus {
    info: StreamInfo,
    frames: Vec<Vec<u8>>,
}

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn load(path: &Path, corpus: &mut Vec<Corpus>) {
    let Ok(mut file) = FlacFile::open(path) else {
        return;
    };
    let info = file.streaminfo().clone();
    let mut frames = Vec::new();
    for _ in 0..MAX_FRAMES {
        match file.next_frame() {
            Ok(Some(_)) => frames.push(file.last_frame_bytes().to_vec()),
            _ => break,
        }
    }
    if !frames.is_empty() {
        corpus.push(Corpus { info, frames });
    }
}

fn corpus(include_external: bool) -> Vec<Corpus> {
    let mut corpus = Vec::new();
    load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tiny.flac"),
        &mut corpus,
    );
    if !include_external {
        return corpus;
    }
    let directory = workspace().join("target/flac-corpus");
    if let Ok(entries) = fs::read_dir(directory) {
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "flac")
            })
            .collect();
        paths.sort();
        for path in paths {
            load(&path, &mut corpus);
        }
    }
    corpus
}

fn mutate(data: &[u8], state: &mut u64) -> Vec<u8> {
    let mut out = data.to_vec();
    if out.is_empty() {
        return out;
    }
    let operations = 1 + (next(state) % 6) as usize;
    for _ in 0..operations {
        match next(state) % 5 {
            0 => {
                let index = (next(state) as usize) % out.len();
                out[index] ^= (next(state) as u8) | 1;
            }
            1 => {
                let length = (next(state) as usize) % (out.len() + 1);
                out.truncate(length);
                if out.is_empty() {
                    return out;
                }
            }
            2 => {
                let index = (next(state) as usize) % (out.len() + 1);
                out.insert(index, next(state) as u8);
            }
            3 => {
                let index = (next(state) as usize) % out.len();
                let length = 1 + (next(state) as usize) % 16;
                let end = (index + length).min(out.len());
                for byte in &mut out[index..end] {
                    *byte = 0;
                }
            }
            _ => {
                let index = (next(state) as usize) % out.len();
                let length = 1 + (next(state) as usize) % 8;
                let copy = out[index..(index + length).min(out.len())].to_vec();
                let at = (next(state) as usize) % (out.len() + 1);
                out.splice(at..at, copy);
                if out.len() > 1 << 20 {
                    out.truncate(1 << 20);
                }
            }
        }
    }
    out
}

fn streaminfo_bytes(info: &StreamInfo) -> Vec<u8> {
    let mut bytes = vec![0u8; 34];
    bytes[0..2].copy_from_slice(&info.min_block_size.to_be_bytes());
    bytes[2..4].copy_from_slice(&info.max_block_size.to_be_bytes());
    bytes[10] = (info.sample_rate >> 12) as u8;
    bytes[11] = (info.sample_rate >> 4) as u8;
    bytes[12] = ((info.sample_rate << 4) as u8)
        | (((info.channels - 1) << 1) as u8)
        | (((info.bits_per_sample >> 4) as u8) & 1);
    bytes[13] = ((info.bits_per_sample as u8) << 4) & 0xf0;
    bytes[18..34].copy_from_slice(&info.md5);
    bytes
}

fn campaign(seconds: u64, include_external: bool) -> u64 {
    let corpus = corpus(include_external);
    let total: usize = corpus.iter().map(|entry| entry.frames.len()).sum();
    println!(
        "flac fuzz: {} files, {} frames, seed {SEED:#018x}, {seconds}s",
        corpus.len(),
        total
    );
    assert!(total > 0, "fuzz corpus is empty");
    let mut state = SEED;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut iterations = 0u64;
    let mut decoded = 0u64;
    while Instant::now() < deadline {
        let entry = &corpus[(next(&mut state) as usize) % corpus.len()];
        let frame = &entry.frames[(next(&mut state) as usize) % entry.frames.len()];
        let data = mutate(frame, &mut state);
        let mut streaminfo = mutate(&streaminfo_bytes(&entry.info), &mut state);
        streaminfo.resize(34, 0);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder =
                Decoder::from_streaminfo(entry.info.clone(), Rational { num: 1, den: 1000 })
                    .expect("valid corpus STREAMINFO");
            let frames = decoder.decode_packet(&data, Some(0)).unwrap_or_default();
            let _ = StreamInfo::parse(&streaminfo);
            !frames.is_empty()
        }));
        if let Err(payload) = outcome {
            let path = workspace().join("target/flac-fuzz-last-input.bin");
            let _ = fs::write(&path, &data);
            println!(
                "flac fuzz panic at iteration {iterations}, input {} bytes saved to {}",
                data.len(),
                path.display()
            );
            std::panic::resume_unwind(payload);
        }
        if outcome.unwrap() {
            decoded += 1;
        }
        iterations += 1;
    }
    println!("flac fuzz: {iterations} mutations, {decoded} decoded, seed {SEED:#018x}");
    iterations
}

#[test]
fn mutation_smoke() {
    campaign(2, false);
}

#[test]
#[ignore = "ten minute FLAC mutation campaign"]
fn mutation_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    campaign(seconds, true);
}
