//! Deterministic mutation fuzzing for the DTS core parser.
//!
//! Seed and duration are fixed and reported: `RPV_FUZZ_SECS` defaults to 5
//! seconds for the normal suite and is set to 600 for the recorded run
//! (`RPV_FUZZ_SECS=600 cargo test -p rpv-dts --test fuzz -- --nocapture`).
//! The decoder allocates only fixed-size buffers; a mutated frame size or
//! subband count can never drive an allocation.

use rpv_core::{AudioDecoder, Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_dts::Decoder;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const SEED: u64 = 0x05EE_DD75;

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

fn stream() -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Dts,
        time_base: Rational { num: 1, den: 48000 },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 48000,
        channels: 0,
    }
}

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn external_corpus() -> Vec<Vec<u8>> {
    corpus_from(&workspace().join("target/fate/dts"))
}

fn corpus_from(directory: &std::path::Path) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    for name in ["dts_es.dts", "master_audio_7.1_24bit.dts"] {
        let path = directory.join(name);
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        let mut pos = 0;
        let start = frames.len();
        while pos + 18 <= data.len() && frames.len() - start < 8 {
            let Ok(header) = rpv_dts::parse_header(&data[pos..]) else {
                break;
            };
            let size = header.frame_size as usize;
            if size > data.len() - pos {
                break;
            }
            frames.push(data[pos..pos + size].to_vec());
            pos += size;
        }
    }
    frames
}

fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut data = base.to_vec();
    match rng.below(10) {
        0 => {
            let len = rng.below(data.len() + 1);
            data.truncate(len);
        }
        1 => {
            let len = 18 + rng.below(4096);
            data.resize(len, 0);
            let start = base.len().min(data.len());
            for byte in &mut data[start..] {
                *byte = rng.next() as u8;
            }
        }
        _ => {}
    }
    let flips = 1 + rng.below(24);
    for _ in 0..flips {
        if data.is_empty() {
            break;
        }
        let pos = rng.below(data.len());
        data[pos] ^= 1 << rng.below(8);
    }
    data
}

#[test]
fn mutation_fuzz_has_no_panics() {
    mutation_fuzz(vec![include_bytes!("data/surround.dts").to_vec()]);
}

#[test]
#[ignore = "external DTS corpus; RPV_FUZZ_SECS=600, see docs/testing-external-corpora.md"]
fn external_mutation_fuzz_has_no_panics() {
    let frames = external_corpus();
    assert!(!frames.is_empty(), "prepare target/fate/dts first");
    mutation_fuzz(frames);
}

fn mutation_fuzz(frames: Vec<Vec<u8>>) {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5u64);
    let deadline = Instant::now() + Duration::from_secs(seconds);

    let mut rng = Rng(SEED);
    let mut decoder = Decoder::new(&stream()).expect("decoder");
    let mut iterations = 0u64;
    let mut decoded = 0u64;
    eprintln!(
        "dts fuzz: seed {SEED:#x}, {seconds}s, {} corpus frames",
        frames.len()
    );
    while Instant::now() < deadline {
        let data = if frames.is_empty() || rng.below(5) == 0 {
            let len = 18 + rng.below(8192);
            let mut v = vec![0u8; len];
            for b in &mut v {
                *b = rng.next() as u8;
            }
            v[..4].copy_from_slice(&[0x7f, 0xfe, 0x80, 0x01]);
            v
        } else {
            let index = rng.below(frames.len());
            mutate(&mut rng, &frames[index])
        };
        let pkt = Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: None,
            keyframe: true,
            data,
        };
        if decoder.send(&pkt).is_ok() {
            while let Ok(Some(_frame)) = decoder.receive() {
                decoded += 1;
            }
        }
        iterations += 1;
        if iterations.is_multiple_of(512) {
            decoder.flush();
        }
    }
    eprintln!("dts fuzz: {iterations} iterations, {decoded} frames decoded");
    assert!(iterations > 0);
}

#[test]
fn external_corpus_keeps_frames_from_both_sources() {
    let folder = std::env::temp_dir().join(format!(
        "rpv-dts-corpus-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&folder).unwrap();
    for name in ["dts_es.dts", "master_audio_7.1_24bit.dts"] {
        std::fs::write(folder.join(name), include_bytes!("data/surround.dts")).unwrap();
    }
    let frames = corpus_from(&folder);
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(frames.len(), 12, "six frames from each source must survive");
}
