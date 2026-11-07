//! Deterministic mutation campaign for the MLP/TrueHD parser.
//!
//! Every case runs under `catch_unwind`. The decoder only uses fixed-size buffers (160 samples,
//! 8 channels, 4 substreams, 8 matrices), so no mutated length can drive a large allocation.
//! The seed is fixed and registered; `RPV_FUZZ_SECS` defaults to five seconds for the normal
//! suite and is set to 600 for the recorded run.
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-truehd --release \
//!     --test fuzz mutation_campaign -- --nocapture
//! ```

use rpv_core::Codec;
use rpv_truehd::{Decoder, access_unit_length};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// "RPVTHD24", registered here and in the final report.
const SEED: u64 = 0x5250_5654_4844_3234;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Corpus {
    codec: Codec,
    frames: Vec<Vec<u8>>,
}

fn load(path: &Path, codec: Codec, max_frames: usize) -> Option<Corpus> {
    let data = std::fs::read(path).ok()?;
    let mut frames = Vec::new();
    let mut pos = 0usize;
    while frames.len() < max_frames && pos + 4 <= data.len() {
        let length = access_unit_length(&data[pos..])?;
        if length > data.len() - pos {
            break;
        }
        frames.push(data[pos..pos + length].to_vec());
        pos += length;
    }
    (!frames.is_empty()).then_some(Corpus { codec, frames })
}

fn corpus() -> Vec<Corpus> {
    let root = workspace();
    let mut corpora = Vec::new();
    if let Some(corpus) = load(
        &root.join("target/fate/truehd/atmos.thd"),
        Codec::TrueHd,
        16,
    ) {
        corpora.push(corpus);
    }
    if let Some(corpus) = load(
        &root.join("target/fate/lossless-audio/luckynight-partial.mlp"),
        Codec::Other("mlp".into()),
        16,
    ) {
        corpora.push(corpus);
    }
    if let Some(corpus) = load(&root.join("target/truehd-real-60s.thd"), Codec::TrueHd, 16) {
        corpora.push(corpus);
    }
    corpora
}

fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    let operations = 1 + rng.below(8);
    for _ in 0..operations {
        if data.is_empty() {
            data.push(rng.next() as u8);
            continue;
        }
        let at = rng.below(data.len());
        match rng.below(9) {
            0 => data[at] ^= 1 << rng.below(8),
            1 => data[at] = rng.next() as u8,
            2 => {
                let count = (1 + rng.below(32)).min(data.len() - at);
                let value = rng.next() as u8;
                data[at..at + count].fill(value);
            }
            3 => data.truncate(at),
            4 => {
                let count = (1 + rng.below(16)).min(data.len() - at);
                let insert = data[at..at + count].to_vec();
                let target = rng.below(data.len() + 1);
                data.splice(target..target, insert);
            }
            5 => {
                let count = (1 + rng.below(16)).min(data.len() - at);
                let target = rng.below(data.len() - count + 1);
                data.copy_within(at..at + count, target);
            }
            6 => {
                // Keep the access-unit length consistent with the mutated bytes.
                if data.len() >= 2 {
                    let words = ((data.len() / 2).min(0x0fff)) as u16;
                    data[0] = (words >> 4) as u8;
                    data[1] = ((words & 0x0f) as u8) << 4 | (data[1] & 0x0f);
                }
            }
            7 => {
                if data.len() > 4 {
                    data[4..].fill(rng.next() as u8);
                }
            }
            _ => {
                let count = (1 + rng.below(8)).min(data.len() - at);
                data[at..at + count].reverse();
            }
        }
    }
    data
}

#[test]
fn mutation_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(5);
    let corpora = corpus();
    if corpora.is_empty() {
        eprintln!("skipping: no MLP/TrueHD corpus in target/fate");
        return;
    }

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut rng = Rng(SEED);
    let mut cases = 0u64;
    while Instant::now() < deadline {
        let corpus = &corpora[rng.below(corpora.len())];
        let base = &corpus.frames[rng.below(corpus.frames.len())];
        let data = mutate(&mut rng, base);
        let codec = corpus.codec.clone();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = Decoder::from_codec(
                &codec,
                rpv_core::Rational {
                    num: 1,
                    den: 48_000,
                },
            )
            .expect("decoder");
            if data.len() > 2 {
                let _ = decoder.decode_packet(&data, Some(0));
            }
            let _ = decoder.decode_access_unit(&data);
        }));
        if result.is_err() {
            let path = workspace().join("target/truehd-fuzz-last-input.bin");
            let _ = std::fs::write(&path, &data);
            panic!("panic on case {cases}; input saved to {}", path.display());
        }
        cases += 1;
    }
    println!("seed {SEED:#x}: {cases} mutations in {seconds} s, 0 panics");
}
