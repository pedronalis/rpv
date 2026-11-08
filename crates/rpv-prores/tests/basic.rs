mod support;

use std::path::Path;

use rpv_core::{PixelFormat, VideoDecoder};

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

#[test]
fn decodes_generated_422_and_4444() {
    for (name, format, width, height) in [
        ("prores-422.mov", PixelFormat::Yuv422p10, 64, 48),
        ("prores-4444.mov", PixelFormat::Yuv444p10, 64, 48),
    ] {
        let path = fixture(name);
        let (frames, error) = support::decode(&path);
        assert!(error.is_none(), "{name}: {error:?}");
        assert_eq!(frames.len(), 2, "{name}");
        for frame in &frames {
            assert_eq!(frame.width, width, "{name}");
            assert_eq!(frame.height, height, "{name}");
            assert!(matches!(
                (frame.format, format),
                (PixelFormat::Yuv422p10, PixelFormat::Yuv422p10)
                    | (PixelFormat::Yuv444p10, PixelFormat::Yuv444p10)
            ));
            assert_eq!(frame.planes.len(), 3);
            for plane in &frame.planes {
                assert_eq!(plane.data.len(), plane.stride * height as usize);
                assert!(!plane.data.is_empty());
            }
        }
    }
}

#[test]
fn rejects_truncated_and_oversized_headers() {
    let mut decoder = rpv_prores::Decoder::new();
    let packet = rpv_core::Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data: vec![0; 8],
    };
    assert!(decoder.send(&packet).is_err());

    let mut data = vec![0u8; 32];
    data[4..8].copy_from_slice(b"icpf");
    data[8..10].copy_from_slice(&20u16.to_be_bytes());
    data[16..18].copy_from_slice(&u16::MAX.to_be_bytes());
    data[18..20].copy_from_slice(&u16::MAX.to_be_bytes());
    let packet = rpv_core::Packet {
        stream: 0,
        pts: Some(0),
        dts: Some(0),
        duration: None,
        keyframe: true,
        data,
    };
    assert!(decoder.send(&packet).is_err());
}

#[test]
fn flush_discards_output_and_accepts_a_new_packet() {
    let pkt = support::decode_packets(&fixture("prores-422.mov")).remove(0);
    let mut decoder = rpv_prores::Decoder::new();
    decoder.send(&pkt).unwrap();
    decoder.flush();
    assert!(decoder.receive().unwrap().is_none());
    decoder.send(&pkt).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}

#[test]
fn unconsumed_output_is_bounded_and_recovers_after_flush() {
    let pkt = support::decode_packets(&fixture("prores-422.mov")).remove(0);
    let mut decoder = rpv_prores::Decoder::new();
    for _ in 0..4 {
        decoder.send(&pkt).unwrap();
    }
    assert!(decoder.send(&pkt).is_err());
    decoder.flush();
    decoder.send(&pkt).unwrap();
    assert!(decoder.receive().unwrap().is_some());
}
