//! Deterministic mutation campaign for the MLP/TrueHD parser.
//!
//! Every case runs under `catch_unwind`. The decoder only uses fixed-size buffers (160 samples,
//! 8 channels, 4 substreams, 8 matrices), so no mutated length can drive a large allocation.
//! The seed is fixed and registered; `RPV_FUZZ_SECS` defaults to five seconds for the normal
//! suite and is set to 600 for the recorded run.
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-truehd --release \
//!     --test fuzz external_mutation_campaign -- --ignored --nocapture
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
    let mut decoder = Decoder::from_codec(
        &codec,
        rpv_core::Rational {
            num: 1,
            den: 48_000,
        },
    )
    .ok()?;
    let mut pos = 0usize;
    while frames.len() < max_frames && pos + 4 <= data.len() {
        let length = access_unit_length(&data[pos..])?;
        if length > data.len() - pos {
            break;
        }
        let frame = decoder
            .decode_access_unit(&data[pos..pos + length])
            .ok()??;
        if frame.samples.is_empty() {
            return None;
        }
        frames.push(data[pos..pos + length].to_vec());
        pos += length;
    }
    (!frames.is_empty()).then_some(Corpus { codec, frames })
}

fn corpus() -> Vec<Corpus> {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    [
        (data.join("surround.thd"), Codec::TrueHd),
        (data.join("stereo.mlp"), Codec::Other("mlp".into())),
    ]
    .into_iter()
    .map(|(path, codec)| load(&path, codec, 16).expect("committed lossless fixture"))
    .collect()
}
fn external_corpus() -> Vec<Corpus> {
    let root = workspace();
    [
        (root.join("target/fate/truehd/atmos.thd"), Codec::TrueHd),
        (
            root.join("target/fate/lossless-audio/luckynight-partial.mlp"),
            Codec::Other("mlp".into()),
        ),
        (root.join("target/truehd-real-60s.thd"), Codec::TrueHd),
    ]
    .into_iter()
    .map(|(path, codec)| {
        load(&path, codec, 16)
            .unwrap_or_else(|| panic!("missing or invalid corpus {}", path.display()))
    })
    .collect()
}

fn repair_length(data: &mut Vec<u8>) {
    data.truncate(data.len().min(8190) & !1);
    if data.len() >= 2 {
        let words = (data.len() / 2) as u16;
        data[0] = (data[0] & 0xf0) | (words >> 8) as u8;
        data[1] = words as u8;
    }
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
                repair_length(&mut data);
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

fn run(corpora: Vec<Corpus>) {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(5);
    assert!(
        seconds > 0 && !corpora.is_empty(),
        "a mutation campaign must execute cases"
    );
    let mut visited = vec![0u64; corpora.len()];

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut rng = Rng(SEED);
    let mut cases = 0u64;
    while Instant::now() < deadline {
        let index = cases as usize % corpora.len();
        let corpus = &corpora[index];
        visited[index] += 1;
        let frame_index = rng.below(corpus.frames.len());
        let base = &corpus.frames[frame_index];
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
            // Minor access units depend on the preceding major sync and filters.
            // Warm the same validated prefix instead of rejecting every minor seed.
            for seed in &corpus.frames[..frame_index] {
                decoder
                    .decode_access_unit(seed)
                    .expect("validated seed prefix");
            }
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
    assert!(
        visited.iter().all(|count| *count > 0),
        "not every codec/source was exercised: {visited:?}"
    );
    println!("seed {SEED:#x}: {cases} mutations in {seconds} s, 0 panics; per source {visited:?}");
}

#[test]
fn mutation_campaign() {
    run(corpus());
}
#[test]
#[ignore = "external corpus; see docs/testing-external-corpora.md"]
fn external_mutation_campaign() {
    run(external_corpus());
}

#[test]
fn corpus_rejects_non_decodable_access_units() {
    let path = workspace().join(format!(
        "target/truehd-invalid-seed-{}.thd",
        std::process::id()
    ));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, [0, 2, 0, 0]).unwrap();
    let result = load(&path, Codec::TrueHd, 16);
    std::fs::remove_file(path).unwrap();
    assert!(
        result.is_none(),
        "a length header alone cannot prove a usable decoder seed"
    );
}
#[test]
fn length_repair_preserves_the_high_nibble_and_encodes_the_actual_even_size() {
    for (input, want) in [(480, 480), (481, 480), (9000, 8190)] {
        let mut data = vec![0; input];
        data[0] = 0xa0;
        repair_length(&mut data);
        assert_eq!(data.len(), want);
        assert_eq!(access_unit_length(&data), Some(want));
        assert_eq!(data[0] & 0xf0, 0xa0);
    }
}
