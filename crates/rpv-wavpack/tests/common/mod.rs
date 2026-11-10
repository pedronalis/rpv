#![allow(dead_code)]
use rpv_core::{Demuxer, StreamInfo};
use rpv_wavpack::{Samples, WvDemuxer};
use std::path::{Path, PathBuf};

pub fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// Every fixture and the raw format FFmpeg decodes it to.
pub const FIXTURES: &[(&str, &str)] = &[
    ("mono16", "s16le"),
    ("stereo16", "s16le"),
    ("stereo16-fast", "s16le"),
    ("stereo16-high", "s16le"),
    ("stereo16-vhigh", "s16le"),
    ("stereo16-extra", "s16le"),
    ("stereo12", "s16le"),
    ("mono8", "s16le"),
    ("stereo24", "s32le"),
    ("stereo32", "s32le"),
    ("stereofloat", "f32le"),
    ("monofloat", "f32le"),
    ("falsestereo", "s16le"),
    ("surround16", "s16le"),
    ("hybrid16", "s16le"),
    ("hybrid16-shaped", "s16le"),
    ("hybrid-mono16", "s16le"),
    ("hybrid24", "s32le"),
    ("hybrid32", "s32le"),
    ("hybridfloat", "f32le"),
    ("ffenc-stereo16", "s16le"),
    ("ffenc-stereo32", "s32le"),
    ("ffenc-stereofloat", "f32le"),
    ("ffenc-mono8", "s16le"),
];

pub struct Wv {
    pub info: StreamInfo,
    pub packets: Vec<Vec<u8>>,
}

pub fn load(name: &str) -> Wv {
    let mut demux =
        WvDemuxer::from_bytes(std::fs::read(data(&format!("{name}.wv"))).unwrap()).unwrap();
    let info = demux.streams()[0].clone();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push(packet.data);
    }
    Wv { info, packets }
}

/// Samples as raw little-endian bytes, the layout FFmpeg writes.
pub fn bytes(samples: &Samples) -> Vec<u8> {
    match samples {
        Samples::S16(v) => v.iter().flat_map(|s| s.to_le_bytes()).collect(),
        Samples::S32(v) => v.iter().flat_map(|s| s.to_le_bytes()).collect(),
        Samples::F32(v) => v.iter().flat_map(|s| s.to_bits().to_le_bytes()).collect(),
    }
}

pub fn assert_same(actual: &[u8], expected: &[u8], context: &str) {
    let first = actual.iter().zip(expected).position(|(a, b)| a != b);
    assert!(
        first.is_none() && actual.len() == expected.len(),
        "{context}: lengths {} vs {}, first difference at byte {first:?}",
        actual.len(),
        expected.len(),
    );
}
