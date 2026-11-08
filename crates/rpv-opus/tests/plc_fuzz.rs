//! Deterministic loss campaign for the Opus concealment and FEC paths.
//!
//! Every iteration builds a decoder from a real `OpusHead` and feeds a mix of valid frames,
//! mutated frames, empty packets (the explicit lost-packet call), one-byte DTX packets and
//! random garbage. Concealment and FEC are called at random too. Errors are acceptable; a
//! panic, a non-finite sample or an out-of-range sample is not.
//!
//! The generator uses the fixed seed recorded below.
//!
//! ```text
//! RPV_FUZZ_SECS=600 nice -n 19 cargo test -j 4 -p rpv-opus --release \
//!     --test plc_fuzz -- --ignored --nocapture
//! ```

use rpv_core::{AudioDecoder, Demuxer, StreamKind};
use rpv_ogg::OggDemuxer;
use rpv_opus::Decoder;
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// "RPV PLC".
const SEED: u64 = 0x0052_5056_5f50_4c43;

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

fn seconds(default: u64) -> u64 {
    std::env::var("RPV_FUZZ_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

struct Source {
    extradata: Vec<u8>,
    packets: Vec<Vec<u8>>,
}

fn sources() -> Vec<Source> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut sources = Vec::new();
    for name in [
        "silk.opus",
        "hybrid.opus",
        "trim.opus",
        "silk-fec.opus",
        "silk-fec-40.opus",
        "silk-fec-60.opus",
    ] {
        let Ok(bytes) = std::fs::read(directory.join(name)) else {
            continue;
        };
        let Ok(mut demux) = OggDemuxer::from_bytes(bytes) else {
            continue;
        };
        let Some(info) = demux
            .streams()
            .iter()
            .find(|info| info.kind == StreamKind::Audio)
            .cloned()
        else {
            continue;
        };
        let mut packets = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream != info.index {
                continue;
            }
            packets.push(packet.data);
            if packets.len() == 64 {
                break;
            }
        }
        sources.push(Source {
            extradata: info.extradata,
            packets,
        });
    }
    assert!(!sources.is_empty(), "no Opus fixtures found");
    sources
}

fn mutate(rng: &mut Rng, data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    match rng.below(4) {
        0 if !out.is_empty() => {
            let index = rng.below(out.len());
            out[index] ^= 1 << rng.below(8);
        }
        1 if !out.is_empty() => out.truncate(rng.below(out.len())),
        2 => {
            out.clear();
            let length = rng.below(64);
            for _ in 0..length {
                out.push(rng.next() as u8);
            }
        }
        _ => {
            if !out.is_empty() {
                let index = rng.below(out.len());
                out[index] = rng.next() as u8;
            }
        }
    }
    out
}

#[test]
#[ignore = "runs the recorded mutation campaign; set RPV_FUZZ_SECS=600 for the task run"]
fn concealment_fuzz_campaign() {
    campaign(seconds(2));
}

#[test]
fn concealment_fuzz_smoke() {
    campaign(1);
}

fn campaign(run_seconds: u64) {
    let sources = sources();
    let mut rng = Rng(SEED);
    let deadline = Instant::now() + Duration::from_secs(run_seconds);
    let mut iterations = 0u64;
    let mut packets = 0u64;
    while Instant::now() < deadline && iterations < 5_000_000 {
        let source = &sources[rng.below(sources.len())];
        let mut decoder =
            Decoder::from_extradata(&source.extradata, rpv_core::Rational { num: 1, den: 48000 })
                .expect("decoder");
        for _ in 0..1 + rng.below(8) {
            let kind = rng.below(10);
            let result = match kind {
                0 => decoder.send_lost(Some(120 * (1 + rng.below(24)) as i64), None),
                1 => {
                    let data = source.packets[rng.below(source.packets.len())].clone();
                    let packet = rpv_core::Packet {
                        stream: 0,
                        pts: None,
                        dts: None,
                        duration: Some(960),
                        keyframe: true,
                        data,
                    };
                    decoder.send_fec(&packet)
                }
                2 => {
                    let packet = rpv_core::Packet {
                        stream: 0,
                        pts: None,
                        dts: None,
                        duration: Some(960),
                        keyframe: true,
                        data: vec![rng.next() as u8],
                    };
                    decoder.send(&packet)
                }
                3 => {
                    let length = rng.below(80);
                    let mut data = Vec::with_capacity(length);
                    for _ in 0..length {
                        data.push(rng.next() as u8);
                    }
                    let packet = rpv_core::Packet {
                        stream: 0,
                        pts: None,
                        dts: None,
                        duration: Some(120 * (1 + rng.below(24)) as i64),
                        keyframe: true,
                        data,
                    };
                    decoder.send(&packet)
                }
                _ => {
                    let base = &source.packets[rng.below(source.packets.len())];
                    let packet = rpv_core::Packet {
                        stream: 0,
                        pts: None,
                        dts: None,
                        duration: Some(960),
                        keyframe: true,
                        data: mutate(&mut rng, base),
                    };
                    if kind.is_multiple_of(2) {
                        decoder.send_or_conceal(&packet)
                    } else {
                        decoder.send(&packet)
                    }
                }
            };
            let _ = result;
            packets += 1;
            while let Some(frame) = decoder.receive().expect("receive") {
                for &sample in &frame.samples {
                    assert!(sample.is_finite(), "non-finite sample");
                    assert!(sample.abs() <= 8.0, "unbounded sample {sample}");
                }
                assert_eq!(
                    frame.samples.len() % usize::from(frame.channels).max(1),
                    0,
                    "interleaved frame is not a whole number of samples"
                );
            }
        }
        iterations += 1;
    }
    eprintln!(
        "plc fuzz: seed {SEED:#x}, {iterations} decoders, {packets} packets, {run_seconds} s"
    );
}
