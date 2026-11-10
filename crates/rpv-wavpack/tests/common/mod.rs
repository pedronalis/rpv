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

/// DSD fixtures (`tests/data/generate-dsd.sh`); FFmpeg's `f32le` digests are in
/// `dsd-expected.sha256`.
pub const DSD_FIXTURES: &[&str] = &[
    "dsd-copy",
    "dsd-fast",
    "dsd-high",
    "dsd-mono-fast",
    "dsd-mono-high",
    "dsd-surround",
];

/// Each DSD fixture, the SHA-256 of FFmpeg's `f32le` decode and its sample count.
pub fn dsd_expected() -> Vec<(String, String, usize)> {
    std::fs::read_to_string(data("dsd-expected.sha256"))
        .unwrap()
        .lines()
        .map(|line| {
            let mut fields = line.split(' ');
            (
                fields.next().unwrap().to_owned(),
                fields.next().unwrap().to_owned(),
                fields.next().unwrap().parse().unwrap(),
            )
        })
        .collect()
}

pub fn sha256(bytes: &[u8]) -> String {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()[..64].to_owned()
}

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
        Samples::Dsd(v) => v.clone(),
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
