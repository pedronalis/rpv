#![allow(dead_code)]
use rpv_core::{Codec, Rational, StreamInfo, StreamKind};
use std::path::{Path, PathBuf};

pub fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

pub struct Tta {
    pub info: StreamInfo,
    pub frames: Vec<Vec<u8>>,
}

/// Splits a `.tta` file into its header (the codec extradata) and frames, using the seek table.
pub fn parse(bytes: &[u8]) -> Tta {
    assert_eq!(&bytes[..4], b"TTA1");
    let u16le = |at: usize| u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap());
    let u32le = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let channels = u16le(6);
    let rate = u32le(10);
    let samples = u32le(14) as u64;
    let frame_length = 256 * u64::from(rate) / 245;
    let count = samples.div_ceil(frame_length) as usize;
    let mut at = 22 + count * 4 + 4;
    let mut frames = Vec::new();
    for index in 0..count {
        let size = u32le(22 + index * 4) as usize;
        frames.push(bytes[at..at + size].to_vec());
        at += size;
    }
    let info = StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Other("tta".into()),
        time_base: Rational {
            num: 1,
            den: i64::from(rate),
        },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: bytes[..22].to_vec(),
        width: 0,
        height: 0,
        sample_rate: rate,
        channels,
    };
    Tta { info, frames }
}

pub const FIXTURES: &[&str] = &["mono16", "stereo16", "mono8", "stereo24", "surround16"];

/// FFmpeg's raw output as right-aligned signed samples: `u8` centred, `s32le` of 24 bit
/// material shifted back down.
pub fn reference(name: &str, raw: &[u8]) -> Vec<i32> {
    match name {
        "mono8" => raw.iter().map(|&b| i32::from(b) - 128).collect(),
        "stereo24" => raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| i32::from_le_bytes(*c) >> 8)
            .collect(),
        _ => raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i32::from(i16::from_le_bytes(*c)))
            .collect(),
    }
}

pub fn assert_same(actual: &[i32], expected: &[i32], context: &str) {
    let first = actual.iter().zip(expected).position(|(a, b)| a != b);
    assert!(
        first.is_none() && actual.len() == expected.len(),
        "{context}: lengths {} vs {}, first difference at {first:?} ({:?} vs {:?})",
        actual.len(),
        expected.len(),
        first.map(|i| actual[i]),
        first.map(|i| expected[i]),
    );
}
