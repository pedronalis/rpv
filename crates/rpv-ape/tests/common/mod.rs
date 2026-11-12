#![allow(dead_code)]
use rpv_ape::{ApeDemuxer, Decoder};
use rpv_core::{Demuxer, StreamInfo};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// Every fixture with FFmpeg's raw output format and the SHA-256 of that output.
pub fn fixtures() -> Vec<(String, String, String)> {
    std::fs::read_to_string(data("expected.sha256"))
        .unwrap()
        .lines()
        .map(|line| {
            let mut fields = line.split(' ').map(str::to_owned);
            let mut next = || fields.next().unwrap();
            (next(), next(), next())
        })
        .collect()
}

pub struct Ape {
    pub info: StreamInfo,
    pub bits: u32,
    pub packets: Vec<Vec<u8>>,
}

pub fn load_bytes(bytes: Vec<u8>) -> Ape {
    let mut demux = ApeDemuxer::from_bytes(bytes).unwrap();
    let info = demux.streams()[0].clone();
    let bits = demux.bits_per_sample();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        packets.push(packet.data);
    }
    Ape {
        info,
        bits,
        packets,
    }
}

pub fn load(name: &str) -> Ape {
    load_bytes(std::fs::read(data(&format!("{name}.ape"))).unwrap())
}

impl Ape {
    pub fn decoder(&self) -> Decoder {
        Decoder::new(&self.info, self.bits).unwrap()
    }
}

/// Right aligned samples in FFmpeg's output layout: offset unsigned 8 bit, 16 bit, or
/// 24 bit shifted into 32 bit.
pub fn ffmpeg_bytes(samples: &[i32], bits: u32) -> Vec<u8> {
    match bits {
        8 => samples.iter().map(|&s| (s + 128) as u8).collect(),
        16 => samples
            .iter()
            .flat_map(|&s| (s as i16).to_le_bytes())
            .collect(),
        _ => samples
            .iter()
            .flat_map(|&s| (s << 8).to_le_bytes())
            .collect(),
    }
}

pub fn sha256(bytes: &[u8]) -> String {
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

pub fn ffmpeg(path: &Path, format: &str) -> Vec<u8> {
    let output = Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
        .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
        .arg(path)
        .args(["-f", format, "-"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", path.display());
    output.stdout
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
