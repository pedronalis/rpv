//! Public API tests: packet splitting, timestamps, f32 scaling and flush.

use rpv_core::{AudioDecoder, Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_truehd::{DecodedFrame, Decoder, access_unit_length};
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn sample() -> Option<Vec<u8>> {
    std::fs::read(workspace().join("target/fate/truehd/atmos.thd")).ok()
}

fn first_units(data: &[u8], count: usize) -> (Vec<u8>, Vec<DecodedFrame>) {
    let mut packet = Vec::new();
    let mut frames = Vec::new();
    let mut pos = 0usize;
    let mut decoder = Decoder::from_codec(
        &Codec::TrueHd,
        Rational {
            num: 1,
            den: 48_000,
        },
    )
    .unwrap();
    while frames.len() < count {
        let length = access_unit_length(&data[pos..]).unwrap();
        let unit = &data[pos..pos + length];
        frames.push(decoder.decode_access_unit(unit).unwrap().unwrap());
        packet.extend_from_slice(unit);
        pos += length;
    }
    (packet, frames)
}

#[test]
fn packet_splitting_and_timestamps() {
    let Some(data) = sample() else {
        eprintln!("sample absent");
        return;
    };
    let (packet, expected) = first_units(&data, 3);
    let mut decoder = Decoder::from_codec(
        &Codec::TrueHd,
        Rational {
            num: 1,
            den: 48_000,
        },
    )
    .unwrap();
    let frames = decoder.decode_packet(&packet, Some(960)).unwrap();
    assert_eq!(frames.len(), 3);
    for (index, (frame, expected)) in frames.iter().zip(&expected).enumerate() {
        assert_eq!(frame.pts, 960 + index as i64 * 40, "frame {index} pts");
        assert_eq!(frame.sample_rate, 48_000);
        assert_eq!(frame.channels, 8);
        assert_eq!(frame.samples.len(), 40 * 8);
        let scale = 1.0f32 / 8_388_608.0;
        for (value, native) in frame.samples.iter().zip(&expected.samples) {
            assert_eq!(value.to_bits(), (*native as f32 * scale).to_bits());
        }
    }
    assert_eq!(decoder.integrity_failures(), 0);
}

#[test]
fn send_receive_and_flush() {
    let Some(data) = sample() else {
        eprintln!("sample absent");
        return;
    };
    let length = access_unit_length(&data).unwrap();
    let mut decoder = Decoder::from_codec(
        &Codec::TrueHd,
        Rational {
            num: 1,
            den: 48_000,
        },
    )
    .unwrap();
    decoder
        .send(&Packet {
            stream: 0,
            pts: Some(0),
            dts: Some(0),
            duration: None,
            keyframe: true,
            data: data[..length].to_vec(),
        })
        .unwrap();
    let frame = decoder.receive().unwrap().expect("frame");
    assert_eq!(frame.samples.len(), 40 * 8);
    assert!(decoder.receive().unwrap().is_none());
    decoder.flush();
    assert!(decoder.receive().unwrap().is_none());
}

#[test]
fn truncated_packet_is_rejected_without_panicking() {
    let Some(data) = sample() else {
        eprintln!("sample absent");
        return;
    };
    let length = access_unit_length(&data).unwrap();
    let mut decoder = Decoder::from_codec(
        &Codec::TrueHd,
        Rational {
            num: 1,
            den: 48_000,
        },
    )
    .unwrap();
    // A packet with half an access unit stops at the header and returns no frames.
    let frames = decoder.decode_packet(&data[..length / 2], Some(0)).unwrap();
    assert!(frames.is_empty());
}

#[test]
fn accepts_matroska_mlp_name() {
    let stream = StreamInfo {
        index: 0,
        kind: StreamKind::Audio,
        codec: Codec::Other("mlp".into()),
        time_base: Rational { num: 1, den: 1000 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: Vec::new(),
        width: 0,
        height: 0,
        sample_rate: 44100,
        channels: 2,
    };
    assert!(Decoder::new(&stream).is_ok());
}
