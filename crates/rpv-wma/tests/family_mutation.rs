//! Mutation fuzzing of the WMA Pro, Lossless and Voice decoders: bit flips, byte
//! overwrites, truncation, insertion and duplicated runs applied to short packet sequences
//! (so the bit reservoirs and predictors carry damage across packets), plus corrupted
//! extradata and container parameters. Every case runs under `catch_unwind`; a panic saves
//! the input to `target/wma-family-fuzz-last-input.bin` and fails.
//!
//! The normal suite runs a two-second smoke campaign per decoder; longer campaigns are
//! opt-in (`RPV_FUZZ_CODEC` picks one decoder, `pro`, `lossless` or `voice`):
//!
//! ```text
//! RPV_FUZZ_SECS=180 RPV_FUZZ_CODEC=pro python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-wma --test family_mutation mutation_campaign -- \
//!     --ignored --nocapture
//! ```

mod common;
use common::*;
use rpv_core::{AudioCoding, AudioDecoder, Packet, StreamInfo};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// "RPVWMAF1".
const SEED: u64 = 0x5250_5657_4d41_4631;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Pro,
    Lossless,
    Voice,
}

const CORPUS: &[(Kind, &str)] = &[
    (Kind::Pro, "pro-48k-5.1-latin.wma"),
    (Kind::Pro, "pro-48k-7.1.wma"),
    (Kind::Pro, "pro-48k-5.1-24bit.wma"),
    (Kind::Pro, "pro-96k-24bit-stereo.wma"),
    (Kind::Pro, "pro-16k-mono.wma"),
    (Kind::Lossless, "lossless-44k-16bit.wma"),
    (Kind::Lossless, "lossless-48k-24bit-mega-weird.wma"),
    (Kind::Voice, "voice-8k-cbr-7k.wma"),
];

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

enum Under {
    Pro(Box<rpv_wma::pro::Decoder>),
    Lossless(Box<rpv_wma::lossless::Decoder>),
    Voice(Box<rpv_wma::voice::Decoder>),
}

impl Under {
    fn audio(&mut self) -> &mut dyn AudioDecoder {
        match self {
            Self::Pro(d) => d.as_mut(),
            Self::Lossless(d) => d.as_mut(),
            Self::Voice(d) => d.as_mut(),
        }
    }

    /// The end-of-stream drain, for the decoders that have one.
    fn finish(&mut self) {
        match self {
            Self::Pro(_) => {}
            Self::Lossless(d) => d.finish(),
            Self::Voice(d) => d.finish(),
        }
    }
}

fn decoder(kind: Kind, info: &StreamInfo, coding: AudioCoding) -> Option<Under> {
    match kind {
        Kind::Pro => rpv_wma::pro::Decoder::new(info, coding)
            .ok()
            .map(|d| Under::Pro(Box::new(d))),
        Kind::Lossless => rpv_wma::lossless::Decoder::new(info, coding)
            .ok()
            .map(|d| Under::Lossless(Box::new(d))),
        Kind::Voice => rpv_wma::voice::Decoder::new(info, coding.block_align)
            .ok()
            .map(|d| Under::Voice(Box::new(d))),
    }
}

fn check(out: &rpv_core::AudioFrame) {
    assert!(out.samples.iter().all(|s| s.is_finite()));
    assert_eq!(out.samples.len() % usize::from(out.channels), 0);
}

/// Decodes `inputs` with a fresh decoder; returns the accepted and rejected packet counts.
fn run(kind: Kind, info: &StreamInfo, coding: AudioCoding, inputs: &[Vec<u8>]) -> (u64, u64) {
    let Some(mut decoder) = decoder(kind, info, coding) else {
        return (0, 0);
    };
    let (mut ok, mut bad) = (0, 0);
    for (index, data) in inputs.iter().enumerate() {
        let packet = Packet {
            stream: 0,
            pts: Some(index as i64 * 100),
            dts: None,
            duration: None,
            keyframe: true,
            data: data.clone(),
        };
        match decoder.audio().send(&packet) {
            Ok(()) => ok += 1,
            Err(_) => bad += 1,
        }
        while let Some(out) = decoder.audio().receive().unwrap() {
            check(&out);
        }
        if index == 3 {
            decoder.audio().flush();
        }
    }
    decoder.finish();
    while let Some(out) = decoder.audio().receive().unwrap() {
        check(&out);
    }
    (ok, bad)
}

fn campaign(only: Option<Kind>, duration: Duration) {
    let corpus: Vec<(Kind, Stream)> = CORPUS
        .iter()
        .filter(|(kind, _)| only.is_none_or(|only| only == *kind))
        .map(|&(kind, name)| (kind, read_asf(&data(name))))
        .collect();
    assert!(!corpus.is_empty());
    let mut state = SEED;
    let start = Instant::now();
    let (mut runs, mut accepted, mut rejected, mut mutations, mut bad_headers) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    while start.elapsed() < duration {
        let (kind, stream) = &corpus[next(&mut state) as usize % corpus.len()];
        let mut info = stream.info.clone();
        let mut coding = stream.coding;
        if next(&mut state).is_multiple_of(10) {
            match next(&mut state) % 4 {
                0 if !info.extradata.is_empty() => {
                    let at = next(&mut state) as usize % info.extradata.len();
                    info.extradata[at] = next(&mut state) as u8;
                }
                1 => info.channels = 1 + (next(&mut state) % 8) as u16,
                2 => coding.block_align = (next(&mut state) % 20000) as u32,
                _ => {
                    info.sample_rate = [8000, 11025, 16000, 22050, 44100, 48000, 96000, 192000]
                        [next(&mut state) as usize % 8]
                }
            }
            bad_headers += 1;
        }
        // A run of consecutive packets, each possibly mutated.
        let count = 1 + next(&mut state) as usize % 6;
        let first = next(&mut state) as usize % stream.packets.len();
        let mut inputs: Vec<Vec<u8>> = Vec::new();
        for packet in &stream.packets[first..(first + count).min(stream.packets.len())] {
            let mut data = packet.clone();
            if !next(&mut state).is_multiple_of(3) {
                for _ in 0..=next(&mut state) % 6 {
                    if data.is_empty() {
                        break;
                    }
                    let at = next(&mut state) as usize % data.len();
                    match next(&mut state) % 5 {
                        0 => data[at] ^= 1 << (next(&mut state) % 8),
                        1 => data[at] = next(&mut state) as u8,
                        2 => data.truncate(at),
                        3 => data.insert(at, next(&mut state) as u8),
                        _ => {
                            let end = (at + 1 + next(&mut state) as usize % 16).min(data.len());
                            let run: Vec<u8> = data[at..end].to_vec();
                            data.extend(run);
                        }
                    }
                    mutations += 1;
                }
            }
            inputs.push(data);
        }
        match catch_unwind(AssertUnwindSafe(|| run(*kind, &info, coding, &inputs))) {
            Ok((ok, bad)) => {
                accepted += ok;
                rejected += bad;
            }
            Err(_) => {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../target/wma-family-fuzz-last-input.bin");
                let _ = std::fs::write(path, inputs.concat());
                panic!(
                    "{kind:?} decoder panicked with {coding:?} rate {} channels {} \
                     extradata {:02x?} on packets of {:?} bytes",
                    info.sample_rate,
                    info.channels,
                    info.extradata,
                    inputs.iter().map(Vec::len).collect::<Vec<_>>()
                );
            }
        }
        runs += 1;
    }
    eprintln!(
        "wma family mutation campaign ({only:?}): seed {SEED:#x}, {runs} runs, {mutations} \
         mutations, {bad_headers} corrupted headers, {accepted} decoded, {rejected} rejected, \
         0 panics, {:.2}s",
        start.elapsed().as_secs_f64()
    );
    assert!(accepted > 0 && rejected > 0);
}

#[test]
fn pro_mutation_smoke_never_panics() {
    campaign(Some(Kind::Pro), Duration::from_secs(2));
}

#[test]
fn lossless_mutation_smoke_never_panics() {
    campaign(Some(Kind::Lossless), Duration::from_secs(2));
}

#[test]
fn voice_mutation_smoke_never_panics() {
    campaign(Some(Kind::Voice), Duration::from_secs(2));
}

#[test]
#[ignore = "long mutation campaign; set RPV_FUZZ_SECS and optionally RPV_FUZZ_CODEC"]
fn mutation_campaign() {
    let seconds = std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(600);
    let only = match std::env::var("RPV_FUZZ_CODEC").as_deref() {
        Ok("pro") => Some(Kind::Pro),
        Ok("lossless") => Some(Kind::Lossless),
        Ok("voice") => Some(Kind::Voice),
        Ok(other) => panic!("unknown codec {other}"),
        Err(_) => None,
    };
    campaign(only, Duration::from_secs(seconds));
}
