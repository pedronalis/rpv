//! Deterministic mutation campaign for the PCM decoder.
//!
//! The corpus is every raw layout in `target/pcm-corpus` when it exists, plus synthetic packets
//! for the formats without a raw muxer and for Blu-ray header variants. Mutations flip bytes,
//! overwrite runs, truncate, insert and duplicate. Every case runs under `catch_unwind`; a panic
//! saves the exact input to `target/pcm-fuzz-last-input.bin` before failing.
//!
//! The normal suite runs a two-second smoke campaign. The ten-minute campaign is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-pcm --release \
//!     --test mutation mutation_campaign -- --ignored --nocapture
//! ```

use rpv_core::{Codec, Rational, StreamInfo, StreamKind};
use rpv_pcm::Decoder;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// "RPVPCM01", registered here and in the final report.
const SEED: u64 = 0x5250_5650_434d_3031;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Corpus {
    codec: String,
    rate: u32,
    channels: u16,
    packets: Vec<Vec<u8>>,
}

fn corpus(include_external: bool) -> Vec<Corpus> {
    let mut out = Vec::new();
    let formats = [
        ("pcm_u8", 1),
        ("pcm_s8", 1),
        ("pcm_s16le", 2),
        ("pcm_s16be", 2),
        ("pcm_s24le", 3),
        ("pcm_s24be", 3),
        ("pcm_s32le", 4),
        ("pcm_s32be", 4),
        ("pcm_f32le", 4),
        ("pcm_f32be", 4),
        ("pcm_f64le", 8),
        ("pcm_f64be", 8),
        ("pcm_u16le", 2),
        ("pcm_u24be", 3),
        ("pcm_u32le", 4),
    ];
    for (codec, bytes) in formats {
        let mut state = SEED;
        let mut packet = vec![0u8; 8192];
        for value in &mut packet {
            *value = next(&mut state) as u8;
        }
        let mut packets = vec![packet];
        // A packet with an odd tail and an empty packet exercise the bounds checks.
        packets.push(vec![7u8; bytes * 2 + 1]);
        packets.push(Vec::new());
        out.push(Corpus {
            codec: codec.into(),
            rate: 48_000,
            channels: 2,
            packets,
        });
    }
    for (layout, rate_code) in [(1u8, 1u8), (3, 1), (6, 4), (9, 1), (11, 5)] {
        for (bits_code, bytes) in [(1u8, 2usize), (3, 3)] {
            let mut state = SEED ^ layout as u64 ^ bits_code as u64;
            let channels = match layout {
                1 => 1,
                3 => 2,
                6 => 4,
                9 => 6,
                11 => 8,
                _ => 2,
            };
            let source = (channels + 1) & !1;
            let mut packet = vec![0, 0, (layout << 4) | rate_code, bits_code << 6];
            for _ in 0..(source * bytes * 64) {
                packet.push(next(&mut state) as u8);
            }
            let mut packets = vec![packet];
            packets.push(vec![0, 0, 0x21, 0x40]);
            packets.push(vec![0, 0, 0x31, 0x40, 1, 2, 3]);
            out.push(Corpus {
                codec: "pcm_bluray".into(),
                rate: 0,
                channels: 0,
                packets,
            });
        }
    }
    if !include_external {
        return out;
    }
    let raw = workspace().join("target/pcm-corpus");
    if let Ok(entries) = std::fs::read_dir(raw) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|extension| extension == "raw") {
                let Ok(data) = std::fs::read(&path) else {
                    continue;
                };
                let name = path.file_stem().unwrap().to_string_lossy().to_string();
                let codec = match name.as_str() {
                    "u8" => "pcm_u8",
                    "s8" => "pcm_s8",
                    "s16le" => "pcm_s16le",
                    "s16be" => "pcm_s16be",
                    "s24le" => "pcm_s24le",
                    "s24be" => "pcm_s24be",
                    "s32le" => "pcm_s32le",
                    "s32be" => "pcm_s32be",
                    "f32le" => "pcm_f32le",
                    "f32be" => "pcm_f32be",
                    "f64le" => "pcm_f64le",
                    "f64be" => "pcm_f64be",
                    _ => continue,
                };
                let rate = if name.starts_with("s16")
                    || name.starts_with("u8")
                    || name.starts_with("s8")
                {
                    44_100
                } else {
                    192_000
                };
                let packets = data
                    .chunks(16 * 1024)
                    .take(4)
                    .map(|chunk| chunk.to_vec())
                    .collect();
                out.push(Corpus {
                    codec: codec.into(),
                    rate,
                    channels: 2,
                    packets,
                });
            }
        }
    }
    out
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
    assert!(!corpus.is_empty());
    let mut state = SEED;
    let start = Instant::now();
    let limit = Duration::from_secs(seconds);
    let mut cases = 0u64;
    let mut rejected = 0u64;
    while start.elapsed() < limit {
        let entry = &corpus[(next(&mut state) as usize) % corpus.len()];
        let packet = &entry.packets[(next(&mut state) as usize) % entry.packets.len()];
        let mut data = packet.clone();
        mutate(&mut state, &mut data);
        let stream = StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec: if entry.codec == "pcm_s16le" {
                Codec::Pcm
            } else {
                Codec::Other(entry.codec.clone())
            },
            time_base: Rational {
                num: 1,
                den: if entry.rate == 0 {
                    48_000
                } else {
                    entry.rate as i64
                },
            },
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: Vec::new(),
            width: 0,
            height: 0,
            sample_rate: entry.rate,
            channels: entry.channels,
        };
        let codec = entry.codec.clone();
        let rate = entry.rate;
        let channels = entry.channels;
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = Decoder::new(&stream).unwrap();
            decoder.decode_packet(&data, Some(0))
        }));
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => rejected += 1,
            Err(_) => {
                let _ = std::fs::write(workspace().join("target/pcm-fuzz-last-input.bin"), &data);
                panic!("PCM decoder panicked for {codec} {rate} Hz {channels} ch");
            }
        }
        cases += 1;
    }
    println!(
        "PCM fuzz: seed {SEED:#x}, {cases} cases, {rejected} rejected, {} s",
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
