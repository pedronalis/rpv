//! Deterministic mutation campaign for the SILK and hybrid stages.
//!
//! The corpus is built from SILK/hybrid frames of the official vectors and from the SILK
//! and hybrid fixtures. Every iteration mutates the frame, rebuilds a valid single-frame
//! packet with its original TOC and feeds it to the public [`Decoder`]. Corrupt packets
//! may return an error; a panic or an out-of-bounds write fails the campaign. The seed is
//! fixed and recorded below.
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-opus --release \
//!     --test silk_fuzz -- --ignored --nocapture
//! ```

use rpv_core::{AudioDecoder, Demuxer, Packet, Rational};
use rpv_ogg::OggDemuxer;
use rpv_opus::Decoder;
use rpv_opus::packet::{Mode, parse};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// "RPV SILK".
const SEED: u64 = 0x5250_565f_5349_4c4b;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u64) as usize
        }
    }
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn seconds(default: u64) -> u64 {
    std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// `(TOC byte, one frame payload)` pairs in SILK or hybrid mode.
fn corpus() -> Vec<(u8, Vec<u8>)> {
    let mut entries = Vec::new();
    let directory = workspace().join("target/ref/testvectors/opus_newvectors");
    for name in [
        "testvector02",
        "testvector03",
        "testvector04",
        "testvector05",
        "testvector06",
        "testvector12",
    ] {
        let Ok(bits) = std::fs::read(directory.join(format!("{name}.bit"))) else {
            continue;
        };
        let mut at = 0usize;
        for _ in 0..80 {
            if at + 8 > bits.len() {
                break;
            }
            let length = u32::from_be_bytes(bits[at..at + 4].try_into().unwrap()) as usize;
            at += 8;
            let payload = &bits[at..at + length];
            at += length;
            let Ok(parsed) = parse(payload, false) else {
                continue;
            };
            if parsed.toc.mode == Mode::Celt {
                continue;
            }
            for frame in &parsed.frames {
                entries.push((payload[0], frame.data.to_vec()));
            }
        }
    }
    for name in ["silk.opus", "hybrid.opus"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name);
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let Ok(mut demux) = OggDemuxer::from_bytes(bytes) else {
            continue;
        };
        while let Ok(Some(packet)) = demux.read_packet() {
            let Ok(parsed) = parse(&packet.data, false) else {
                continue;
            };
            if parsed.toc.mode == Mode::Celt {
                continue;
            }
            for frame in &parsed.frames {
                entries.push((packet.data[0], frame.data.to_vec()));
            }
        }
    }
    entries
}

fn head(channels: u8) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"OpusHead");
    data.push(1);
    data.push(channels);
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&48000u32.to_le_bytes());
    data.extend_from_slice(&0i16.to_le_bytes());
    data.push(0);
    data
}

#[test]
#[ignore = "long mutation campaign; run with RPV_FUZZ_SECS=600"]
fn silk_and_hybrid_mutations_never_panic() {
    let corpus = corpus();
    assert!(!corpus.is_empty(), "no SILK corpus");
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds(3));
    let mut rng = Rng(SEED);
    let mut iterations = 0usize;
    let mut decoded = 0usize;
    while Instant::now() < deadline {
        let (toc, base) = &corpus[rng.below(corpus.len())];
        let mut data = base.clone();
        if data.is_empty() {
            data.push(0);
        }
        let changes = 1 + rng.below(8);
        for _ in 0..changes {
            let index = rng.below(data.len());
            data[index] ^= 1 << rng.below(8);
        }
        if rng.below(3) == 0 {
            data.truncate(rng.below(data.len() + 1));
        }
        let mut packet = Vec::with_capacity(data.len() + 1);
        packet.push(*toc);
        packet.extend_from_slice(&data);
        let channels = if *toc & 0x04 != 0 { 2 } else { 1 };
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = Decoder::from_extradata(
                &head(channels),
                Rational {
                    num: 1,
                    den: 48_000,
                },
            )
            .expect("head");
            decoder.send(&Packet {
                stream: 0,
                pts: None,
                dts: None,
                duration: None,
                keyframe: true,
                data: packet,
            })
        }));
        assert!(result.is_ok(), "panic on toc {toc:#04x} data {data:02x?}");
        if let Ok(Ok(())) = result {
            decoded += 1;
        }
        iterations += 1;
        if iterations.is_multiple_of(50_000) {
            eprintln!("{iterations} mutations, {decoded} decoded");
        }
    }
    eprintln!(
        "{iterations} mutations, {decoded} packets decoded, seed {SEED:016x}, {:?}",
        start.elapsed()
    );
}
