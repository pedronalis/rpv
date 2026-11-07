//! Deterministic mutation campaign for the MP3 frame decoder.
//!
//! The corpus is the committed one-second fixture plus the FATE conformance streams when the
//! `target/fate/mp3-conformance` directory exists. Mutations flip bytes, truncate, insert or
//! zero runs, and are fed to the decoder under `catch_unwind`; a panic saves the exact input to
//! `target/mp3-fuzz-last-input.bin` before failing.
//!
//! The normal suite runs a two-second smoke campaign. The ten-minute campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-mp3 --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

use rpv_core::{AudioDecoder, Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_mp3::Decoder;
use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// "RPVMP31", registered here and in the final report.
const SEED: u64 = 0x5250_564d_5033_3100;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn corpus(include_external: bool) -> Vec<Vec<u8>> {
    let mut corpus = Vec::new();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/sine.mp3");
    if let Ok(data) = fs::read(fixture) {
        corpus.push(data);
    }
    // Layer I and Layer II fixtures: every allocation table and joint/intensity stereo.
    let layer12 = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/layer12");
    if let Ok(entries) = fs::read_dir(layer12) {
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "mp1" || extension == "mp2")
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Ok(data) = fs::read(path) {
                corpus.push(data);
            }
        }
    }
    if !include_external {
        return corpus;
    }
    for folder in [
        workspace().join("target/fate/mp3-conformance"),
        workspace().join("target/mp12"),
    ] {
        if let Ok(entries) = fs::read_dir(folder) {
            let mut paths: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| {
                    path.extension().is_some_and(|extension| {
                        extension == "bit" || extension == "mp1" || extension == "mp2"
                    })
                })
                .collect();
            paths.sort();
            for path in paths {
                if let Ok(data) = fs::read(path) {
                    corpus.push(data);
                }
            }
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
                out[index..end].fill(0);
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

fn stream() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Mp3,
        time_base: Rational { num: 1, den: 44100 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 44100,
        channels: 2,
    }
}

fn campaign(seconds: u64, include_external: bool) -> u64 {
    let corpus = corpus(include_external);
    println!(
        "mp3 fuzz: {} files, seed {SEED:#018x}, {seconds}s",
        corpus.len()
    );
    assert!(!corpus.is_empty(), "fuzz corpus is empty");
    let mut state = SEED;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut iterations = 0u64;
    let mut decoded = 0u64;
    while Instant::now() < deadline {
        let data = &corpus[(next(&mut state) as usize) % corpus.len()];
        let mutated = mutate(data, &mut state);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = Decoder::new(&stream()).expect("valid time base");
            let packet = Packet {
                stream: 0,
                pts: Some(0),
                dts: Some(0),
                duration: None,
                keyframe: true,
                data: mutated.clone(),
            };
            let _ = decoder.send(&packet);
            let mut frames = 0usize;
            while let Ok(Some(_frame)) = decoder.receive() {
                frames += 1;
            }
            frames
        }));
        if let Err(payload) = outcome {
            let path = workspace().join("target/mp3-fuzz-last-input.bin");
            let _ = fs::write(&path, &mutated);
            println!(
                "mp3 fuzz panic at iteration {iterations}, input {} bytes saved to {}",
                mutated.len(),
                path.display()
            );
            std::panic::resume_unwind(payload);
        }
        if outcome.unwrap() > 0 {
            decoded += 1;
        }
        iterations += 1;
    }
    println!("mp3 fuzz: {iterations} mutations, {decoded} produced audio, seed {SEED:#018x}");
    iterations
}

#[test]
fn mutation_smoke() {
    campaign(2, false);
}

#[test]
#[ignore = "ten minute MP3 mutation campaign"]
fn mutation_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    campaign(seconds, true);
}
