//! Deterministic mutation fuzzing for the software H.264 decoder.
//!
//! The normal smoke uses only versioned fixtures; the ignored campaign adds
//! pinned FATE streams and runs for 600 seconds by default. Reconstruction,
//! retained references and output queues have explicit memory/work budgets.

mod common;

use rpv_bridge::BridgeDemuxer;
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use rpv_h264sw::Decoder;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// xorshift64*, fixed and registered.
const SEED: u64 = 0x5250_5648_3236_3457;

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
}

/// The conformance vectors of the proofs so far: every macroblock type and
/// prediction mode this decoder accepts is represented, so mutations of
/// their packets reach the CAVLC, transform, intra, deblock, inter,
/// direct, list construction, weighted prediction and CABAC paths.
/// `CABA1_Sony_D.jsv` is a CABAC vector whose mutations exercise the
/// CABAC engine and macroblock layer; `CAPCM1_Sand_E.264` adds the
/// CABAC I_PCM path (sample alignment and engine re-initialisation) of
/// task 421; the P and B vectors cover the motion layer of task 41 and
/// the weighted prediction table of task 411.
const CORPUS: &[&str] = &[
    "BA1_Sony_D.jsv",
    "BAMQ1_JVC_C.264",
    "BASQP1_Sony_C.jsv",
    "CABA1_Sony_D.jsv",
    "CAPCM1_Sand_E.264",
    "CVPCMNL1_SVA_C.264",
    "CVPCMNL2_SVA_C.264",
    "NL1_Sony_D.jsv",
    "NLMQ1_JVC_C.264",
    "SVA_BA1_B.264",
    "SVA_NL1_B.264",
    "FRExt1_Panasonic.avc",
    "HCAFR2_HHI.264",
    "Freh1_B.264",
    "PPH10I1_Panasonic_A.264",
    "PPH10I2_Panasonic_A.264",
    "PPH10I3_Panasonic_A.264",
    "BA1_FT_C.264",
    "MR1_BT_A.h264",
    "CVWP1_TOSHIBA_E.264",
    "cvmp_mot_frm0_full_B.26l",
    "SVA_CL1_E.264",
];

fn corpus(external: bool) -> Vec<(rpv_core::StreamInfo, Vec<rpv_core::Packet>)> {
    let mut paths: Vec<_> =
        std::fs::read_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| matches!(p.extension().and_then(|v| v.to_str()), Some("h264" | "264")))
            .collect();
    if external {
        let fate = common::h264_paths();
        for name in CORPUS {
            let path = fate
                .iter()
                .find(|p| p.file_name().unwrap() == *name)
                .expect("named FATE seed absent from manifest");
            assert!(path.exists(), "missing FATE seed {}", path.display());
            paths.push(path.clone());
        }
    }
    paths.sort();
    let expected = paths.len();
    let mut out = Vec::new();
    for path in paths {
        let Ok(mut demux) = BridgeDemuxer::open(&path) else {
            continue;
        };
        let Some(info) = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .cloned()
        else {
            continue;
        };
        let mut packets = Vec::new();
        while packets.len() < 12 {
            let Ok(Some(pkt)) = demux.read_packet() else {
                break;
            };
            if pkt.stream == info.index && pkt.data.len() <= 8 << 20 {
                packets.push(pkt);
            }
        }
        if !packets.is_empty() {
            out.push((info, packets));
        }
    }
    assert_eq!(out.len(), expected, "a named seed failed to load");
    assert!(out.len() >= 11, "versioned fixture corpus is incomplete");
    out
}

/// Drives one mutated packet through a fresh decoder: valid prime packets
/// first (so parameter sets are known), then the mutation, then drain,
/// finish and flush.
fn decode(info: &rpv_core::StreamInfo, packets: &[rpv_core::Packet], mutation: &rpv_core::Packet) {
    let Ok(mut dec) = Decoder::new(info) else {
        return;
    };
    for pkt in packets.iter().take(3) {
        let _ = dec.send(pkt);
        while dec.receive().unwrap_or(None).is_some() {}
    }
    let _ = dec.send(mutation);
    while dec.receive().unwrap_or(None).is_some() {}
    // Exercise resynchronization after a corrupt packet, then seek/flush.
    for packet in packets.iter().take(3) {
        let _ = dec.send(packet);
        while dec.receive().unwrap_or(None).is_some() {}
    }
    let _ = dec.finish();
    while dec.receive().unwrap_or(None).is_some() {}
    dec.flush();
    for packet in packets.iter().take(3) {
        let _ = dec.send(packet);
        while dec.receive().unwrap_or(None).is_some() {}
    }
    let _ = dec.finish();
    while dec.receive().unwrap_or(None).is_some() {}
}

fn mutation_fuzz(seconds: u64, external: bool) {
    let corpus = corpus(external);
    assert!(!corpus.is_empty(), "no corpus vectors found");
    let mut rng = Rng(SEED);
    let mut count = 0u64;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let (base, packets) = &corpus[rng.next() as usize % corpus.len()];
        let mut info = base.clone();
        if !info.extradata.is_empty() && rng.next().is_multiple_of(3) {
            let at = rng.next() as usize % info.extradata.len();
            info.extradata[at] ^= rng.next() as u8;
        }
        let mut packet = packets[rng.next() as usize % packets.len()].clone();
        if !packet.data.is_empty() {
            for _ in 0..1 + rng.next() % 16 {
                let at = rng.next() as usize % packet.data.len();
                packet.data[at] ^= rng.next() as u8;
            }
            if rng.next().is_multiple_of(4) {
                packet
                    .data
                    .truncate(rng.next() as usize % packet.data.len());
            }
        }
        let result = std::panic::catch_unwind(|| {
            decode(&info, packets, &packet);
        });
        if result.is_err() {
            let dir = std::env::var_os("RPV_FUZZ_ARTIFACT_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("h264sw-panic-packet.bin"), &packet.data).unwrap();
            std::fs::write(dir.join("h264sw-panic-extradata.bin"), &info.extradata).unwrap();
            panic!("seed={SEED:#x}, iteration={count}");
        }
        count += 1;
    }
    println!(
        "seed={SEED:#x}; {count} mutations in {:.3} s; 0 panics; {} corpus streams",
        start.elapsed().as_secs_f64(),
        corpus.len()
    );
}

#[test]
fn mutation_smoke() {
    mutation_fuzz(
        std::env::var("RPV_FUZZ_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1),
        false,
    );
}

#[test]
#[ignore = "ten-minute H.264 software decoder mutation campaign"]
fn mutation_campaign() {
    mutation_fuzz(
        std::env::var("RPV_FUZZ_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(600),
        true,
    );
}
