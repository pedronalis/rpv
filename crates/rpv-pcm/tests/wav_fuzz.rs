//! Mutation fuzzing of the native WAV demuxer on the loose audio fixtures: bit flips, byte
//! overwrites, truncation, insertion, duplicated runs and rewritten header fields, fed through
//! `rpv_pcm::WavDemuxer::from_bytes`, every packet, a few seeks and the decoder. Every case runs under
//! `catch_unwind`; a panic saves the input to `target/wav-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign; the long one is opt-in:
//!
//! ```text
//! RPV_FUZZ_SECS=180 python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-pcm --test wav_fuzz campaign_never_panics -- --ignored --nocapture
//! ```

use rpv_core::{Demuxer, SeekMode};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::{Duration, Instant};

const SEED: u64 = 0x5250_5657_4156_4544;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Byte offsets worth rewriting: the start of the file holds the tags and headers.
fn mutate(state: &mut u64, data: &mut Vec<u8>) {
    for _ in 0..=next(state) % 6 {
        if data.is_empty() {
            data.push(next(state) as u8);
        }
        let at = if next(state).is_multiple_of(2) {
            next(state) as usize % data.len().min(256)
        } else {
            next(state) as usize % data.len()
        };
        match next(state) % 7 {
            0 => data[at] ^= 1 << (next(state) % 8),
            1 => data[at] = next(state) as u8,
            2 => data.truncate(at.max(1)),
            3 => data.insert(at, next(state) as u8),
            4 => {
                let end = (at + 1 + next(state) as usize % 64).min(data.len());
                let run: Vec<u8> = data[at..end].to_vec();
                let to = next(state) as usize % data.len();
                data.splice(to..to, run);
            }
            5 => {
                let end = (at + 4).min(data.len());
                let value = match next(state) % 3 {
                    0 => 0,
                    1 => 0xff,
                    _ => next(state) as u8,
                };
                data[at..end].fill(value);
            }
            _ => {
                let end = (at + 1 + next(state) as usize % 512).min(data.len());
                data.drain(at..end);
            }
        }
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv/tests/fixtures/loose-audio");
    let mut files: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            ["wav"]
                .iter()
                .any(|e| p.extension().is_some_and(|x| x == *e))
        })
        .map(|p| std::fs::read(p).unwrap())
        .collect();
    for extra in ["fallback.wav", "adpcm-ima.wav", "adpcm-ms.wav"] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv/tests/fixtures/audio");
        files.push(std::fs::read(root.join(extra)).unwrap());
    }
    files.sort_by_key(Vec::len);
    files
}

/// Demuxes and decodes the whole input; true when at least one packet came out.
fn run(data: Vec<u8>, state: &mut u64) -> bool {
    let Ok(mut demux) = rpv_pcm::WavDemuxer::from_bytes(data) else {
        return false;
    };
    let info = demux.streams()[0].clone();
    let mut decoder = rpv_pcm::Decoder::new(&info).ok();
    let duration = demux.duration().unwrap_or(Duration::from_secs(1));
    let mut packets = 0;
    for round in 0..3 {
        if round > 0 {
            let at = duration.mul_f64((next(state) % 1000) as f64 / 900.0);
            if demux.seek(at, SeekMode::Keyframe).is_err() {
                break;
            }
        }
        for _ in 0..100_000 {
            match demux.read_packet() {
                Ok(Some(packet)) => {
                    assert!(packet.data.len() <= 8 << 20);
                    packets += 1;
                    if let Some(decoder) = decoder.as_mut() {
                        let _ = rpv_core::AudioDecoder::send(decoder, &packet);
                        while let Ok(Some(frame)) = rpv_core::AudioDecoder::receive(decoder) {
                            assert!(frame.channels > 0);
                        }
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
    }
    packets > 0
}

fn campaign(duration: Duration) {
    let corpus = corpus();
    assert!(!corpus.is_empty());
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut accepted) = (0u64, 0u64);
    while start.elapsed() < duration {
        let mut data = corpus[next(&mut state) as usize % corpus.len()].clone();
        mutate(&mut state, &mut data);
        let mut local = next(&mut state);
        let input = data.clone();
        match catch_unwind(AssertUnwindSafe(|| run(input, &mut local))) {
            Ok(true) => accepted += 1,
            Ok(false) => (),
            Err(_) => {
                let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/wav-fuzz-last-input.bin");
                let _ = std::fs::write(path, &data);
                panic!("WAV demuxer panicked on {} bytes", data.len());
            }
        }
        runs += 1;
    }
    eprintln!(
        "wav demuxer fuzz: seed {SEED:#x}, {runs} runs, {accepted} with packets, 0 panics, {:.1}s",
        start.elapsed().as_secs_f64()
    );
    assert!(accepted > 0);
}

#[test]
fn smoke_never_panics() {
    campaign(Duration::from_secs(2));
}

#[test]
#[ignore = "long demuxer mutation campaign; set RPV_FUZZ_SECS"]
fn campaign_never_panics() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(180);
    campaign(Duration::from_secs(seconds));
}
