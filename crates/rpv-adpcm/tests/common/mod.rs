#![allow(dead_code)]
use rpv_core::{Codec, Rational, StreamInfo, StreamKind};
use std::path::{Path, PathBuf};

pub fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

pub struct Wav {
    pub codec: &'static str,
    pub channels: u16,
    pub sample_rate: u32,
    pub block_align: u32,
    pub extradata: Vec<u8>,
    pub data: Vec<u8>,
}

pub fn parse_wav(bytes: &[u8]) -> Wav {
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let mut at = 12;
    let (mut tag, mut channels, mut rate, mut align, mut extra) = (0, 0, 0, 0, Vec::new());
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + size).min(bytes.len())];
        if id == b"fmt " {
            tag = u16::from_le_bytes(body[0..2].try_into().unwrap());
            channels = u16::from_le_bytes(body[2..4].try_into().unwrap());
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            align = u32::from(u16::from_le_bytes(body[12..14].try_into().unwrap()));
            if body.len() >= 18 {
                let cb = usize::from(u16::from_le_bytes(body[16..18].try_into().unwrap()));
                extra = body[18..(18 + cb).min(body.len())].to_vec();
            }
        } else if id == b"data" {
            let codec = match tag {
                0x0011 => "adpcm_ima_wav",
                0x0002 => "adpcm_ms",
                other => panic!("unexpected tag {other:#x}"),
            };
            return Wav {
                codec,
                channels,
                sample_rate: rate,
                block_align: align,
                extradata: extra,
                data: body.to_vec(),
            };
        }
        at += 8 + size + (size & 1);
    }
    panic!("no data chunk");
}

pub fn stream(wav: &Wav) -> StreamInfo {
    StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Other(wav.codec.into()),
        time_base: Rational {
            num: 1,
            den: i64::from(wav.sample_rate),
        },
        language: None,
        title: None,
        default: false,
        forced: false,
        extradata: wav.extradata.clone(),
        width: 0,
        height: 0,
        sample_rate: wav.sample_rate,
        channels: wav.channels,
    }
}

pub fn s16(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect()
}

pub const FIXTURES: &[&str] = &[
    "ima_mono",
    "ima_stereo",
    "ima_stereo_512",
    "ima_noise",
    "ms_mono",
    "ms_stereo",
    "ms_stereo_512",
    "ms_noise",
];

/// Like `assert_eq!` for sample vectors, without printing the whole buffers.
pub fn assert_same(actual: &[i16], expected: &[i16], context: &str) {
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
