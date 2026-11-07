//! Deterministic mutation campaign for the CELT synthesis stage.
//!
//! The corpus is built from real CELT frames of the official vectors and the fixtures. Each
//! iteration mutates a frame, builds a valid CELT TOC (all bandwidths, frame sizes, mono and
//! stereo) and feeds it to [`CeltDecoder`]. Errors are expected for a corrupt frame; panics and
//! out-of-bounds writes are not. The generator uses the fixed seed recorded below.
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-opus --release \
//!     --test celt_fuzz -- --ignored --nocapture
//! ```

use rpv_core::{Demuxer, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_opus::CeltDecoder;
use rpv_opus::packet::Toc;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// "RPV CELT".
const SEED: u64 = 0x5250_565f_4345_4c54;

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

fn corpus() -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let directory = workspace().join("target/ref/testvectors/opus_newvectors");
    for name in ["testvector01", "testvector07", "testvector11"] {
        let Ok(bits) = std::fs::read(directory.join(format!("{name}.bit"))) else {
            continue;
        };
        let mut at = 0usize;
        for _ in 0..40 {
            if at + 8 > bits.len() {
                break;
            }
            let length = u32::from_be_bytes(bits[at..at + 4].try_into().unwrap()) as usize;
            at += 8;
            let payload = &bits[at..at + length];
            at += length;
            let Ok(parsed) = rpv_opus::packet::parse(payload, false) else {
                continue;
            };
            if parsed.toc.mode == rpv_opus::packet::Mode::Celt {
                frames.extend(parsed.frames.iter().map(|frame| frame.data.to_vec()));
            }
        }
    }
    for name in ["trim.opus", "tones51.opus"] {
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
            if demux
                .streams()
                .iter()
                .any(|stream| stream.kind == StreamKind::Audio && stream.index == packet.stream)
            {
                frames.push(packet.data);
            }
        }
    }
    frames
}

#[test]
#[ignore = "long mutation campaign; run with RPV_FUZZ_SECS=600"]
fn celt_mutations_never_panic() {
    let corpus = corpus();
    assert!(!corpus.is_empty(), "no CELT corpus");
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds(3));
    let mut rng = Rng(SEED);
    let mut iterations = 0usize;
    let mut decoded = 0usize;
    while Instant::now() < deadline {
        let base = &corpus[rng.below(corpus.len())];
        let mut data = base.clone();
        if data.is_empty() {
            data.push(0);
        }
        let changes = 1 + rng.below(8);
        for _ in 0..changes {
            let index = rng.below(data.len());
            data[index] ^= 1 << rng.below(8);
        }
        let truncate = rng.below(3) == 0;
        if truncate {
            data.truncate(rng.below(data.len() + 1));
        }
        let config = 16 + rng.below(16) as u8;
        let stereo = rng.below(2) == 0;
        let toc = Toc::parse((config << 3) | (u32::from(stereo) as u8) << 2);
        let channels = if rng.below(2) == 0 { 1 } else { 2 };
        let result = catch_unwind(AssertUnwindSafe(|| {
            let mut decoder = CeltDecoder::new(channels);
            decoder.decode_frame(&data, &toc)
        }));
        assert!(result.is_ok(), "panic on {data:02x?} config {config}");
        if let Ok(Ok(samples)) = result {
            assert_eq!(samples.len(), toc.samples * channels);
            decoded += 1;
        }
        iterations += 1;
        if iterations.is_multiple_of(200_000) {
            eprintln!("{iterations} mutations, {decoded} decoded");
        }
    }
    eprintln!(
        "{iterations} mutations, {decoded} frames decoded, seed {SEED:016x}, {:?}",
        start.elapsed()
    );
}
